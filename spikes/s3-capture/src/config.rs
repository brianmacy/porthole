use std::path::PathBuf;

use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub user: String,
    pub output_dir: PathBuf,
    /// Each is tested in turn. 0 is the display's own rate.
    pub fps: Vec<i32>,
    pub static_seconds: f64,
    pub motion_seconds: f64,
    pub delay_samples: usize,
    pub physical: bool,
    pub virtual_displays: Vec<VirtualDisplay>,
}

/// Sizes are in pixels. With `hidpi`, everything is drawn at twice the size.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VirtualDisplay {
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub hidpi: bool,
    pub hertz: f64,
    /// The attached displays show a copy of this one.
    #[serde(default)]
    pub mirrored: bool,
}

impl VirtualDisplay {
    pub fn scale(&self) -> u32 {
        if self.hidpi { 2 } else { 1 }
    }

    /// The size that apps see.
    pub fn points(&self) -> (u32, u32) {
        (self.width / self.scale(), self.height / self.scale())
    }
}
