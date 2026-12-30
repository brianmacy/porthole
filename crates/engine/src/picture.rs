//! Pixels and the tiles that they are compared in.

use std::{
    collections::HashMap,
    hash::{DefaultHasher, Hash, Hasher},
    mem,
    ops::Range,
};

/// Changes are found and sent in squares of this many pixels.
pub(crate) const TILE: usize = 32;
const PIXEL: usize = 4;
/// Enough columns of tiles to recognize scrolling, even if some show something else.
const SCROLL_COLUMNS: usize = 8;
/// Fewer matching rows than this are a coincidence.
const SCROLL_ROWS: usize = 2 * TILE;

/// An area in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    /// Left edge.
    pub x: usize,
    /// Top edge.
    pub y: usize,
    /// Pixels per row.
    pub width: usize,
    /// Rows.
    pub height: usize,
}

impl Rect {
    /// Whether they overlap, or fewer than `margin` pixels lie between them in each direction.
    pub fn is_near(&self, other: &Self, margin: usize) -> bool {
        let near = |a: usize, a_length: usize, b: usize, b_length: usize| {
            a < b.saturating_add(b_length).saturating_add(margin)
                && b < a.saturating_add(a_length).saturating_add(margin)
        };
        near(self.x, self.width, other.x, other.width)
            && near(self.y, self.height, other.y, other.height)
    }

    /// Whether all of `other` lies in it.
    pub fn contains(&self, other: &Self) -> bool {
        self.around(other) == *self
    }

    /// The smallest area with both in it.
    pub(crate) fn around(&self, other: &Self) -> Self {
        let (x, y) = (self.x.min(other.x), self.y.min(other.y));
        let right = (self.x + self.width).max(other.x + other.width);
        let bottom = (self.y + self.height).max(other.y + other.height);
        Self {
            x,
            y,
            width: right - x,
            height: bottom - y,
        }
    }
}

/// Where a frame may differ from the one before it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Dirty {
    /// Nobody knows.
    Anywhere,
    /// Only in these areas, which may reach beyond the edges.
    In(Vec<Rect>),
}

impl Dirty {
    /// More areas than this are not worth telling apart.
    pub(crate) const MOST: usize = 256;

    /// Adds what has changed since, when a frame is skipped.
    pub fn add(&mut self, newer: Self) {
        match (&mut *self, newer) {
            (Self::In(areas), Self::In(more)) if areas.len() + more.len() <= Self::MOST => {
                areas.extend(more);
            }
            _ => *self = Self::Anywhere,
        }
    }
}

/// A captured frame: 4 bytes per pixel, possibly with padding after each row.
#[derive(Debug, Clone, Copy)]
pub struct Frame<'a> {
    bytes: &'a [u8],
    stride: usize,
    width: usize,
    height: usize,
}

impl<'a> Frame<'a> {
    /// `None` if `bytes` is too short for the size.
    pub fn new(bytes: &'a [u8], stride: usize, width: usize, height: usize) -> Option<Self> {
        let fits = stride >= width * PIXEL
            && width > 0
            && height > 0
            && bytes.len() >= stride * (height - 1) + width * PIXEL;
        fits.then_some(Self {
            bytes,
            stride,
            width,
            height,
        })
    }

    /// The pixels from the top left corner of `area` on, and how many bytes lie from one row to the next. `None` if it is outside.
    pub fn part(&self, area: &Rect) -> Option<(&'a [u8], usize)> {
        let inside = area.x + area.width <= self.width && area.y + area.height <= self.height;
        inside.then(|| {
            (
                &self.bytes[area.y * self.stride + area.x * PIXEL..],
                self.stride,
            )
        })
    }

    pub(crate) fn size(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    pub(crate) fn row(&self, x: usize, y: usize, width: usize) -> &'a [u8] {
        let start = y * self.stride + x * PIXEL;
        &self.bytes[start..start + width * PIXEL]
    }
}

/// A picture without padding. Starts all zero.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picture {
    width: usize,
    height: usize,
    bytes: Vec<u8>,
}

