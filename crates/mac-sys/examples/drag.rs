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

#[path = "../../bench/src/window.rs"]
mod window;

use window::{PIXEL, SPEED, TOP, WINDOW, picture, place};

const MAX: (usize, usize) = (5120, 2880);
/// As the agent's.
const HERTZ: f64 = 120.0;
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
