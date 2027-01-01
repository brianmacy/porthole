//! Draws a porthole: the sea behind yellow brass, or a steel cover when nobody is there. Also the app's icon, and the picture behind
//! the disk image's window.

use std::{
    f64::consts::TAU,
    ptr::{NonNull, null_mut},
};

use anyhow::{Context, Result};
use block2::RcBlock;
use objc2::{
    AnyThread,
    rc::Retained,
    runtime::{AnyObject, Bool},
};
use objc2_app_kit::{
    NSAppearance, NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSBezierPath,
    NSBitmapImageFileType, NSBitmapImageRep, NSColor, NSDeviceRGBColorSpace, NSFont,
    NSFontAttributeName, NSFontWeightSemibold, NSForegroundColorAttributeName, NSGraphicsContext,
    NSImage, NSLineCapStyle, NSLineJoinStyle, NSStringDrawing,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSArray, NSAttributedStringKey, NSDictionary, NSString, ns_string};

/// Width and height of the drawing. Everything below is in these units.
const SIDE: f64 = 120.0;
const CENTER: f64 = SIDE / 2.0;
const FLANGE: f64 = 59.0;
const GLASS: f64 = 43.0;
const BOLTS: u32 = 8;

/// The blue and the yellow of the owner's design system, on light and on dark.
const BLUE: u32 = 0x00_57_b7;
const BLUE_ON_DARK: u32 = 0x43_89_dd;
const YELLOW: u32 = 0xff_d7_00;
const YELLOW_ON_DARK: u32 = 0xfb_de_4a;
/// A light that is on, in macOS's own green, and its edge.
const GREEN: u32 = 0x34_c7_59;
const GREEN_ON_DARK: u32 = 0x30_d1_58;
const GREEN_LINE: u32 = 0x1f_8a_3b;
const GREEN_LINE_ON_DARK: u32 = 0x24_9a_43;
const ALERT: u32 = 0xbf_2a_22;
const ALERT_ON_DARK: u32 = 0xff_6b_5e;
const INK: u32 = 0x1d_1d_1f;
const INK_ON_DARK: u32 = 0xf5_f5_f7;
const BRASS_LIGHT: u32 = 0xff_f3_b0;
const BRASS_DARK: u32 = 0x8f_6a_00;
const STEEL: u32 = 0x8b_95_9c;
const STEEL_LIGHT: u32 = 0xb9_c2_c8;
const STEEL_DARK: u32 = 0x5a_64_6b;

/// The brass, and what is behind the glass.
struct Sea {
    brass: u32,
    sky: u32,
    far: u32,
    near: u32,
}

// The water is blue throughout: yellow belongs to the brass and the sun, or the two run together.
const DAY: Sea = Sea {
    brass: YELLOW,
    sky: 0xbf_dc_f7,
    far: BLUE_ON_DARK,
    near: 0x00_3f_87,
};
const NIGHT: Sea = Sea {
    brass: YELLOW_ON_DARK,
    sky: 0x0a_2a_5e,
    far: 0x2a_69_b5,
    near: BLUE_ON_DARK,
};

fn fill(shade: u32, path: &NSBezierPath) {
    color(shade).setFill();
    path.fill();
}

fn circle(x: f64, y: f64, radius: f64) -> Retained<NSBezierPath> {
    let corner = CGPoint::new(x - radius, y - radius);
    let size = CGSize::new(2.0 * radius, 2.0 * radius);
    NSBezierPath::bezierPathWithOvalInRect(CGRect::new(corner, size))
}

/// Everything below a wave that starts at `level`.
fn wave(level: f64, height: f64, phase: f64) -> Retained<NSBezierPath> {
    let sides = (CENTER - GLASS - 1.0, CENTER + GLASS + 1.0);
    waves(sides, SIDE, level, height, 46.0, phase)
}

/// Everything between `bottom` and a wave around `level` that repeats every `length`.
fn waves(
    (left, right): (f64, f64),
    bottom: f64,
    level: f64,
    height: f64,
    length: f64,
    phase: f64,
) -> Retained<NSBezierPath> {
    let path = NSBezierPath::bezierPath();
    path.moveToPoint(CGPoint::new(left, bottom));
    let mut x = left;
    while x <= right {
        let y = level + height * (TAU * (x / length + phase)).sin();
        path.lineToPoint(CGPoint::new(x, y));
        x += 1.0;
    }
    path.lineToPoint(CGPoint::new(right, bottom));
    path.closePath();
    path
}

