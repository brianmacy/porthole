//! BGRA pictures and what differs between them.

use std::collections::HashMap;

/// Changed areas are found and sent in squares of this many pixels.
const TILE: usize = 32;
/// Enough columns of tiles to recognize scrolling, even if some show something else.
const SCROLL_COLUMNS: usize = 8;
/// Fewer matching rows than this are a coincidence.
const SCROLL_ROWS: usize = 2 * TILE;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub width: usize,
    pub height: usize,
    /// 4 bytes per pixel, without padding between rows.
    pub bgra: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}

impl Image {
    pub fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            bgra: vec![0; width * height * 4],
        }
    }

    fn row(&self, x: usize, y: usize, width: usize) -> std::ops::Range<usize> {
        let start = (y * self.width + x) * 4;
        start..start + width * 4
    }

    /// Copies `area` of `from` to the same-sized area at `to`. Both must fit.
    pub fn copy(&mut self, from: &Self, area: Rect, to: (usize, usize)) {
        for line in 0..area.height {
            let source = from.row(area.x, area.y + line, area.width);
            let target = self.row(to.0, to.1 + line, area.width);
            self.bgra[target].copy_from_slice(&from.bgra[source]);
        }
    }

    pub fn fill(&mut self, area: Rect, color: [u8; 4]) {
        for line in 0..area.height {
            let target = self.row(area.x, area.y + line, area.width);
            self.bgra[target].as_chunks_mut::<4>().0.fill(color);
        }
    }

    /// The tiles where `self` differs from `before`, which must have the same size.
    pub fn changed_tiles(&self, before: &Self) -> Vec<Rect> {
        let mut tiles = Vec::new();
        let mut changed = vec![false; self.width.div_ceil(TILE)];
        for y in (0..self.height).step_by(TILE) {
            let height = TILE.min(self.height - y);
            changed.fill(false);
            for line in y..y + height {
                let row = self.row(0, line, self.width);
                let (now, before) = (&self.bgra[row.clone()], &before.bgra[row]);
                if now == before {
                    continue;
                }
                let pairs = now.chunks(TILE * 4).zip(before.chunks(TILE * 4));
                for (changed, (now, before)) in changed.iter_mut().zip(pairs) {
                    *changed |= now != before;
                }
            }
            for (i, _) in changed.iter().enumerate().filter(|(_, c)| **c) {
                let x = i * TILE;
                let width = TILE.min(self.width - x);
                tiles.push(Rect {
                    x,
                    y,
                    width,
                    height,
                });
            }
        }
        tiles
    }

    /// How far down in `before` the picture was that `tiles` show now. `None` if nothing scrolled.
    pub fn scrolled(&self, before: &Self, tiles: &[Rect]) -> Option<isize> {
        let mut columns: HashMap<usize, usize> = HashMap::new();
        for tile in tiles.iter().filter(|t| t.width == TILE) {
            *columns.entry(tile.x).or_default() += 1;
        }
        let mut columns: Vec<_> = columns.into_iter().map(|(x, count)| (count, x)).collect();
        columns.sort_unstable_by(|a, b| b.cmp(a));
        let mut votes: HashMap<isize, usize> = HashMap::new();
        for (_, x) in columns.into_iter().take(SCROLL_COLUMNS) {
            let mut rows = HashMap::new();
            for y in 0..before.height {
                if let Some(hash) = before.row_hash(x, y) {
                    // A row that occurs twice does not say where it went.
                    rows.entry(hash)
                        .and_modify(|y| *y = None)
                        .or_insert(Some(y));
                }
            }
            for y in 0..self.height {
                let from = self.row_hash(x, y).and_then(|hash| *rows.get(&hash)?);
                if let Some(from) = from {
                    *votes.entry(from as isize - y as isize).or_default() += 1;
                }
            }
        }
        votes.remove(&0);
        let (distance, count) = votes.into_iter().max_by_key(|(_, count)| *count)?;
        (count >= SCROLL_ROWS).then_some(distance)
    }

    /// A number for one tile's width of a row, or `None` if it has a single color.
    fn row_hash(&self, x: usize, y: usize) -> Option<u64> {
        let row = &self.bgra[self.row(x, y, TILE)];
        let words = row.as_chunks::<8>().0;
        let first = words[0];
        if first[..4] == first[4..] && words.iter().all(|w| *w == first) {
            return None;
        }
        Some(words.iter().fold(0, |hash: u64, word| {
            (hash ^ u64::from_le_bytes(*word))
                .wrapping_mul(0x9e37_79b9_7f4a_7c15)
                .rotate_left(29)
        }))
    }

    /// Whether `tile` is exactly what `before` showed `distance` further down.
    pub fn moved(&self, before: &Self, tile: &Rect, distance: isize) -> bool {
        (tile.y..tile.y + tile.height).all(|y| {
            y.checked_add_signed(distance)
                .filter(|from| *from < before.height)
                .is_some_and(|from| {
                    let old = before.row(tile.x, from, tile.width);
                    self.bgra[self.row(tile.x, y, tile.width)] == before.bgra[old]
                })
        })
    }

    /// The pixels of `tiles`, one tile after the other.
    pub fn pack(&self, tiles: &[Rect]) -> Vec<u8> {
        let mut packed = Vec::with_capacity(tiles.len() * TILE * TILE * 4);
        for tile in tiles {
            for line in 0..tile.height {
                packed.extend_from_slice(&self.bgra[self.row(tile.x, tile.y + line, tile.width)]);
            }
        }
        packed
    }

    /// How close `shown` is inside `tiles`, as PSNR in decibels. Infinite if identical.
    pub fn quality(&self, shown: &Self, tiles: &[Rect]) -> f64 {
        let (mut squares, mut count) = (0_u64, 0_u64);
        let (wanted, shown) = (self.pack(tiles), shown.pack(tiles));
        let pixels = wanted
            .as_chunks::<4>()
            .0
            .iter()
            .zip(shown.as_chunks::<4>().0);
        for (a, b) in pixels {
            for channel in 0..3 {
                squares += u64::from(a[channel].abs_diff(b[channel])).pow(2);
                count += 1;
            }
        }
        10.0 * (255.0 * 255.0 * count as f64 / squares as f64).log10()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOT: Rect = Rect {
        x: 33,
        y: 40,
        width: 1,
        height: 1,
    };

    #[test]
    fn finds_packs_and_rates_the_changed_tile() {
        let before = Image::new(70, 50);
        let mut now = before.clone();
        assert!(now.changed_tiles(&before).is_empty());
        now.fill(DOT, [255, 255, 255, 0]);
        let tiles = now.changed_tiles(&before);
        // The bottom row of tiles is cut off at the edge.
        let tile = Rect {
            x: 32,
            y: 32,
            width: 32,
            height: 18,
        };
        assert_eq!(tiles, [tile]);
        assert_eq!(now.pack(&tiles).len(), 32 * 18 * 4);
        assert_eq!(now.quality(&now, &tiles), f64::INFINITY);
        let expected = 10.0 * f64::from(32 * 18).log10();
        assert!((now.quality(&before, &tiles) - expected).abs() < 1e-9);
    }

    #[test]
    fn changes_at_the_right_edge_count() {
        let before = Image::new(70, 50);
        let mut now = before.clone();
        now.fill(Rect { x: 69, y: 0, ..DOT }, [1; 4]);
        assert_eq!(now.changed_tiles(&before)[0].width, 6);
    }

    #[test]
    fn recognizes_scrolling_next_to_other_content() {
        let mut before = Image::new(256, 320);
        for y in 0..320 {
            let shade = [(y % 256) as u8, (y / 256) as u8, 7, 0];
            before.fill(Rect { x: 64, y, ..DOT }, shade);
            before.fill(Rect { x: 128, y, ..DOT }, shade);
        }
        let mut now = before.clone();
        // Everything but the first tile moves up by 40 rows. A row of tiles is new.
        let area = Rect {
            x: 32,
            y: 40,
            width: 224,
            height: 280,
        };
        now.copy(&before, area, (32, 0));
        now.fill(DOT, [99; 4]);
        let tiles = now.changed_tiles(&before);
        assert_eq!(now.scrolled(&before, &tiles), Some(40));
        let sent: Vec<_> = tiles
            .iter()
            .filter(|t| !now.moved(&before, t, 40))
            .collect();
        assert!(
            sent.iter().all(|t| t.y >= 256 || (t.x, t.y) == (32, 32)),
            "{sent:?}"
        );
        assert_eq!(now.scrolled(&now, &tiles), None);
    }

    #[test]
    fn copies_one_area() {
        let mut from = Image::new(4, 4);
        from.fill(Rect { x: 2, y: 1, ..DOT }, [9; 4]);
        let mut to = Image::new(3, 3);
        let area = Rect {
            x: 2,
            y: 1,
            width: 2,
            height: 2,
        };
        to.copy(&from, area, (1, 0));
        let mut expected = Image::new(3, 3);
        expected.fill(Rect { x: 1, y: 0, ..DOT }, [9; 4]);
        assert_eq!(to, expected);
    }
}
