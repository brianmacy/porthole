//! Writes what the device window and the icon look like into a folder, for reviewing the design:
//! `cargo run -p mac-sys --example looks -- FOLDER`. Add `-NSRequiresAquaSystemAppearance YES` for light mode.

use std::{env, fs, path::PathBuf, process, thread, time::Duration};

use anyhow::{Context, Result};
use mac_sys::{
    app,
    devices::{Contents, Devices, Item},
    porthole,
};

fn main() -> Result<()> {
    let folder = PathBuf::from(env::args().nth(1).context("which folder?")?);
    fs::write(folder.join("icon.png"), porthole::icon(1024)?)?;
    app::run(
        |_| {},
        move || {
            thread::spawn(move || {
                let result = draw(&folder);
                if let Err(e) = &result {
                    eprintln!("{e:#}");
                }
                process::exit(result.is_err().into());
            });
        },
    )
}

fn draw(folder: &std::path::Path) -> Result<()> {
    let window = Devices::open("Porthole", (640.0, 420.0), |_| {})?;
    let save = |name: &str| {
        // For layout and animations.
        thread::sleep(Duration::from_millis(500));
        anyhow::Ok(fs::write(folder.join(name), window.picture()?)?)
    };
    let item = |name: &str, detail: &str, online| Item {
        id: name.to_owned(),
        name: name.to_owned(),
        detail: detail.to_owned(),
        online,
        known: online,
    };
    let one = item("mac-mini", "Ready", true);
    window.show(Contents::Items(vec![one.clone()]));
    window.set_hint(Some((
        "Command-Space and Command-Tab stay on this Mac until you allow Porthole to take them.",
        "Allow",
    )));
    save("one.png")?;
    window.set_hint(None);
    window.show(Contents::Items(vec![
        one,
        item("office-mac-studio-with-a-long-name", "New", true),
        item("render-node", "Connecting…", true),
        item("garage-mini", "Offline", false),
    ]));
    save("several.png")?;
    window.show(Contents::Message {
        title: "Set up your first Mac".to_owned(),
        text: "Install Porthole on a Mac that you want to reach. It appears here by itself once it has joined your tailnet.".to_owned(),
        button: None,
    });
    save("none.png")?;
    window.show(Contents::Message {
        title: "Tailscale isn’t connected".to_owned(),
        text: "Porthole reaches your Macs through the Tailscale app on this Mac.".to_owned(),
        button: Some("Open Tailscale".to_owned()),
    });
    save("tailscale.png")
}