/// What there is to see through it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum View {
    /// The sea and the sun: this Mac is known.
    Sun,
    /// Only the sea.
    Sea,
    /// A steel cover: nobody is there.
    Cover,
}

/// Draws into the current graphics context, with y going down. `phase` from 0 to 1 moves the waves.
fn draw(view: View, dark: bool, phase: f64) {
    let open = view != View::Cover;
    let sea = if dark { NIGHT } else { DAY };
    let (metal, light, shade) = if open {
        (sea.brass, BRASS_LIGHT, BRASS_DARK)
    } else {
        (STEEL, STEEL_LIGHT, STEEL_DARK)
    };
    fill(shade, &circle(CENTER, CENTER + 1.0, FLANGE));
    let flange = circle(CENTER, CENTER, FLANGE - 0.5);
    fill(metal, &flange);
    if open {
        // Yellow needs an edge on a light window.
        color(shade).setStroke();
        flange.setLineWidth(1.5);
        flange.stroke();
    }
    for bolt in 0..BOLTS {
        let angle = TAU * (f64::from(bolt) + 0.5) / f64::from(BOLTS);
        let radius = (FLANGE + GLASS) / 2.0 + 1.0;
        let (x, y) = (CENTER + radius * angle.cos(), CENTER + radius * angle.sin());
        fill(shade, &circle(x, y + 0.6, 3.0));
        fill(light, &circle(x, y - 0.2, 2.4));
    }
    fill(light, &circle(CENTER, CENTER, GLASS + 3.0));
    fill(shade, &circle(CENTER, CENTER - 0.8, GLASS + 1.2));
    let glass = circle(CENTER, CENTER, GLASS);
    NSGraphicsContext::saveGraphicsState_class();
    glass.addClip();
    if open {
        fill(sea.sky, &glass);
        if view == View::Sun {
            let sun = circle(CENTER + 15.0, CENTER - 17.0, 8.0);
            fill(YELLOW, &sun);
            if !dark {
                // Nearly as bright as the sky, which somebody who sees no colors could not tell apart.
                color(BRASS_DARK).setStroke();
                sun.setLineWidth(1.5);
                sun.stroke();
            }
        }
        fill(sea.far, &wave(CENTER + 4.0, 1.8, phase + 0.35));
        fill(sea.near, &wave(CENTER + 15.0, 3.2, phase));
    } else {
        fill(metal, &glass);
        for rib in [-19.0, 0.0, 19.0] {
            let bar = |y, color| {
                let corner = CGPoint::new(CENTER - GLASS + 9.0, CENTER + rib + y);
                let area = CGRect::new(corner, CGSize::new(2.0 * GLASS - 18.0, 4.0));
                let bar = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(area, 2.0, 2.0);
                fill(color, &bar);
            };
            bar(-1.0, shade);
            bar(-2.2, light);
        }
    }
    NSGraphicsContext::restoreGraphicsState_class();
}

/// A color of the menu bar icon and of small signs: the light one or the dark one, whatever they are drawn on.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Tint {
    Ink,
    Blue,
    /// It works. Never for anything that waits or is wrong.
    Green,
    GreenLine,
    /// Something is wrong. Always with a sign and words.
    Alert,
}

impl Tint {
    pub(crate) fn color(self, dark: bool) -> Retained<NSColor> {
        color(match (self, dark) {
            (Tint::Ink, false) => INK,
            (Tint::Ink, true) => INK_ON_DARK,
            (Tint::Blue, false) => BLUE,
            (Tint::Blue, true) => BLUE_ON_DARK,
            (Tint::Green, false) => GREEN,
            (Tint::Green, true) => GREEN_ON_DARK,
            (Tint::GreenLine, false) => GREEN_LINE,
            (Tint::GreenLine, true) => GREEN_LINE_ON_DARK,
            (Tint::Alert, false) => ALERT,
            (Tint::Alert, true) => ALERT_ON_DARK,
        })
    }