impl Picture {
    /// An all-zero picture.
    pub fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            bytes: vec![0; width * height * PIXEL],
        }
    }

    /// The whole picture, to compare or show.
    pub fn frame(&self) -> Frame<'_> {
        Frame {
            bytes: &self.bytes,
            stride: self.stride(),
            width: self.width,
            height: self.height,
        }
    }

    /// To check that two pictures are the same without sending one. Slow.
    pub fn fingerprint(&self) -> u64 {
        let mut hasher = DefaultHasher::new();
        self.bytes.hash(&mut hasher);
        hasher.finish()
    }

    /// Bytes from one row to the next.
    pub fn stride(&self) -> usize {
        self.width * PIXEL
    }

    /// Everything from the top left corner of `area` on, for uploading with [`Picture::stride`].
    pub fn from(&self, area: &Rect) -> &[u8] {
        &self.bytes[area.y * self.stride() + area.x * PIXEL..]
    }

    fn range(&self, x: usize, y: usize, width: usize) -> Range<usize> {
        let start = y * self.stride() + x * PIXEL;
        start..start + width * PIXEL
    }

    pub(crate) fn row_mut(&mut self, x: usize, y: usize, width: usize) -> &mut [u8] {
        let range = self.range(x, y, width);
        &mut self.bytes[range]
    }

    /// Copies one part of a row within the picture.
    pub(crate) fn copy_row(&mut self, x: usize, from: usize, to: usize, width: usize) {
        let source = self.range(x, from, width);
        let target = self.range(x, to, width).start;
        self.bytes.copy_within(source, target);
    }

    pub(crate) fn take_tile(&mut self, frame: &Frame<'_>, tile: &Rect) {
        for y in tile.y..tile.y + tile.height {
            let source = frame.row(tile.x, y, tile.width);
            self.row_mut(tile.x, y, tile.width).copy_from_slice(source);
        }
    }
}

/// How a picture is divided into tiles. They are numbered row by row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Grid {
    width: usize,
    height: usize,
    columns: usize,
}

