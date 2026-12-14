//! Writes what the device window and the icon look like into a folder, for reviewing the design:
//! `cargo run -p mac-sys --example looks -- FOLDER`. Add `-NSRequiresAquaSystemAppearance YES` for light mode.

use std::{env, fs, path::PathBuf, process, thread, time::Duration};

use anyhow::{Context, Result};
use mac_sys::{
    app,
    devices::{Contents, Devices, Item},
    porthole,
    settings::{Setting, Settings},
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
        real_name: None,
        detail: detail.to_owned(),
        online,
        known: online,
    };
    let one = Item {
        real_name: Some("remote-desktop-s1".to_owned()),
        ..item("Basement mini", "Ready", true)
    };
    window.show(Contents::Items(vec![one.clone()]));
    save("one.png")?;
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
    save("tailscale.png")?;

    let settings = Settings::new(
        "Send Command-Space and Command-Tab to the remote Mac",
        "Open System Settings",
        |_| {},
    )?;
    settings.bring_forward();
    for (name, on, note, can_act) in [
        (
            "settings-off.png",
            false,
            "They and other shortcuts of macOS stay on this Mac.",
            false,
        ),
        (
            "settings-on.png",
            true,
            "They and other shortcuts of macOS work on the remote Mac while you use its window.",
            false,
        ),
        (
            "settings-asking.png",
            true,
            "macOS does not allow this yet, so they stay on this Mac. Turn on Porthole in System Settings, under Privacy & Security → Accessibility.",
            true,
        ),
    ] {
        settings.show(Setting { on, note, can_act });
        thread::sleep(Duration::from_millis(500));
        fs::write(folder.join(name), settings.picture()?)?;
    }
    Ok(())
}