    /// The color that follows whatever it is drawn on.
    pub(crate) fn adaptive(self) -> Retained<NSColor> {
        let provider = RcBlock::new(move |appearance: NonNull<NSAppearance>| {
            // SAFETY: AppKit passes a valid appearance for the time of the call.
            let dark = is_dark_in(unsafe { appearance.as_ref() });
            let color = Retained::autorelease_return(self.color(dark));
            NonNull::new(color).expect("a color")
        });
        // SAFETY: the block returns an autoreleased color, as AppKit asks, and holds only a number.
        unsafe { NSColor::colorWithName_dynamicProvider(None, &provider) }
    }
}

/// A light `side` points wide, such as beside "Ready": green if it is `lit`, as yellow would say that something is wrong,
/// and only a ring if not.
pub(crate) fn lamp(side: f64, lit: bool) -> Retained<NSImage> {
    let handler = RcBlock::new(move |_: CGRect| {
        let dark = is_dark();
        let lamp = circle(side / 2.0, side / 2.0, side / 2.0 - 0.75);
        if lit {
            Tint::Green.color(dark).setFill();
            lamp.fill();
            Tint::GreenLine.color(dark).setStroke();
            lamp.setLineWidth(1.0);
        } else {
            NSColor::secondaryLabelColor().setStroke();
            lamp.setLineWidth(1.5);
        }
        lamp.stroke();
        Bool::YES
    });
    NSImage::imageWithSize_flipped_drawingHandler(CGSize::new(side, side), true, &handler)
}

/// Whether what is being drawn now is drawn on something dark.
pub(crate) fn is_dark() -> bool {
    is_dark_in(&NSAppearance::currentDrawingAppearance())
}

fn is_dark_in(appearance: &NSAppearance) -> bool {
    // SAFETY: immutable constants.
    let names = unsafe { [NSAppearanceNameAqua, NSAppearanceNameDarkAqua] };
    appearance
        .bestMatchFromAppearancesWithNames(&NSArray::from_slice(&names))
        .is_some_and(|best| &*best == names[1])
}

/// The sign that a window is open, at the lower right of the porthole.
fn window_badge() {
    let (x, y, radius) = (CENTER + 41.0, CENTER + 41.0, 17.0);
    NSColor::windowBackgroundColor().setFill();
    circle(x, y, radius + 3.0).fill();
    Tint::Blue.color(false).setFill();
    circle(x, y, radius).fill();
    let frame = CGRect::new(CGPoint::new(x - 8.0, y - 6.5), CGSize::new(16.0, 13.0));
    let window = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(frame, 2.5, 2.5);
    window.moveToPoint(CGPoint::new(x - 8.0, y - 2.5));
    window.lineToPoint(CGPoint::new(x + 8.0, y - 2.5));
    window.setLineWidth(1.8);
    color(0xff_ff_ff).setStroke();
    window.stroke();
}

/// A picture `side` points wide that adapts to light and dark. `seed` gives each its own waves. With a sign if its window is
/// `open`.
pub(crate) fn image(view: View, open: bool, seed: &str, side: f64) -> Retained<NSImage> {
    let phase = seed
        .bytes()
        .fold(0_u8, |sum, byte| sum.wrapping_mul(31).wrapping_add(byte));
    let phase = f64::from(phase) / 256.0;
    let handler = RcBlock::new(move |area: CGRect| {
        scale(area.size.width / SIDE);
        draw(view, is_dark(), phase);
        if open {
            window_badge();
        }
        Bool::YES
    });
    NSImage::imageWithSize_flipped_drawingHandler(CGSize::new(side, side), true, &handler)
}

