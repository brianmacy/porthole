//! Draws source code the way an editor shows it, with Apple's own text drawing.

use std::{error::Error, ffi::c_void, ptr};

use objc2_core_foundation::{CFAttributedString, CFDictionary, CFString, CFType};
use objc2_core_graphics as cg;
use objc2_core_text::{CTFont, CTLine, kCTFontAttributeName, kCTForegroundColorAttributeName};

use crate::image::Image;

/// All sizes are for a HiDPI display, where everything is drawn at twice the size.
const FONT: &str = "Menlo";
const FONT_SIZE: f64 = 24.0;
pub const CELL: usize = 15;
pub const LINE: usize = 34;

pub struct Theme {
    /// BGRA.
    pub background: [u8; 4],
    /// RGB. Words get one of these by length, like syntax colors.
    words: [[u8; 3]; 5],
}

pub const DARK: Theme = Theme {
    background: [0x1e, 0x1e, 0x1e, 0xff],
    words: [
        [0xd4, 0xd4, 0xd4],
        [0x56, 0x9c, 0xd6],
        [0xce, 0x91, 0x78],
        [0x4e, 0xc9, 0xb0],
        [0xdc, 0xdc, 0xaa],
    ],
};

pub const LIGHT: Theme = Theme {
    background: [0xff, 0xff, 0xff, 0xff],
    words: [
        [0x00, 0x00, 0x00],
        [0x00, 0x00, 0xff],
        [0xa3, 0x15, 0x15],
        [0x26, 0x7f, 0x99],
        [0x79, 0x5e, 0x26],
    ],
};

/// Draws `lines` from the top left, one cell per character, and cuts off what does not fit.
pub fn draw(
    (width, height): (usize, usize),
    lines: &[&str],
    theme: &Theme,
) -> Result<Image, Box<dyn Error>> {
    let mut image = Image::new(width, height);
    image.bgra.as_chunks_mut::<4>().0.fill(theme.background);
    let space = cg::CGColorSpace::new_device_rgb().ok_or("no color space")?;
    let layout =
        cg::CGImageAlphaInfo::PremultipliedFirst.0 | cg::CGImageByteOrderInfo::Order32Little.0;
    let data: *mut c_void = image.bgra.as_mut_ptr().cast();
    // SAFETY: `data` holds `height` rows of `width * 4` bytes. `image` is not touched or moved out
    // of until `context` is gone.
    let context = unsafe {
        cg::CGBitmapContextCreate(data, width, height, 8, width * 4, Some(&space), layout)
    }
    .ok_or("no drawing context")?;
    // SAFETY: a null matrix means no transformation.
    let font = unsafe { CTFont::with_name(&CFString::from_str(FONT), FONT_SIZE, ptr::null()) };
    let colors = theme.words.map(|color| {
        let [r, g, b] = color.map(|c| f64::from(c) / 255.0);
        cg::CGColor::new_generic_rgb(r, g, b, 1.0)
    });
    for (row, line) in lines.iter().take(height / LINE).enumerate() {
        // CoreGraphics counts from the bottom.
        let baseline = height as f64 - (row * LINE) as f64 - FONT_SIZE;
        let mut column = 0;
        for word in line.split_inclusive(|c: char| !c.is_alphanumeric()) {
            let color = &colors[word.len() % colors.len()];
            for letter in word.chars() {
                if !letter.is_whitespace() && (column + 1) * CELL <= width {
                    let at = (column * CELL) as f64;
                    draw_letter(&context, &font, color, letter, (at, baseline))?;
                }
                column += 1;
            }
        }
    }
    drop(context);
    Ok(image)
}

fn draw_letter(
    context: &cg::CGContext,
    font: &CTFont,
    color: &cg::CGColor,
    letter: char,
    (x, y): (f64, f64),
) -> Result<(), Box<dyn Error>> {
    let text = CFString::from_str(letter.encode_utf8(&mut [0; 4]));
    // SAFETY: immutable string constants exported by CoreText.
    let keys = unsafe { [kCTFontAttributeName, kCTForegroundColorAttributeName] };
    let attributes = CFDictionary::<CFString, CFType>::from_slices(&keys, &[font, color]);
    // SAFETY: the keys are CoreText's own, with the types it documents for them.
    let text = unsafe { CFAttributedString::new(None, Some(&text), Some(attributes.as_opaque())) }
        .ok_or("no attributed string")?;
    // SAFETY: both objects are valid for the whole call.
    unsafe {
        let line = CTLine::with_attributed_string(&text);
        cg::CGContext::set_text_position(Some(context), x, y);
        line.draw(context);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::Rect;

    #[test]
    fn each_character_stays_near_its_own_cell() {
        let draw = |text| draw((CELL * 8, LINE * 2), &["", text], &DARK).unwrap();
        let changed = draw("a b").changed_tiles(&draw("a"));
        assert!(!changed.is_empty());
        let empty = draw("");
        let picture = draw("  b");
        let first_line = Rect {
            x: 0,
            y: 0,
            width: CELL * 8,
            height: LINE,
        };
        assert_eq!(picture.pack(&[first_line]), empty.pack(&[first_line]));
        let before_b = Rect {
            y: LINE,
            width: CELL * 2 - 1,
            ..first_line
        };
        assert_eq!(picture.pack(&[before_b]), empty.pack(&[before_b]));
    }
}
