//! Pure pixel helpers: is the picture real, and did it change?

use std::{fs::File, io::BufWriter, path::Path};

/// A tightly packed BGRA image.
#[derive(Clone)]
pub struct Frame {
    pub width: usize,
    pub height: usize,
    pub bgra: Vec<u8>,
}

/// Per-channel difference below this is treated as noise.
const CHANNEL_TOLERANCE: u8 = 8;

impl Frame {
    /// Share of pixels that differ from the first pixel. An all-black or single-colour frame is 0.
    pub fn content_ratio(&self) -> f64 {
        let Some(first) = self.bgra.first_chunk::<4>() else {
            return 0.0;
        };
        ratio(self.pixels().map(|p| differs(p, first)))
    }

    /// Share of pixels that changed since `before`. `None` if the sizes differ.
    pub fn diff_ratio(&self, before: &Frame) -> Option<f64> {
        (self.width == before.width && self.height == before.height).then(|| {
            ratio(
                self.pixels()
                    .zip(before.pixels())
                    .map(|(a, b)| differs(a, b)),
            )
        })
    }

    /// Share of pixels that are clearly magenta, the lock test's marker colour.
    pub fn magenta_ratio(&self) -> f64 {
        ratio(self.pixels().map(|&[b, g, r, _]| {
            let low = b.min(r);
            low > 60 && u16::from(g) * 2 < u16::from(low)
        }))
    }

    pub fn write_png(&self, path: &Path) -> Result<(), Box<dyn std::error::Error>> {
        let mut encoder = png::Encoder::new(
            BufWriter::new(File::create(path)?),
            u32::try_from(self.width)?,
            u32::try_from(self.height)?,
        );
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let rgb: Vec<u8> = self.pixels().flat_map(|p| [p[2], p[1], p[0]]).collect();
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&rgb)?;
        writer.finish()?;
        Ok(())
    }

    fn pixels(&self) -> impl Iterator<Item = &[u8; 4]> {
        self.bgra.as_chunks::<4>().0.iter()
    }
}

fn differs(a: &[u8; 4], b: &[u8; 4]) -> bool {
    (0..3).any(|i| a[i].abs_diff(b[i]) > CHANNEL_TOLERANCE)
}

fn ratio(flags: impl Iterator<Item = bool>) -> f64 {
    let (hits, total) = flags.fold((0u32, 0u32), |(h, t), f| (h + u32::from(f), t + 1));
    if total == 0 {
        0.0
    } else {
        f64::from(hits) / f64::from(total)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(pixel: [u8; 4]) -> Frame {
        Frame {
            width: 4,
            height: 2,
            bgra: pixel.repeat(8),
        }
    }

    #[test]
    fn single_colour_frames_have_no_content() {
        assert_eq!(solid([0, 0, 0, 255]).content_ratio(), 0.0);
        assert_eq!(solid([200, 10, 10, 255]).content_ratio(), 0.0);
    }

    #[test]
    fn one_changed_pixel_is_counted_once() {
        let before = solid([0, 0, 0, 255]);
        let mut after = before.clone();
        after.bgra[4..7].copy_from_slice(&[255, 255, 255]);
        assert_eq!(after.diff_ratio(&before), Some(1.0 / 8.0));
        assert_eq!(after.content_ratio(), 1.0 / 8.0);
    }

    #[test]
    fn noise_is_ignored_and_size_changes_are_reported() {
        let before = solid([100, 100, 100, 255]);
        assert_eq!(solid([104, 100, 97, 255]).diff_ratio(&before), Some(0.0));
        let empty = Frame {
            width: 0,
            height: 0,
            bgra: vec![],
        };
        assert_eq!(empty.diff_ratio(&before), None);
        assert_eq!(empty.content_ratio(), 0.0);
    }
}
