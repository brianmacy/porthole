//! A host's screen that draws itself: text in HiDPI, changed as a developer does.

use std::{ops::Range, sync::Arc};

use anyhow::{Context, Result};
use engine::{Dirty, Frame, Rect};
use proto::Size;
use rd_agent::Picture;

use crate::window::{self, WINDOW};

const PIXEL: usize = 4;
const BACKGROUND: [u8; PIXEL] = [30, 30, 30, 255];
/// A letter, in pixels.
const LETTER: (usize, usize) = (16, 32);
/// From one line of text to the next.
const LINE: usize = 40;
/// How far one step scrolls.
const STEP: usize = 24;
/// The part that a video fills.
const VIDEO: (usize, usize) = (1280, 720);
/// The rows at the top and at the bottom that never scroll. The first begins and the last ends with the number of the picture.
const EDGE: usize = 32;
/// The number of a picture is drawn as so many squares in each direction, each of so many pixels: one tile together, so that all of
/// it always arrives at once. In a single pixel it would be lost as soon as the host sends that part of the screen as a video.
const MARKS: usize = 4;
const MARK: usize = 8;
const TILE: usize = MARKS * MARK;
/// The colors of the squares. Everything else is no mark.
const ONE: [u8; PIXEL] = [0, 255, 0, 255];
const ZERO: [u8; PIXEL] = [255, 0, 255, 255];

/// What happens on the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// The next letter appears.
    Letter,
    /// All text moves up a little.
    Scroll,
    /// All text is another one.
    Switch,
    /// The next picture of a video, over the text.
    Video,
}

/// Always the same numbers.
fn scramble(number: usize) -> usize {
    let mixed = (number as u64 ^ 0x5bd1_e995).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    (mixed ^ (mixed >> 29)) as usize
}

/// The color of one pixel of a text that goes on forever.
fn text(document: usize, x: usize, y: usize) -> [u8; PIXEL] {
    const COLORS: [[u8; PIXEL]; 4] = [
        [212, 212, 212, 255],
        [214, 156, 86, 255],
        [120, 145, 206, 255],
        [85, 153, 106, 255],
    ];
    let (line, row) = (y / LINE, y % LINE);
    let (column, inside) = (x / LETTER.0, x % LETTER.0);
    // Lines have different lengths, and words have gaps.
    let length = scramble(document + line) % 110;
    let place = scramble(document + line * 1000 + column);
    if row >= LETTER.1 || column >= length || place.is_multiple_of(6) {
        return BACKGROUND;
    }
    // Two pixels per point.
    let stroke = scramble((place % 60) * 1000 + row / 2 * 16 + inside / 2);
    if stroke.is_multiple_of(3) {
        COLORS[scramble(document + line * 7 + column / 9) % COLORS.len()]
    } else {
        BACKGROUND
    }
}

/// One picture as the capture would deliver it.
pub struct Shot {
    bytes: Arc<Vec<u8>>,
    size: Size,
    displayed: f64,
    dirty: Dirty,
}

impl Picture for Shot {
    fn displayed(&self) -> f64 {
        self.displayed
    }

    fn dirty(&self) -> Dirty {
        self.dirty.clone()
    }

    fn read<T>(&self, look: impl FnOnce(&Frame<'_>) -> T) -> Result<T> {
        let (width, height) = (self.size.width(), self.size.height());
        let frame = Frame::new(&self.bytes, width * PIXEL, width, height).context("too short")?;
        Ok(look(&frame))
    }
}

/// The screen now.
pub struct Screen {
    size: Size,
    pixels: Vec<u8>,
    /// The first row of the text that is shown.
    top: usize,
    document: usize,
    letters: usize,
    videos: usize,
    number: u32,
    /// For pictures, used again and again, as macOS does.
    shots: Vec<Arc<Vec<u8>>>,
    /// Changed since the last of them.
    dirty: Dirty,
    /// Shown instead of the text once it is dragged.
    desk: Option<Desk>,
}

/// A window over a background.
struct Desk {
    behind: Vec<u8>,
    window: Vec<u8>,
    at: (usize, usize),
}

impl Screen {
    /// Shows text.
    pub fn new(size: Size) -> Self {
        let bytes = size.width() * size.height() * PIXEL;
        let mut screen = Self {
            size,
            pixels: BACKGROUND.repeat(size.width() * size.height()),
            top: 0,
            document: 0,
            letters: 0,
            videos: 0,
            number: 0,
            shots: (0..6).map(|_| Arc::new(vec![0; bytes])).collect(),
            dirty: Dirty::Anywhere,
            desk: None,
        };
        screen.draw(EDGE..size.height() - EDGE);
        screen
    }

    fn at(&self, x: usize, y: usize) -> usize {
        (y * self.size.width() + x) * PIXEL
    }

    /// Draws these rows of the text.
    fn draw(&mut self, rows: Range<usize>) {
        for y in rows {
            for x in 0..self.size.width() {
                let at = self.at(x, y);
                let color = text(self.document, x, self.top + y);
                self.pixels[at..at + PIXEL].copy_from_slice(&color);
            }
        }
    }