impl Grid {
    pub fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            columns: width.div_ceil(TILE),
        }
    }

    pub fn tiles(&self) -> usize {
        self.columns * self.height.div_ceil(TILE)
    }

    /// The tile's area, cut off at the edges of the picture.
    pub fn area(&self, tile: usize) -> Rect {
        let (x, y) = (tile % self.columns * TILE, tile / self.columns * TILE);
        Rect {
            x,
            y,
            width: TILE.min(self.width - x),
            height: TILE.min(self.height - y),
        }
    }

    /// Joins neighboring tiles in the same row.
    pub fn join(&self, tiles: impl Iterator<Item = usize>) -> Vec<Rect> {
        let mut areas: Vec<Rect> = Vec::new();
        for tile in tiles {
            let area = self.area(tile);
            match areas.last_mut() {
                Some(last) if last.y == area.y && last.x + last.width == area.x => {
                    last.width += area.width;
                }
                _ => areas.push(area),
            }
        }
        areas
    }

    /// The whole picture.
    pub fn all(&self) -> Rect {
        Rect {
            x: 0,
            y: 0,
            width: self.width,
            height: self.height,
        }
    }

    /// Marks the tiles that `area` touches.
    pub fn mark(&self, area: &Rect, tiles: &mut [bool]) {
        let right = area.x.saturating_add(area.width).min(self.width);
        let bottom = area.y.saturating_add(area.height).min(self.height);
        if area.x >= right || area.y >= bottom {
            return;
        }
        for row in area.y / TILE..bottom.div_ceil(TILE) {
            let first = row * self.columns;
            tiles[first + area.x / TILE..first + right.div_ceil(TILE)].fill(true);
        }
    }

    /// The largest group of neighbors among the `wanted` tiles: how many they are, and the area around them.
    pub fn largest(&self, mut wanted: Vec<bool>) -> Option<(usize, Rect)> {
        let mut largest = None;
        let mut waiting = Vec::new();
        for start in 0..wanted.len() {
            if !mem::take(&mut wanted[start]) {
                continue;
            }
            waiting.push(start);
            let (mut count, mut area) = (0, self.area(start));
            while let Some(tile) = waiting.pop() {
                count += 1;
                area = area.around(&self.area(tile));
                let column = tile % self.columns;
                let neighbors = [
                    (column > 0).then(|| tile - 1),
                    (column + 1 < self.columns).then_some(tile + 1),
                    tile.checked_sub(self.columns),
                    Some(tile + self.columns),
                ];
                for tile in neighbors.into_iter().flatten() {
                    if wanted.get_mut(tile).is_some_and(mem::take) {
                        waiting.push(tile);
                    }
                }
            }
            if largest.is_none_or(|(most, _)| count > most) {
                largest = Some((count, area));
            }
        }
        largest
    }

    /// The tiles in which `now` differs from `before`, in order. In each row it only looks from the first suspect to the last.
    pub fn changed(&self, now: &Frame<'_>, before: &Frame<'_>, suspects: &[bool]) -> Vec<usize> {
        let mut tiles = Vec::new();
        let mut changed = vec![false; self.columns];
        let rows = suspects.chunks(self.columns);
        for ((row, y), suspects) in (0..self.height).step_by(TILE).enumerate().zip(rows) {
            let Some(first) = suspects.iter().position(|it| *it) else {
                continue;
            };
            let last = suspects.iter().rposition(|it| *it).unwrap_or(first);
            let x = first * TILE;
            let width = self.width.min((last + 1) * TILE) - x;
            changed.fill(false);
            for line in y..self.height.min(y + TILE) {
                let now = now.row(x, line, width);
                let before = before.row(x, line, width);
                // Nearly always equal, and quick to check in one go.
                if now == before {
                    continue;
                }
                let pairs = now.chunks(TILE * PIXEL).zip(before.chunks(TILE * PIXEL));
                for (changed, (now, before)) in changed[first..].iter_mut().zip(pairs) {
                    *changed = *changed || now != before;
                }
                // The rest of these rows would tell nothing new.
                if changed[first..=last].iter().all(|it| *it) {
                    break;
                }
            }
            let first = row * self.columns;
            let found = changed.iter().enumerate().filter(|(_, changed)| **changed);
            tiles.extend(found.map(|(column, _)| first + column));
        }
        tiles
    }

    /// A number for each row of a column of tiles together with the one above, unless both have a single color. Together, because an
    /// app without support for HiDPI shows every row twice.
    fn pairs<'a>(&self, frame: &'a Frame<'_>, x: usize) -> impl Iterator<Item = (usize, u64)> + 'a {
        let mut above = None;
        (0..self.height).filter_map(move |y| {
            let this = row_hash(frame.row(x, y, TILE));
            let pair = (mem::replace(&mut above, this), this);
            let number = |hash: Option<u64>| hash.unwrap_or(0);
            (pair != (None, None)).then(|| (y, number(pair.0).rotate_left(1) ^ number(pair.1)))
        })
    }

    /// How many rows further down `before` had what `now` shows in `tiles`. `None` if nothing scrolled.
    pub fn scrolled(&self, now: &Frame<'_>, before: &Frame<'_>, tiles: &[usize]) -> Option<isize> {
        let mut columns: HashMap<usize, usize> = HashMap::new();
        for tile in tiles {
            let area = self.area(*tile);
            if area.width == TILE {
                *columns.entry(area.x).or_default() += 1;
            }
        }
        let mut columns: Vec<_> = columns.into_iter().map(|(x, count)| (count, x)).collect();
        columns.sort_unstable_by(|a, b| b.cmp(a));
        let mut votes: HashMap<isize, usize> = HashMap::new();
        let mut rows: HashMap<u64, Option<usize>> = HashMap::with_capacity(self.height);
        for (_, x) in columns.into_iter().take(SCROLL_COLUMNS) {
            rows.clear();
            for (y, hash) in self.pairs(before, x) {
                // Rows that occur twice do not say where they went.
                rows.entry(hash)
                    .and_modify(|y| *y = None)
                    .or_insert(Some(y));
            }
            for (y, hash) in self.pairs(now, x) {
                if let Some(from) = rows.get(&hash).copied().flatten() {
                    *votes.entry(from as isize - y as isize).or_default() += 1;
                }
            }
        }
        votes.remove(&0);
        let (distance, count) = votes.into_iter().max_by_key(|(_, count)| *count)?;
        (count >= SCROLL_ROWS).then_some(distance)
    }

    /// Whether `now` shows in `tile` exactly what `before` had `distance` rows further down.
    pub fn moved(&self, now: &Frame<'_>, before: &Frame<'_>, tile: usize, distance: isize) -> bool {
        let area = self.area(tile);
        self.source(&area, distance).is_some_and(|from| {
            (0..area.height).all(|line| {
                now.row(area.x, area.y + line, area.width)
                    == before.row(area.x, from + line, area.width)
            })
        })
    }

    /// The first row `distance` further down than `area`, if the whole area fits there.
    pub fn source(&self, area: &Rect, distance: isize) -> Option<usize> {
        let from = area.y.checked_add_signed(distance)?;
        (from.checked_add(area.height)? <= self.height).then_some(from)
    }
}