/// An app's `icon` with the red sign that something is wrong, at the lower right.
pub(crate) fn with_warning(icon: Retained<NSImage>) -> Retained<NSImage> {
    const ICON: f64 = 64.0;
    let handler = RcBlock::new(move |area: CGRect| {
        icon.drawInRect(area);
        let dark = is_dark();
        let corners = |by: f64| {
            let sign = NSBezierPath::bezierPath();
            sign.moveToPoint(CGPoint::new(47.0, 34.0 - by));
            sign.lineToPoint(CGPoint::new(61.0 + by, 59.0 + by / 2.0));
            sign.lineToPoint(CGPoint::new(33.0 - by, 59.0 + by / 2.0));
            sign.closePath();
            sign.setLineWidth(5.0);
            sign.setLineJoinStyle(NSLineJoinStyle::Round);
            sign.fill();
            sign.stroke();
        };
        NSColor::windowBackgroundColor().set();
        corners(2.0);
        Tint::Alert.color(dark).set();
        corners(-1.0);
        color(if dark { INK } else { 0xff_ff_ff }).set();
        let mark = CGRect::new(CGPoint::new(45.4, 41.0), CGSize::new(3.2, 9.5));
        NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(mark, 1.6, 1.6).fill();
        circle(47.0, 54.6, 1.9).fill();
        Bool::YES
    });
    let size = CGSize::new(ICON, ICON);
    let image = NSImage::imageWithSize_flipped_drawingHandler(size, true, &handler);
    image.setAccessibilityDescription(Some(ns_string!("Problem")));
    image
}

fn scale(factor: f64) {
    let transform = objc2_foundation::NSAffineTransform::transform();
    transform.scaleBy(factor);
    objc2_app_kit::NSAffineTransformNSAppKitAdditions::concat(&*transform);
}

/// A PNG of `width` by `height` pixels that `draw` paints, with y going up. `points` is its size for screens.
fn picture(width: usize, height: usize, points: CGSize, draw: impl FnOnce()) -> Result<Vec<u8>> {
    let (wide, high) = (isize::try_from(width)?, isize::try_from(height)?);
    // SAFETY: without planes AppKit allocates them itself, and the numbers fit together.
    let bitmap = unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(), null_mut(), wide, high, 8, 4, true, false, NSDeviceRGBColorSpace, 0, 0,
        )
    }
    .context("no memory for the picture")?;
    let context =
        NSGraphicsContext::graphicsContextWithBitmapImageRep(&bitmap).context("no context")?;
    NSGraphicsContext::saveGraphicsState_class();
    NSGraphicsContext::setCurrentContext(Some(&context));
    draw();
    NSGraphicsContext::restoreGraphicsState_class();
    bitmap.setSize(points);
    png(&bitmap)
}

/// The app's icon as a PNG with `side` pixels: a porthole in the hull.
pub fn icon(side: usize) -> Result<Vec<u8>> {
    let pixels = side as f64;
    picture(side, side, CGSize::new(pixels, pixels), || {
        // Apple's grid: the shape covers 824 of 1024.
        let unit = pixels / 1024.0;
        let corner = CGPoint::new(100.0 * unit, 100.0 * unit);
        let hull = CGRect::new(corner, CGSize::new(824.0 * unit, 824.0 * unit));
        let radius = 189.5 * unit;
        let shape = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(hull, radius, radius);
        fill(BLUE, &shape);
        let transform = objc2_foundation::NSAffineTransform::transform();
        let width = 659.0 * unit;
        // Bitmaps have y going up.
        let edge = (pixels - width) / 2.0;
        transform.translateXBy_yBy(edge, pixels - edge);
        transform.scaleXBy_yBy(width / SIDE, -width / SIDE);
        objc2_app_kit::NSAffineTransformNSAppKitAdditions::concat(&*transform);
        draw(View::Sun, false, 0.1);
    })
}

/// Where things are in the disk image's window, in points from its top left corner.
#[derive(Clone, Debug)]
pub struct Window {
    /// Size of the window's inside.
    pub width: f64,
    /// Size of the window's inside.
    pub height: f64,
    /// Middle of the app's icon.
    pub app: (f64, f64),
    /// Middle of the Applications folder's icon.
    pub folder: (f64, f64),
    /// Width of an icon.
    pub icon: f64,
    /// What to do, written across the top.
    pub heading: String,
}

/// Height of the band of hull at the top of the disk image's window.
const BAND: f64 = 96.0;
const RIVET: u32 = 0x3a_7b_c8;
/// Neither light nor dark, so that black names in light mode and white ones in dark mode can both be read.
const SEA: u32 = 0x3a_7b_c8;
const FAR_SEA: u32 = 0x1d_69_c0;

