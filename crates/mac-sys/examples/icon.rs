//! Draws the app's icon in all sizes that `iconutil` wants: `cargo run -p mac-sys --example icon -- FOLDER.iconset`.

use std::{env, fs, path::PathBuf};

use anyhow::{Context, Result};
use mac_sys::porthole;

fn main() -> Result<()> {
    let folder = PathBuf::from(env::args().nth(1).context("which folder?")?);
    for points in [16, 32, 128, 256, 512] {
        for (pixels, name) in [
            (points, format!("icon_{points}x{points}.png")),
            (2 * points, format!("icon_{points}x{points}@2x.png")),
        ] {
            fs::write(folder.join(name), porthole::icon(pixels)?)?;
        }
    }
    Ok(())
}