/// A number for one tile's width of a row, or `None` if it has a single color.
fn row_hash(row: &[u8]) -> Option<u64> {
    let words = row.as_chunks::<8>().0;
    let first = words.first()?;
    if first[..PIXEL] == first[PIXEL..] && words.iter().all(|word| word == first) {
        return None;
    }
    Some(words.iter().fold(0, |hash: u64, word| {
        (hash ^ u64::from_le_bytes(*word))
            .wrapping_mul(0x9e37_79b9_7f4a_7c15)
            .rotate_left(29)
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What is known to have changed is not compared any further, but every tile that has changed is found.
    #[test]
    fn changed_tiles_are_found_wherever_they_differ() {
        let (width, height) = (3 * TILE + 5, 2 * TILE + 3);
        let grid = Grid::new(width, height);
        let before = Picture::new(width, height);
        let everywhere = vec![true; grid.tiles()];
        for tile in 0..grid.tiles() {
            let area = grid.area(tile);
            // The first row of each other tile, and the last pixel of this one.
            let mut now = before.clone();
            for other in 0..grid.tiles() {
                let it = grid.area(other);
                let y = if other == tile {
                    it.y + it.height - 1
                } else {
                    it.y
                };
                let row = now.row_mut(it.x, y, it.width);
                row[row.len() - 1] = 1;
            }
            let all: Vec<usize> = (0..grid.tiles()).collect();
            assert_eq!(
                grid.changed(&now.frame(), &before.frame(), &everywhere),
                all
            );
            let mut now = before.clone();
            let row = now.row_mut(area.x, area.y + area.height - 1, area.width);
            row[row.len() - 1] = 1;
            assert_eq!(
                grid.changed(&now.frame(), &before.frame(), &everywhere),
                [tile]
            );
        }
    }

    #[test]
    fn frames_must_be_complete() {
        assert!(Frame::new(&[0; 28], 16, 3, 2).is_some());
        assert!(Frame::new(&[0; 27], 16, 3, 2).is_none());
        assert!(Frame::new(&[0; 99], 8, 3, 2).is_none());
    }

    #[test]
    fn tiles_cover_the_edges_and_join_in_rows() {
        let grid = Grid::new(70, 50);
        assert_eq!(grid.tiles(), 6);
        let corner = Rect {
            x: 64,
            y: 32,
            width: 6,
            height: 18,
        };
        assert_eq!(grid.area(5), corner);
        let joined = grid.join([1, 2, 3, 5].into_iter());
        let widths: Vec<_> = joined.iter().map(|r| (r.x, r.y, r.width)).collect();
        assert_eq!(widths, [(32, 0, 38), (0, 32, 32), (64, 32, 6)]);
    }
}
