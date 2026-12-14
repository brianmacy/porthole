//! Writes what the device window and the icon look like into a folder, for reviewing the design:
//! `cargo run -p mac-sys --example looks -- FOLDER`. Add `-NSRequiresAquaSystemAppearance YES` for light mode.

use std::{env, fs, path::PathBuf, process, thread, time::Duration};

use anyhow::{Context, Result};
use mac_sys::{
    app,
    devices::{Contents, Devices, Item},
    porthole,
    settings::{Button, Control, Group, Mark, Page, Pane, Row, Settings},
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

    let settings = Settings::new(|_| {});
    settings.bring_forward();
    let row = |title: &str, note: &str, control| Row {
        mark: None,
        title: title.to_owned(),
        note: note.to_owned(),
        control,
    };
    let switch = |on| Control::Switch {
        id: 0,
        on,
        enabled: true,
    };
    let button = |title: &str, enabled| Button {
        id: 0,
        title: title.to_owned(),
        enabled,
    };
    let group = |title: &str, rows| Group {
        title: title.to_owned(),
        rows,
    };
    let keyboard = group(
        "Keyboard",
        vec![
            row(
                "Send Command-Space and Command-Tab to the remote Mac",
                "They stay on this Mac.",
                switch(true),
            ),
            Row {
                mark: Some(Mark::Attention),
                ..row(
                    "macOS does not allow this yet",
                    "Turn on Porthole under Accessibility.",
                    Control::Button(button("Open System Settings…", true)),
                )
            },
        ],
    );
    let host = group(
        "This Mac",
        vec![
            row("Allow connections to this Mac", "", switch(true)),
            Row {
                mark: Some(Mark::Good),
                ..row("Ready", "Your other Macs show it.", Control::None)
            },
            row("Code", "", Control::Value("ABCD 1234".to_owned())),
            row(
                "People who can connect",
                "A longer explanation that does not fit into a single line of this window, so it goes on in a second one.",
                Control::Field {
                    id: 0,
                    value: "alice@example.com, bob@github".to_owned(),
                    enabled: true,
                },
            ),
        ],
    );
    let only_keyboard = Page {
        groups: vec![keyboard.clone()],
        ..Page::default()
    };
    let pane = |id, title: &str, symbol: &str| Pane {
        id,
        title: title.to_owned(),
        symbol: symbol.to_owned(),
    };
    let all = Page {
        panes: vec![
            pane(1, "Keyboard", "keyboard"),
            pane(2, "This Mac", "desktopcomputer"),
        ],
        pane: 2,
        groups: vec![keyboard, host],
        note: "Your changes are not applied yet.".to_owned(),
        buttons: vec![button("Revert", true), button("Apply Settings…", true)],
    };
    for (name, page) in [
        ("settings-keyboard.png", only_keyboard),
        ("settings-all.png", all),
    ] {
        settings.show(page)?;
        thread::sleep(Duration::from_millis(500));
        fs::write(folder.join(name), settings.picture()?)?;
    }
    Ok(())
}
