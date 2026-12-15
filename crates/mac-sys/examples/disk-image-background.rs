//! Draws the picture behind the disk image's window, for one and two pixels to the point, from what dmgbuild reads:
//! `cargo run -p mac-sys --example disk-image-background -- package/disk-image.json FOLDER`. The second picture gets `@2x` in
//! its name, and dmgbuild puts the two together.

use std::{env, fs, path::PathBuf};

use anyhow::{Context, Result};
use mac_sys::porthole::{self, Window};
use serde_json::Value;

fn number(value: &Value) -> Result<f64> {
    value.as_f64().context("not a number")
}

fn main() -> Result<()> {
    let mut args = env::args().skip(1);
    let settings = PathBuf::from(args.next().context("which settings?")?);
    let folder = PathBuf::from(args.next().context("which folder?")?);
    let settings: Value = serde_json::from_slice(&fs::read(&settings)?)?;
    // The window's size has its title bar too.
    let size = &settings["background-size"];
    let place = |index: usize| -> Result<(f64, f64)> {
        let item = &settings["contents"][index];
        Ok((number(&item["x"])?, number(&item["y"])?))
    };
    let window = Window {
        width: number(&size["width"])?,
        height: number(&size["height"])?,
        app: place(0)?,
        folder: place(1)?,
        icon: number(&settings["icon-size"])?,
        heading: settings["heading"]
            .as_str()
            .context("no heading")?
            .to_owned(),
    };
    let name = settings["background"].as_str().context("no background")?;
    let (stem, kind) = name
        .rsplit_once('.')
        .context("background has no extension")?;
    for (scale, name) in [(1, name.to_owned()), (2, format!("{stem}@2x.{kind}"))] {
        fs::write(
            folder.join(name),
            porthole::window_background(&window, scale)?,
        )?;
    }
    Ok(())
}
