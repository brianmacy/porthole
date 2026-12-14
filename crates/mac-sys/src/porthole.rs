//! Draws a porthole: the sea behind brass, or a steel cover when nobody is there. Also the app's icon.

use std::{f64::consts::TAU, ptr::null_mut};

use anyhow::{Context, Result};
use block2::RcBlock;
use objc2::{AnyThread, rc::Retained, runtime::Bool};
use objc2_app_kit::{
    NSAppearance, NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSBezierPath,
    NSBitmapImageFileType, NSBitmapImageRep, NSColor, NSDeviceRGBColorSpace, NSGraphicsContext,
    NSImage,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSArray, NSDictionary};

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

fn fill(color: u32, path: &NSBezierPath) {
    let part = |shift: u32| f64::from(color >> shift & 0xff) / 255.0;
    NSColor::colorWithSRGBRed_green_blue_alpha(part(16), part(8), part(0), 1.0).setFill();
    path.fill();
}

fn circle(x: f64, y: f64, radius: f64) -> Retained<NSBezierPath> {
    let corner = CGPoint::new(x - radius, y - radius);
    let size = CGSize::new(2.0 * radius, 2.0 * radius);
    NSBezierPath::bezierPathWithOvalInRect(CGRect::new(corner, size))
}

/// Everything below a wave that starts at `level`.
fn wave(level: f64, height: f64, phase: f64) -> Retained<NSBezierPath> {
    let path = NSBezierPath::bezierPath();
    let (left, right) = (CENTER - GLASS - 1.0, CENTER + GLASS + 1.0);
    path.moveToPoint(CGPoint::new(left, SIDE));
    let mut x = left;
    while x <= right {
        let y = level + height * (TAU * (x / 46.0 + phase)).sin();
        path.lineToPoint(CGPoint::new(x, y));
        x += 1.0;
    }
    path.lineToPoint(CGPoint::new(right, SIDE));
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

/// The app's icon as a PNG with `side` pixels: a porthole in the hull.
pub fn icon(side: usize) -> Result<Vec<u8>> {
    let pixels = isize::try_from(side)?;
    // SAFETY: without planes AppKit allocates them itself, and the numbers fit together.
    let bitmap = unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(), null_mut(), pixels, pixels, 8, 4, true, false, NSDeviceRGBColorSpace, 0, 0,
        )
    }
    .context("no memory for the icon")?;
    let context =
        NSGraphicsContext::graphicsContextWithBitmapImageRep(&bitmap).context("no context")?;
    NSGraphicsContext::saveGraphicsState_class();
    NSGraphicsContext::setCurrentContext(Some(&context));
    // Apple's grid: the shape covers 824 of 1024.
    let unit = side as f64 / 1024.0;
    let corner = CGPoint::new(100.0 * unit, 100.0 * unit);
    let hull = CGRect::new(corner, CGSize::new(824.0 * unit, 824.0 * unit));
    let radius = 185.0 * unit;
    let shape = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(hull, radius, radius);
    fill(HULL, &shape);
    let transform = objc2_foundation::NSAffineTransform::transform();
    let width = 640.0 * unit;
    // Bitmaps have y going up.
    let edge = (side as f64 - width) / 2.0;
    transform.translateXBy_yBy(edge, side as f64 - edge);
    transform.scaleXBy_yBy(width / SIDE, -width / SIDE);
    objc2_app_kit::NSAffineTransformNSAppKitAdditions::concat(&*transform);
    draw(true, false, 0.1);
    NSGraphicsContext::restoreGraphicsState_class();
    png(&bitmap)
}

pub(crate) fn png(bitmap: &NSBitmapImageRep) -> Result<Vec<u8>> {
    // SAFETY: no properties, so none has a wrong type.
    let data = unsafe {
        bitmap.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new())
    };
    Ok(data.context("no PNG")?.to_vec())
}