/// The picture behind the disk image's window as a PNG, `scale` pixels to the point: a heading on the hull, and an arrow over
/// the sea from the app to the Applications folder. Finder writes the icons' names in black or white, so neither may be lost.
pub fn window_background(window: &Window, scale: usize) -> Result<Vec<u8>> {
    let (width, height) = (window.width, window.height);
    let pixels = |points: f64| (points * scale as f64).round() as usize;
    let size = CGSize::new(width, height);
    picture(pixels(width), pixels(height), size, || {
        self::scale(scale as f64);
        // Points from the top, as Finder counts them, to points from the bottom, as the bitmap does.
        let up = |y: f64| height - y;
        fill(
            SEA,
            &NSBezierPath::bezierPathWithRect(CGRect::new(CGPoint::ZERO, size)),
        );
        fill(
            FAR_SEA,
            &waves((0.0, width), 0.0, up(height - 62.0), 4.0, 170.0, 0.2),
        );
        fill(
            BLUE,
            &waves((0.0, width), 0.0, up(height - 34.0), 5.0, 230.0, 0.65),
        );
        let band = CGRect::new(CGPoint::new(0.0, up(BAND)), CGSize::new(width, BAND));
        fill(BLUE, &NSBezierPath::bezierPathWithRect(band));
        let mut x = 16.0;
        while x < width {
            for y in [10.0, BAND - 10.0] {
                fill(RIVET, &circle(x, up(y), 2.6));
            }
            x += 32.0;
        }
        heading(&window.heading, width / 2.0, up(BAND / 2.0));
        let gap = window.icon / 2.0 + 24.0;
        arrow(window.app.0 + gap, window.folder.0 - gap, up(window.app.1));
    })
}

fn color(color: u32) -> Retained<NSColor> {
    let part = |shift: u32| f64::from(color >> shift & 0xff) / 255.0;
    NSColor::colorWithSRGBRed_green_blue_alpha(part(16), part(8), part(0), 1.0)
}

/// `text` in white, centred on `x` and `y`.
fn heading(text: &str, x: f64, y: f64) {
    let text = NSString::from_str(text);
    // SAFETY: immutable constants.
    let (keys, weight) = unsafe {
        let keys: [&NSAttributedStringKey; 2] =
            [NSFontAttributeName, NSForegroundColorAttributeName];
        (keys, NSFontWeightSemibold)
    };
    let font = NSFont::systemFontOfSize_weight(24.0, weight);
    let white = color(0xff_ff_ff);
    let values: [&AnyObject; 2] = [&font, &white];
    let attributes = NSDictionary::from_slices(&keys, &values);
    // SAFETY: the font and the colour are what these keys want.
    unsafe {
        let size = text.sizeWithAttributes(Some(&attributes));
        let corner = CGPoint::new(x - size.width / 2.0, y - size.height / 2.0);
        text.drawAtPoint_withAttributes(corner, Some(&attributes));
    }
}

/// A brass arrow at the height `y`, pointing from `from` to `to`, like the one in the README.
fn arrow(from: f64, to: f64, y: f64) {
    let path = NSBezierPath::bezierPath();
    path.moveToPoint(CGPoint::new(from, y));
    path.lineToPoint(CGPoint::new(to, y));
    path.moveToPoint(CGPoint::new(to - 22.0, y + 17.0));
    path.lineToPoint(CGPoint::new(to, y));
    path.lineToPoint(CGPoint::new(to - 22.0, y - 17.0));
    path.setLineCapStyle(NSLineCapStyle::Round);
    path.setLineJoinStyle(NSLineJoinStyle::Round);
    for (shade, width) in [(BRASS_DARK, 12.0), (YELLOW, 7.0)] {
        color(shade).setStroke();
        path.setLineWidth(width);
        path.stroke();
    }
}

pub(crate) fn png(bitmap: &NSBitmapImageRep) -> Result<Vec<u8>> {
    // SAFETY: no properties, so none has a wrong type.
    let data = unsafe {
        bitmap.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new())
    };
    Ok(data.context("no PNG")?.to_vec())
}

#[cfg(test)]
mod tests {
    use objc2_foundation::NSData;

    use super::*;

