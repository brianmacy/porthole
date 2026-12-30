//! Drags a real window over a detailed background on a virtual display, for `cargo bench -p bench -- drag`. Nothing appears on any other
//! display.
//!
//! Writes the display's number. Then each line that it reads, such as `10 60`, is a drag of so many seconds with so many steps per
//! second. For each step it writes where the window's upper left corner is about to be, in pixels, and at last an empty line. It ends when
//! there is nothing more to read.

use std::{
    env,
    io::{self, Write},
    process, thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use dispatch2::{MainThreadBound, run_on_main};
use mac_sys::{app, display::Virtual};
use objc2::{MainThreadMarker, MainThreadOnly, rc::Retained};
use objc2_app_kit::{NSBackingStoreType, NSWindow, NSWindowStyleMask};
use objc2_core_foundation::{CFData, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    CGBitmapInfo, CGColorRenderingIntent, CGColorSpace, CGDataProvider, CGDisplayBounds, CGImage,
    CGImageAlphaInfo, CGImageByteOrderInfo, CGMainDisplayID, kCGColorSpaceSRGB,
};
use objc2_foundation::{NSPoint, NSRect, NSSize};

const MAX: (usize, usize) = (5120, 2880);
/// As the agent's.
const HERTZ: f64 = 120.0;
const PIXEL: usize = 4;
/// Of the window, in pixels.
const WINDOW: (usize, usize) = (1600, 1000);
/// Pixels per second, as when a hand drags quickly.
const SPEED: f64 = 1500.0;
/// The window stays so many pixels below the display's upper edge, or the menu bar would cover its first mark.
const TOP: usize = 80;
/// The squares by which the benchmark finds the window, in its upper left and its lower right corner: 4x4 of 8 pixels. The benchmark has the
/// same numbers.
const MARK: usize = 8;
const MARKS: usize = 4;
const PATTERN: u32 = 0b1011_0010_0111_1000;
const ONE: [u8; PIXEL] = [0, 255, 0, 255];
const ZERO: [u8; PIXEL] = [255, 0, 255, 255];

fn main() -> Result<()> {
    let mut size = env::args().skip(1).map(|it| it.parse::<usize>());
    let mut next = || {
        size.next()
            .context("give the width and the height")?
            .context("a number")
    };
    let size = (next()?, next()?);
    ensure!(
        size.0 > WINDOW.0 && size.1 > WINDOW.1 + TOP,
        "too small for the window"
    );
    thread::spawn(move || {
        let result = drag(size);
        if let Err(e) = &result {
            eprintln!("{e:#}");
        }
        process::exit(result.is_err().into());
    });
    app::run_in_background()
}

fn drag(size: (usize, usize)) -> Result<()> {
    let display = Virtual::create("Porthole test", MAX, HERTZ)?;
    display.resize(size.0, size.1)?;
    let (behind, window) = (picture(size, 0, false), picture(WINDOW, 5_000, true));
    let bounds = CGDisplayBounds(display.id);
    let windows = run_on_main(|main| {
        let behind = open(main, bounds, (0, 0), size, &behind)?;
        let window = open(main, bounds, (0, TOP), WINDOW, &window)?;
        window.setHasShadow(true);
        anyhow::Ok(MainThreadBound::new([behind, window], main))
    })?;
    let mut out = io::stdout().lock();
    writeln!(out, "{}", display.id)?;
    let mut driven = 0.0;
    for line in io::stdin().lines() {
        let line = line?;
        let (seconds, hertz) = line.split_once(' ').context("two numbers")?;
        let (seconds, hertz): (f64, f64) = (seconds.parse()?, hertz.parse()?);
        let started = Instant::now();
        for step in 1..=(seconds * hertz) as usize {
            driven += SPEED / hertz;
            let at = place(driven, (size.0 - WINDOW.0, size.1 - WINDOW.1 - TOP));
            writeln!(out, "{} {}", at.0, at.1)?;
            run_on_main(|main| {
                let area = area(bounds, at, WINDOW);
                windows.get(main)[1].setFrameOrigin(area.origin);
            });
            let next = started + Duration::from_secs_f64(step as f64 / hertz);
            thread::sleep(next.saturating_duration_since(Instant::now()));
        }
        writeln!(out)?;
    }
    // Before the display, or macOS would put them on another one.
    run_on_main(|main| windows.get(main).iter().for_each(|it| it.orderOut(None)));
    Ok(())
}

/// Where the window is after so many pixels: back and forth, and slowly up and down. Whole points, as a hand drags it.
fn place(driven: f64, room: (usize, usize)) -> (usize, usize) {
    let bounce = |driven: f64, room: usize| {
        let room = room as f64;
        let place = driven % (2.0 * room);
        (place.min(2.0 * room - place) / 2.0) as usize * 2
    };
    (bounce(driven, room.0), TOP + bounce(driven * 0.37, room.1))
}

/// Pixels from the display's upper left corner, as AppKit has it: points from the lower left corner of the main display.
fn area(display: CGRect, at: (usize, usize), size: (usize, usize)) -> NSRect {
    let points = |pixels: usize| pixels as f64 / 2.0;
    let main = CGDisplayBounds(CGMainDisplayID()).size.height;
    let top = display.origin.y + points(at.1);
    NSRect::new(
        NSPoint::new(display.origin.x + points(at.0), main - top - points(size.1)),
        NSSize::new(points(size.0), points(size.1)),
    )
}

fn open(
    main: MainThreadMarker,
    display: CGRect,
    at: (usize, usize),
    size: (usize, usize),
    pixels: &[u8],
) -> Result<Retained<NSWindow>> {
    // SAFETY: called on the main thread, with values of the declared types.
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(main),
            area(display, at, size),
            NSWindowStyleMask::Borderless,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    // SAFETY: we keep a reference of our own, so closing must not release it.
    unsafe { window.setReleasedWhenClosed(false) };
    window.setIgnoresMouseEvents(true);
    let view = window.contentView().context("a window without a view")?;
    view.setWantsLayer(true);
    let layer = view.layer().context("a view without a layer")?;
    let image = image(size, pixels)?;
    // SAFETY: Apple documents a CGImage as contents, and the layer retains it.
    unsafe { layer.setContents(Some(image.as_ref())) };
    let frame = window.frame();
    let middle = CGPoint::new(frame.origin.x + frame.size.width / 2.0, frame.origin.y);
    let main_height = CGDisplayBounds(CGMainDisplayID()).size.height;
    let CGSize { width, .. } = display.size;
    let inside = (display.origin.x..display.origin.x + width).contains(&middle.x)
        && main_height - middle.y <= display.origin.y + display.size.height;
    ensure!(inside, "the window would be on another display");
    // Whoever works on this Mac keeps the keyboard.
    window.orderFrontRegardless();
    Ok(window)
}

fn image(
    (width, height): (usize, usize),
    pixels: &[u8],
) -> Result<objc2_core_foundation::CFRetained<CGImage>> {
    let data = CFData::from_bytes(pixels);
    let provider = CGDataProvider::with_cf_data(Some(&data)).context("no data")?;
    // SAFETY: an immutable constant.
    let colors = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB })).context("no sRGB")?;
    let kind =
        CGBitmapInfo(CGImageAlphaInfo::NoneSkipFirst.0 | CGImageByteOrderInfo::Order32Little.0);
    // SAFETY: the provider has `height` rows of `width` pixels with 4 bytes, and there is no decode array.
    let image = unsafe {
        CGImage::new(
            width,
            height,
            8,
            8 * PIXEL,
            width * PIXEL,
            Some(&colors),
            kind,
            Some(&provider),
            std::ptr::null(),
            false,
            CGColorRenderingIntent::RenderingIntentDefault,
        )
    };
    image.context("macOS refused the picture")
}

/// Always the same numbers.
fn scramble(number: usize) -> usize {
    let mixed = (number as u64 ^ 0x5bd1_e995).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    (mixed ^ (mixed >> 29)) as usize
}

/// Something like text on the left, and something like a photo on the right.
fn picture((width, height): (usize, usize), seed: usize, marked: bool) -> Vec<u8> {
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
