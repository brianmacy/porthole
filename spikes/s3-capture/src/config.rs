use std::path::PathBuf;

use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub user: String,
    pub output_dir: PathBuf,
    pub fps: i32,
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
}