    /// As package/disk-image.json has it.
    fn window() -> Window {
        Window {
            width: 640.0,
            height: 400.0,
            app: (170.0, 220.0),
            folder: (470.0, 220.0),
            icon: 128.0,
            heading: "Drag Porthole to Applications".into(),
        }
    }

    /// Whether the picture has nearly `expected` at `x`, `y` points from its top left corner.
    fn has(picture: &NSBitmapImageRep, scale: f64, (x, y): (f64, f64), expected: u32) -> bool {
        let pixel = |points: f64| (points * scale) as isize;
        let found = picture.colorAtX_y(pixel(x), pixel(y)).expect("a pixel");
        let found = [
            found.redComponent(),
            found.greenComponent(),
            found.blueComponent(),
        ];
        let wanted = [16, 8, 0].map(|shift| f64::from(expected >> shift & 0xff) / 255.0);
        found
            .iter()
            .zip(wanted)
            .all(|(found, wanted)| (found - wanted).abs() < 0.03)
    }

    #[test]
    fn the_icon_has_blue_water_in_a_yellow_rim() -> Result<()> {
        let png = icon(1024)?;
        let icon = NSBitmapImageRep::imageRepWithData(&NSData::with_bytes(&png))
            .context("not a picture")?;
        // From the porthole's units to pixels.
        let at = |x: f64, y: f64| {
            let pixel = |units: f64| 512.0 + (units - CENTER) * 659.0 / SIDE;
            (pixel(x), pixel(y))
        };
        assert!(has(&icon, 1.0, at(CENTER, 6.0), YELLOW), "the rim");
        assert!(has(&icon, 1.0, at(75.0, 43.0), YELLOW), "the sun");
        assert!(has(&icon, 1.0, at(40.0, 40.0), DAY.sky), "the sky");
        assert!(has(&icon, 1.0, at(CENTER, 95.0), DAY.near), "the water");
        assert!(has(&icon, 1.0, (120.0, 512.0), BLUE), "the tile");
        Ok(())
    }

    #[test]
    fn a_light_is_green_when_lit_and_empty_when_not() {
        // SAFETY: immutable constants.
        let names = unsafe { [NSAppearanceNameAqua, NSAppearanceNameDarkAqua] };
        for (name, green) in names.into_iter().zip([GREEN, GREEN_ON_DARK]) {
            let appearance = NSAppearance::appearanceNamed(name).expect("one of macOS's own");
            appearance.performAsCurrentDrawingAppearance(&RcBlock::new(move || {
                let picture = |lit| {
                    let data = lamp(9.0, lit).TIFFRepresentation().expect("a picture");
                    NSBitmapImageRep::imageRepWithData(&data).expect("a picture")
                };
                let (on, off) = (picture(true), picture(false));
                let scale = on.pixelsWide() as f64 / 9.0;
                assert!(has(&on, scale, (4.5, 4.5), green), "lit");
                let middle = (4.5 * scale) as isize;
                let inside = off.colorAtX_y(middle, middle).expect("a pixel");
                assert!(inside.alphaComponent() < 0.01, "only a ring");
            }));
        }
    }

    #[test]
    fn the_disk_image_background_is_sharp_on_every_screen() -> Result<()> {
        for scale in [1, 2] {
            let png = window_background(&window(), scale)?;
            let picture = NSBitmapImageRep::imageRepWithData(&NSData::with_bytes(&png))
                .context("not a picture")?;
            let pixels = isize::try_from(scale)?;
            assert_eq!(
                (picture.pixelsWide(), picture.pixelsHigh()),
                (640 * pixels, 400 * pixels)
            );
            assert_eq!(
                picture.size(),
                CGSize::new(640.0, 400.0),
                "Finder needs the size in points"
            );
            let scale = scale as f64;
            assert!(
                has(&picture, scale, (4.0, 48.0), BLUE),
                "the band at the top"
            );
            assert!(
                has(&picture, scale, (320.0, 300.0), SEA),
                "where the names are"
            );
            assert!(
                has(&picture, scale, (320.0, 220.0), YELLOW),
                "the arrow, between the icons"
            );
            assert!(
                has(&picture, scale, (320.0, 396.0), BLUE),
                "the sea at the bottom"
            );
        }
        Ok(())
    }
}