    /// Changes the screen. Returns its number, which counts up from 1.
    pub fn change(&mut self, change: Change) -> u32 {
        let (width, height) = (self.size.width(), self.size.height());
        let area = |x, y, width, height| Rect {
            x,
            y,
            width,
            height,
        };
        let text = area(0, EDGE, width, height - 2 * EDGE);
        let changed = match change {
            Change::Letter => {
                let place = self.letters;
                self.letters += 1;
                let (columns, lines) = (width / LETTER.0, (height - 2 * EDGE) / LINE);
                let left = place % columns * LETTER.0;
                let top = EDGE + place / columns % lines * LINE;
                for y in 0..LETTER.1 {
                    for x in 0..LETTER.0 {
                        let dark = scramble(place % 60 * 1000 + y / 2 * 16 + x / 2);
                        let color = if dark.is_multiple_of(3) {
                            [255; PIXEL]
                        } else {
                            BACKGROUND
                        };
                        let at = self.at(left + x, top + y);
                        self.pixels[at..at + PIXEL].copy_from_slice(&color);
                    }
                }
                area(left, top, LETTER.0, LETTER.1)
            }
            Change::Scroll => {
                self.top += STEP;
                let end = height - EDGE;
                let from = self.at(0, EDGE + STEP)..self.at(0, end);
                let to = self.at(0, EDGE);
                self.pixels.copy_within(from, to);
                self.draw(end - STEP..end);
                text
            }
            Change::Switch => {
                self.document += 1_000_003;
                self.draw(EDGE..height - EDGE);
                text
            }
            Change::Video => {
                self.videos += 1;
                let now = self.videos;
                let (wide, high) = (VIDEO.0.min(width), VIDEO.1.min(height - 2 * EDGE));
                for y in 0..high {
                    for x in 0..wide {
                        // Something smooth that moves, with the noise of a camera.
                        let noise = scramble(now * 7 + y * wide + x) % 5;
                        let shade = |speed: usize| ((x + y / 2 + now * speed) / 6 + noise) as u8;
                        let at = self.at(x, EDGE + y);
                        let color = [shade(3), shade(5), shade(7), 255];
                        self.pixels[at..at + PIXEL].copy_from_slice(&color);
                    }
                }
                // Its own number, since it does not come together with the rest of the picture.
                self.mark(Self::marks((wide, high)), self.number + 1);
                area(0, EDGE, wide, high)
            }
        };
        self.number += 1;
        let corners = Self::corners((width, height));
        self.mark(corners, self.number);
        let [first, last] = corners.map(|(x, y)| area(x, y, TILE, TILE));
        self.dirty.add(Dirty::In(vec![changed, first, last]));
        self.number
    }

    /// Every pixel is another one, as in a photo with much detail.
    pub fn noise(&mut self) {
        self.number += 1;
        let start = self.number as usize * self.pixels.len();
        for (index, pixel) in self
            .pixels
            .as_chunks_mut::<PIXEL>()
            .0
            .iter_mut()
            .enumerate()
        {
            let [red, green, blue, ..] = scramble(start + index).to_le_bytes();
            // The lower bits of a camera are noise, the upper ones a picture.
            let shade = (index / 4096) as u8;
            let color = [red, green, blue].map(|it| shade.wrapping_add(it % 32));
            pixel[..3].copy_from_slice(&color);
        }
        self.dirty = Dirty::Anywhere;
    }

    /// The window goes to this place.
    pub fn drag(&mut self, to: (usize, usize)) {
        let size = (self.size.width(), self.size.height());
        let desk = self.desk.get_or_insert_with(|| {
            let behind = window::picture(size, 0, false);
            self.pixels.copy_from_slice(&behind);
            self.dirty = Dirty::Anywhere;
            Desk {
                behind,
                window: window::picture(WINDOW, 5_000, true),
                at: to,
            }
        });
        let area = |(x, y)| Rect {
            x,
            y,
            width: WINDOW.0,
            height: WINDOW.1,
        };
        let (row, wide) = (size.0 * PIXEL, WINDOW.0 * PIXEL);
        let start = |(x, y): (usize, usize), line: usize| (y + line) * row + x * PIXEL;
        for line in 0..WINDOW.1 {
            let old = start(desk.at, line)..start(desk.at, line) + wide;
            self.pixels[old.clone()].copy_from_slice(&desk.behind[old]);
        }
        for (line, pixels) in desk.window.chunks(wide).enumerate() {
            self.pixels[start(to, line)..][..wide].copy_from_slice(pixels);
        }
        let from = std::mem::replace(&mut desk.at, to);
        self.dirty.add(Dirty::In(vec![area(from), area(to)]));
    }

    /// All of it, row by row.
    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    /// Where a video of this size shows its number: in its first tile and its last whole one.
    fn marks((wide, high): (usize, usize)) -> [(usize, usize); 2] {
        let last = |length: usize| (length / TILE - 1) * TILE;
        [(0, EDGE), (last(wide), EDGE + last(high))]
    }

