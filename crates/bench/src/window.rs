//! The window that is dragged, and what is behind it. The benchmark draws them itself, or `crates/mac-sys/examples/drag.rs` lets macOS do it.

pub(crate) const PIXEL: usize = 4;
/// Of the window, in pixels.
pub(crate) const WINDOW: (usize, usize) = (1600, 1000);
/// Pixels per second, as when a hand drags quickly.
pub(crate) const SPEED: f64 = 1500.0;
/// The window stays so many pixels below the display's upper edge, or the menu bar would cover its first mark.
pub(crate) const TOP: usize = 80;
/// The squares by which the benchmark finds the window, in its upper left and its lower right corner: 4x4 of 8 pixels.
pub(crate) const MARK: usize = 8;
pub(crate) const MARKS: usize = 4;
pub(crate) const PATTERN: u32 = 0b1011_0010_0111_1000;
const ONE: [u8; PIXEL] = [0, 255, 0, 255];
const ZERO: [u8; PIXEL] = [255, 0, 255, 255];

/// Where the window is after so many pixels: back and forth, and slowly up and down. Whole points, as a hand drags it.
pub(crate) fn place(driven: f64, room: (usize, usize)) -> (usize, usize) {
    let bounce = |driven: f64, room: usize| {
        let room = room as f64;
        let place = driven % (2.0 * room);
        (place.min(2.0 * room - place) / 2.0) as usize * 2
    };
    (bounce(driven, room.0), TOP + bounce(driven * 0.37, room.1))
}

/// Always the same numbers.
fn scramble(number: usize) -> usize {
    let mixed = (number as u64 ^ 0x5bd1_e995).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    (mixed ^ (mixed >> 29)) as usize
}

/// Something like text on the left, and something like a photo on the right.
pub(crate) fn picture((width, height): (usize, usize), seed: usize, marked: bool) -> Vec<u8> {
    const COLORS: [[u8; PIXEL]; 4] = [
        [212, 212, 212, 255],
        [214, 156, 86, 255],
        [120, 145, 206, 255],
        [85, 153, 106, 255],
    ];
    let mut pixels = Vec::with_capacity(width * height * PIXEL);
    let background = if marked {
        [60, 44, 40, 255]
    } else {
        [30, 30, 30, 255]
    };
    for y in 0..height {
        for x in 0..width {
            let color = if x * 5 > width * 3 {
                let noise = scramble(seed + y * width + x) % 4;
                let shade = |a: usize, b: usize| ((x * a + y * b) / 16 % 200 + 20 + noise) as u8;
                [shade(1, 2), shade(2, 1), shade(1, 1), 255]
            } else {
                let (line, row) = (y / 40, y % 40);
                let (column, inside) = (x / 16, x % 16);
                let place = scramble(seed + line * 1000 + column);
                let stroke = scramble((place % 60) * 1000 + row / 2 * 16 + inside / 2);
                let is_letter = row < 32
                    && column < scramble(seed + line) % 110
                    && !place.is_multiple_of(6)
                    && stroke.is_multiple_of(3);
                if is_letter {
                    COLORS[scramble(seed + line * 7 + column / 9) % COLORS.len()]
                } else {
                    background
                }
            };
            pixels.extend(color);
        }
    }
    let wide = MARK * MARKS;
    if marked {
        for (left, top) in [(0, 0), (width - wide, height - wide)] {
            for y in 0..wide {
                for x in 0..wide {
                    let bit = y / MARK * MARKS + x / MARK;
                    let color = if PATTERN >> bit & 1 == 1 { ONE } else { ZERO };
                    let at = ((top + y) * width + left + x) * PIXEL;
                    pixels[at..at + PIXEL].copy_from_slice(&color);
                }
            }
        }
    }
    pixels
}
