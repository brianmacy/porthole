//! Finds where the screen keeps changing faster than the connection can take it exactly. See ADR 0006.

use std::collections::VecDeque;

use proto::Size;

use crate::picture::{Dirty, Grid, Rect, TILE};

/// What has changed this many seconds ago still counts.
const MEMORY: f64 = 0.3;
/// So many changes within that time make a tile busy: 15 a second.
const OFTEN: usize = 5;
/// How long changes have to be left over before video begins, in seconds.
const BEHIND: f64 = 0.2;
/// A picture without anything left over in between does not count.
const PAUSE: f64 = 0.15;
/// The smallest video in tiles, in each direction.
const SMALLEST: usize = 8;

/// Remembers which tiles changed in the last pictures.
pub struct Motion {
    grid: Grid,
    /// When, and which tiles.
    pictures: VecDeque<(f64, Vec<bool>)>,
    /// Since when something has been left over, and when it last was.
    behind: Option<(f64, f64)>,
}

impl Motion {
    /// Nothing has moved yet.
    pub fn new(size: Size) -> Self {
        Self {
            grid: Grid::new(size.width(), size.height()),
            pictures: VecDeque::new(),
            behind: None,
        }
    }

    /// A new picture differs from the one before where it is `dirty`.
    pub fn changed(&mut self, dirty: &Dirty, now: f64) {
        while self
            .pictures
            .pop_front_if(|(at, _)| now - *at > MEMORY)
            .is_some()
        {}
        // Otherwise nobody knows.
        if let Dirty::In(areas) = dirty {
            let mut tiles = vec![false; self.grid.tiles()];
            for area in areas {
                self.grid.mark(area, &mut tiles);
            }
            self.pictures.push_back((now, tiles));
        }
    }

    /// A picture was sent, and something was `left` over or not.
    pub fn sent(&mut self, left: bool, now: f64) {
        match &mut self.behind {
            Some((_, last)) if now - *last <= PAUSE => {
                if left {
                    *last = now;
                }
            }
            behind => *behind = left.then_some((now, now)),
        }
    }

    /// The area that should be a video now: the largest one that keeps changing while the connection does not keep up.
    pub fn area(&self, now: f64) -> Option<Rect> {
        let (since, _) = self.behind?;
        let long = now - since >= BEHIND;
        long.then(|| self.soon(now)).flatten()
    }

    /// The same before that is certain, for what has to be prepared.
    pub fn soon(&self, now: f64) -> Option<Rect> {
        let (_, last) = self.behind?;
        let recent = now - last <= PAUSE;
        recent.then(|| self.busiest(now)).flatten()
    }

    /// The largest area that keeps changing. Its edges are those of tiles.
    pub fn busiest(&self, now: f64) -> Option<Rect> {
        let mut counts = vec![0; self.grid.tiles()];
        for (_, tiles) in self.recent(now, MEMORY) {
            for (count, changed) in counts.iter_mut().zip(tiles) {
                *count += usize::from(*changed);
            }
        }
        let busy: Vec<bool> = counts.iter().map(|count| *count >= OFTEN).collect();
        let (tiles, area) = self.grid.largest(busy)?;
        let least = SMALLEST * TILE;
        // Mostly filled, or it is something else that surrounds the rest.
        let filled = tiles * TILE * TILE * 2 >= area.width * area.height;
        let fits = area.width >= least && area.height >= least;
        (filled && fits).then_some(area)
    }

    /// Whether nothing in `area` has changed for so many `seconds`.
    pub fn rests(&self, area: &Rect, seconds: f64, now: f64) -> bool {
        self.changes(area, seconds, now) == 0
    }

    /// How many pictures of the last so many `seconds` changed something in `area`.
    pub fn changes(&self, area: &Rect, seconds: f64, now: f64) -> usize {
        let mut wanted = vec![false; self.grid.tiles()];
        self.grid.mark(area, &mut wanted);
        let touches = |tiles: &Vec<bool>| tiles.iter().zip(&wanted).any(|(a, b)| *a && *b);
        let recent = self.recent(now, seconds);
        recent.filter(|(_, tiles)| touches(tiles)).count()
    }

    fn recent(&self, now: f64, seconds: f64) -> impl Iterator<Item = &(f64, Vec<bool>)> {
        let pictures = self.pictures.iter();
        pictures.filter(move |(at, _)| now - *at <= seconds)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIDEO: Rect = Rect {
        x: 320,
        y: 64,
        width: 640,
        height: 384,
    };

    /// One second of a video at 30 Hz, with a cursor that blinks elsewhere. `left` says whether a picture leaves something over.
    fn play(motion: &mut Motion, start: f64, left: impl Fn(usize) -> bool) -> f64 {
        for number in 0..30 {
            let now = start + number as f64 / 30.0;
            let mut areas = vec![VIDEO];
            if number % 15 == 0 {
                areas.push(Rect {
                    x: 0,
                    y: 0,
                    width: 2,
                    height: 30,
                });
            }
            motion.changed(&Dirty::In(areas), now);
            motion.sent(left(number), now);
        }
        start + 1.0
    }

    fn motion() -> Motion {
        Motion::new(Size::new(1280, 800).unwrap())
    }

    #[test]
    fn a_video_is_found_only_while_the_connection_is_too_slow() {
        let mut motion = motion();
        let now = play(&mut motion, 0.0, |_| false);
        assert_eq!(motion.area(now), None);
        assert_eq!(motion.busiest(now), Some(VIDEO));
        // Now and then a picture fits.
        let now = play(&mut motion, now, |number| number % 4 != 0);
        assert_eq!(motion.area(now), Some(VIDEO));
        assert_eq!(motion.changes(&VIDEO, 0.21, now), 6);
        assert!(!motion.rests(&VIDEO, 0.25, now));
        assert!(motion.rests(&VIDEO, 0.25, now + 0.3));
        assert_eq!(motion.area(now + 0.3), None);
    }

    #[test]
    fn it_can_be_prepared() {
        let mut motion = motion();
        for number in 0..5 {
            let now = f64::from(number) / 30.0;
            assert_eq!(motion.soon(now), None);
            motion.changed(&Dirty::In(vec![VIDEO]), now);
            motion.sent(true, now);
        }
        assert_eq!(motion.soon(0.15), Some(VIDEO));
        assert_eq!(motion.area(0.15), None);
        assert_eq!(motion.area(0.21), Some(VIDEO));
    }

    #[test]
    fn one_big_change_is_no_video() {
        let mut motion = motion();
        let all = Rect {
            x: 0,
            y: 0,
            width: 1280,
            height: 800,
        };
        motion.changed(&Dirty::In(vec![all]), 0.0);
        for piece in 0..30 {
            motion.sent(true, f64::from(piece) / 30.0);
        }
        assert_eq!(motion.area(1.0), None);
    }
}