    /// Where a picture of this size shows its number: in its first tile and its last one.
    fn corners((width, height): (usize, usize)) -> [(usize, usize); 2] {
        [(0, 0), (width - TILE, height - TILE)]
    }

    /// Draws a number at both places.
    fn mark(&mut self, places: [(usize, usize); 2], number: u32) {
        for (left, top) in places {
            for y in 0..TILE {
                for x in 0..TILE {
                    let bit = y / MARK * MARKS + x / MARK;
                    let color = if number >> bit & 1 == 1 { ONE } else { ZERO };
                    let at = self.at(left + x, top + y);
                    self.pixels[at..at + PIXEL].copy_from_slice(&color);
                }
            }
        }
    }

    /// The screen as it is now.
    pub fn shot(&mut self) -> Result<Shot> {
        let free = |shot: &mut Arc<Vec<u8>>| Arc::get_mut(shot).is_some();
        let index = self.shots.iter_mut().position(free);
        let shot = &mut self.shots[index.context("all pictures are in use")?];
        Arc::get_mut(shot)
            .context("in use")?
            .copy_from_slice(&self.pixels);
        Ok(Shot {
            bytes: shot.clone(),
            size: self.size,
            displayed: mac_sys::now(),
            dirty: std::mem::replace(&mut self.dirty, Dirty::In(Vec::new())),
        })
    }
}

/// Finds out which picture the viewer shows.
#[derive(Default)]
pub struct Seen {
    corners: [u32; 2],
    /// The same for a video.
    marks: [u32; 2],
}

impl Seen {
    /// The viewer has replaced this `area` of its picture. `bytes` starts there.
    pub fn look(&mut self, size: (usize, usize), area: &Rect, bytes: &[u8], stride: usize) {
        let video = (VIDEO.0.min(size.0), VIDEO.1.min(size.1 - 2 * EDGE));
        let corners = self.corners.iter_mut().zip(Screen::corners(size));
        let marks = self.marks.iter_mut().zip(Screen::marks(video));
        for (mark, place) in corners.chain(marks) {
            if let Some(number) = read(place, area, bytes, stride) {
                *mark = number;
            }
        }
    }

    /// The newest picture of a video that is there from top to bottom.
    pub fn video(&self) -> u32 {
        self.marks[0].min(self.marks[1])
    }

    /// The newest picture that is there from top to bottom.
    pub fn number(&self) -> u32 {
        self.corners[0].min(self.corners[1])
    }
}

/// The number that [`Screen::mark`] has drawn at this place, if `area` has all of it. `bytes` starts there.
fn read((x, y): (usize, usize), area: &Rect, bytes: &[u8], stride: usize) -> Option<u32> {
    let inside = area.x <= x
        && area.y <= y
        && x + TILE <= area.x + area.width
        && y + TILE <= area.y + area.height;
    if !inside {
        return None;
    }
    let start = (y - area.y) * stride + (x - area.x) * PIXEL;
    let bits = (0..MARKS * MARKS).map(|bit| {
        // In the middle of the square, where HEVC has not mixed it with its neighbors.
        let (x, y) = (bit % MARKS * MARK, bit / MARKS * MARK);
        let at = start + (y + MARK / 2) * stride + (x + MARK / 2) * PIXEL;
        match [bytes[at], bytes[at + 1], bytes[at + 2]].map(|it| it > 127) {
            [false, true, false] => Some(1 << bit),
            [true, false, true] => Some(0),
            _ => None,
        }
    });
    bits.sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a video makes of a picture at best: no alpha, and one color for each two by two pixels.
    fn as_a_video(pixels: &[u8], width: usize) -> Vec<u8> {
        let mut shown = pixels.to_vec();
        for (at, byte) in shown.iter_mut().enumerate() {
            let (x, y) = (at / PIXEL % width / 2 * 2, at / PIXEL / width / 2 * 2);
            let of = |x, y| u32::from(pixels[(y * width + x) * PIXEL + at % PIXEL]);
            let sum = of(x, y) + of(x + 1, y) + of(x, y + 1) + of(x + 1, y + 1);
            *byte = if at % PIXEL == 3 {
                255
            } else {
                (sum / 4) as u8
            };
        }
        shown
    }

    #[test]
    fn a_picture_keeps_its_number_in_a_video() {
        let size = (1280, 800);
        let mut screen = Screen::new(Size::new(1280, 800).unwrap());
        let mut seen = Seen::default();
        let whole = Rect {
            x: 0,
            y: 0,
            width: size.0,
            height: size.1,
        };
        for change in [Change::Switch, Change::Scroll, Change::Letter] {
            let number = screen.change(change);
            let shown = as_a_video(screen.pixels(), size.0);
            seen.look(size, &whole, &shown, size.0 * PIXEL);
            assert_eq!(seen.number(), number, "after {change:?}");
        }
    }
}
