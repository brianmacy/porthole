//! What the mouse pointer looks like.

use std::{
    ffi::{CStr, c_char, c_void},
    ptr::null_mut,
    slice,
};

use anyhow::{Context, Result, ensure};
use objc2::{
    AnyThread,
    rc::{Retained, autoreleasepool},
};
use objc2_app_kit::{
    NSBitmapImageRep, NSCursor, NSDeviceRGBColorSpace, NSGraphicsContext, NSImage,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};

/// Every point is drawn with 2x2 pixels, as on a Retina display.
const SCALE: f64 = 2.0;
const PIXEL: usize = 4;

/// The shape of a pointer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    /// In pixels.
    pub width: u16,
    /// In pixels.
    pub height: u16,
    /// The pixel that points at something, from the left.
    pub x: u16,
    /// The same, from the top.
    pub y: u16,
    /// Red, green, blue and alpha, row by row. The colors are already multiplied by alpha.
    pub pixels: Vec<u8>,
}

/// A number that changes whenever the pointer on the screen does. Asking for it costs almost nothing. `None` if this macOS
/// does not have it.
pub fn seed() -> Option<i32> {
    const NAME: &CStr = c"CGSCurrentCursorSeed";
    // <dlfcn.h>: look in everything that is loaded.
    const RTLD_DEFAULT: *mut c_void = -2_isize as *mut c_void;
    unsafe extern "C" {
        fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
    }
    // Apple does not document this function. Looking for it at run time keeps us running if a new macOS removes it.
    // SAFETY: the name ends with a zero, and the handle is one of those that dlsym knows.
    let found = unsafe { dlsym(RTLD_DEFAULT, NAME.as_ptr()) };
    // SAFETY: a null pointer is `None`, and otherwise the function takes nothing and returns an int.
    let seed = unsafe { std::mem::transmute::<*mut c_void, Option<extern "C" fn() -> i32>>(found) };
    seed.map(|seed| seed())
}

/// The pointer on the screen, whichever app it belongs to. Neither side is longer than `max` pixels. `None` if macOS does not
/// tell.
pub fn current(max: u16) -> Result<Option<Image>> {
    autoreleasepool(|_| {
        // Apple recommends capturing the pointer with the screen instead, but then it would lag behind the hand.
        #[expect(deprecated)]
        let cursor = NSCursor::currentSystemCursor();
        cursor.map(|cursor| read(&cursor, max)).transpose()
    })
}

fn read(cursor: &NSCursor, max: u16) -> Result<Image> {
    let (image, hot) = (cursor.image(), cursor.hotSpot());
    let size = image.size();
    let longest = size.width.max(size.height);
    ensure!(longest > 0.0, "the pointer is empty");
    let scale = SCALE.min(f64::from(max) / longest);
    // Casting cuts off what does not fit.
    let pixels = |points: f64| ((points * scale).ceil() as u16).clamp(1, max);
    let (width, height) = (pixels(size.width), pixels(size.height));
    let mut bitmap = bitmap(width, height)?;
    let context =
        NSGraphicsContext::graphicsContextWithBitmapImageRep(&bitmap).context("no context")?;
    NSGraphicsContext::saveGraphicsState_class();
    NSGraphicsContext::setCurrentContext(Some(&context));
    image.drawInRect(CGRect::new(
        CGPoint::ZERO,
        CGSize::new(width.into(), height.into()),
    ));
    NSGraphicsContext::restoreGraphicsState_class();
    let spot = |points: f64, side: u16| ((points * scale).round() as u16).min(side - 1);
    Ok(Image {
        width,
        height,
        x: spot(hot.x, width),
        y: spot(hot.y, height),
        pixels: contents(&mut bitmap, width, height)?.to_vec(),
    })
}

impl Image {
    /// For this Mac's own pointer.
    pub(crate) fn cursor(&self) -> Result<Retained<NSCursor>> {
        let mut bitmap = bitmap(self.width, self.height)?;
        let contents = contents(&mut bitmap, self.width, self.height)?;
        ensure!(contents.len() == self.pixels.len(), "a damaged pointer");
        contents.copy_from_slice(&self.pixels);
        let points = |pixels: u16| f64::from(pixels) / SCALE;
        let size = CGSize::new(points(self.width), points(self.height));
        bitmap.setSize(size);
        let image = NSImage::initWithSize(NSImage::alloc(), size);
        image.addRepresentation(&bitmap);
        let spot = CGPoint::new(points(self.x), points(self.y));
        Ok(NSCursor::initWithImage_hotSpot(
            NSCursor::alloc(),
            &image,
            spot,
        ))
    }
}

fn bitmap(width: u16, height: u16) -> Result<Retained<NSBitmapImageRep>> {
    let row = usize::from(width) * PIXEL;
    // SAFETY: without planes AppKit allocates them itself, and the numbers fit together.
    unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(), null_mut(), width as isize, height as isize, 8, 4, true, false, NSDeviceRGBColorSpace, row as isize, 32,
        )
    }
    .context("no memory for the pointer")
}

/// The pixels of a new [`bitmap`] with this size.
fn contents(bitmap: &mut Retained<NSBitmapImageRep>, width: u16, height: u16) -> Result<&mut [u8]> {
    let data = bitmap.bitmapData();
    ensure!(!data.is_null(), "the pointer has no pixels");
    let length = usize::from(width) * usize::from(height) * PIXEL;
    // SAFETY: AppKit has allocated this many bytes, because we chose the length of a row. They live as long as the bitmap, which
    // nobody else uses meanwhile.
    Ok(unsafe { slice::from_raw_parts_mut(data, length) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pointer_looks_the_same_on_the_other_mac() {
        let (width, height) = (36, 56);
        let pixels = (0..width * height).flat_map(|i| [(i % 251) as u8, 7, 0, 255]);
        let image = Image {
            width,
            height,
            x: 18,
            y: 28,
            pixels: pixels.collect(),
        };
        let cursor = image.cursor().unwrap();
        assert_eq!(cursor.hotSpot(), CGPoint::new(9.0, 14.0));
        assert_eq!(cursor.image().size(), CGSize::new(18.0, 28.0));
        assert!(read(&cursor, 512).unwrap() == image);
        let small = read(&cursor, 28).unwrap();
        assert_eq!((small.width, small.height), (18, 28));
        assert_eq!((small.x, small.y), (9, 14));
    }

    #[test]
    fn macos_tells_when_the_pointer_changes() {
        assert!(seed().is_some());
    }
}
