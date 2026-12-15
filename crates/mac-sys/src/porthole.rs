//! Draws a porthole: the sea behind brass, or a steel cover when nobody is there. Also the app's icon, and the picture behind
//! the disk image's window.

use std::{f64::consts::TAU, ptr::null_mut};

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
use objc2_foundation::{NSArray, NSAttributedStringKey, NSDictionary, NSString};

/// Width and height of the drawing. Everything below is in these units.
const SIDE: f64 = 120.0;
const CENTER: f64 = SIDE / 2.0;
const FLANGE: f64 = 59.0;
const GLASS: f64 = 43.0;
const BOLTS: u32 = 8;

const BRASS: u32 = 0xb5_8a_42;
const BRASS_LIGHT: u32 = 0xe3_c4_86;
const BRASS_DARK: u32 = 0x7a_59_22;
const STEEL: u32 = 0x8b_95_9c;
const STEEL_LIGHT: u32 = 0xb9_c2_c8;
const STEEL_DARK: u32 = 0x5a_64_6b;
const HULL: u32 = 0x1d_3f_5c;

/// What is behind the glass.
struct Sea {
    sky: u32,
    light: u32,
    far: u32,
    near: u32,
}

const DAY: Sea = Sea {
    sky: 0xc4_e1_ea,
    light: 0xff_f3_d0,
    far: 0x4d_98_b8,
    near: 0x1f_66_8c,
};
const NIGHT: Sea = Sea {
    sky: 0x16_24_47,
    light: 0xe8_e6_d8,
    far: 0x1d_46_6b,
    near: 0x0f_2c_4a,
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

/// Draws into the current graphics context, with y going down. `phase` from 0 to 1 moves the waves.
fn draw(open: bool, dark: bool, phase: f64) {
    let (metal, light, shade) = if open {
        (BRASS, BRASS_LIGHT, BRASS_DARK)
    } else {
        (STEEL, STEEL_LIGHT, STEEL_DARK)
    };
    fill(shade, &circle(CENTER, CENTER + 1.0, FLANGE));
    fill(metal, &circle(CENTER, CENTER, FLANGE - 0.5));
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
        let sea = if dark { NIGHT } else { DAY };
        fill(sea.sky, &glass);
        fill(sea.light, &circle(CENTER + 15.0, CENTER - 17.0, 7.5));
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

fn is_dark() -> bool {
    // SAFETY: immutable constants.
    let names = unsafe { [NSAppearanceNameAqua, NSAppearanceNameDarkAqua] };
    NSAppearance::currentDrawingAppearance()
        .bestMatchFromAppearancesWithNames(&NSArray::from_slice(&names))
        .is_some_and(|best| &*best == names[1])
}

/// A picture `side` points wide that adapts to light and dark. `seed` gives each its own waves.
pub(crate) fn image(open: bool, seed: &str, side: f64) -> Retained<NSImage> {
    let phase = seed
        .bytes()
        .fold(0_u8, |sum, byte| sum.wrapping_mul(31).wrapping_add(byte));
    let phase = f64::from(phase) / 256.0;
    let handler = RcBlock::new(move |area: CGRect| {
        scale(area.size.width / SIDE);
        draw(open, is_dark(), phase);
        Bool::YES
    });
    NSImage::imageWithSize_flipped_drawingHandler(CGSize::new(side, side), true, &handler)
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
        let radius = 185.0 * unit;
        let shape = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(hull, radius, radius);
        fill(HULL, &shape);
        let transform = objc2_foundation::NSAffineTransform::transform();
        let width = 640.0 * unit;
        // Bitmaps have y going up.
        let edge = (pixels - width) / 2.0;
        transform.translateXBy_yBy(edge, pixels - edge);
        transform.scaleXBy_yBy(width / SIDE, -width / SIDE);
        objc2_app_kit::NSAffineTransformNSAppKitAdditions::concat(&*transform);
        draw(true, false, 0.1);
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
const RIVET: u32 = 0x2c_52_72;
/// Between the far and the near sea, so that black names in light mode and white ones in dark mode can both be read.
const SEA: u32 = 0x2f_7f_a3;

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
            DAY.far,
            &waves((0.0, width), 0.0, up(height - 62.0), 4.0, 170.0, 0.2),
        );
        fill(
            DAY.near,
            &waves((0.0, width), 0.0, up(height - 34.0), 5.0, 230.0, 0.65),
        );
        let band = CGRect::new(CGPoint::new(0.0, up(BAND)), CGSize::new(width, BAND));
        fill(HULL, &NSBezierPath::bezierPathWithRect(band));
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
    for (shade, width) in [(BRASS_DARK, 12.0), (DAY.light, 7.0)] {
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
                has(&picture, scale, (4.0, 48.0), HULL),
                "the band at the top"
            );
            assert!(
                has(&picture, scale, (320.0, 300.0), SEA),
                "where the names are"
            );
            assert!(
                has(&picture, scale, (320.0, 220.0), DAY.light),
                "the arrow, between the icons"
            );
            assert!(
                has(&picture, scale, (320.0, 396.0), DAY.near),
                "the sea at the bottom"
            );
        }
        Ok(())
    }
}
