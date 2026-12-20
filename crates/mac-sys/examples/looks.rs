//! Writes what the device window, the icon and the menu bar icon look like into a folder, for reviewing the design:
//! `cargo run -p mac-sys --example looks -- FOLDER`. Add `--icons` for the icons only, without
//! opening any window, and `-NSRequiresAquaSystemAppearance YES` for light mode.

use std::{env, fs, path::PathBuf, process, thread, time::Duration};

use anyhow::{Context, Result};
use mac_sys::{
    app,
    devices::{Contents, Devices, Item},
    porthole,
    settings::{Button, Control, Group, Mark, Page, Pane, Row, Settings},
    status_item::{self, Bar, Glyph, Look},
    window::Window,
};

fn main() -> Result<()> {
    let folder = PathBuf::from(env::args().nth(1).context("which folder?")?);
    fs::write(folder.join("icon.png"), porthole::icon(1024)?)?;
    for (name, glyph) in [
        ("ring", Glyph::Ring),
        ("connected", Glyph::Connected),
        ("closed", Glyph::Closed),
    ] {
        for badge in [false, true] {
            for (bar, on) in [
                (Bar::Light, "light"),
                (Bar::Dark, "dark"),
                (Bar::Plain, "plain"),
            ] {
                let update = if badge { "-update" } else { "" };
                fs::write(
                    folder.join(format!("menu-bar-{name}{update}-{on}.png")),
                    status_item::glyph_png(Look { glyph, badge }, bar, 72)?,
                )?;
            }
        }
    }
    if env::args().any(|arg| arg == "--icons") {
        return Ok(());
    }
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
        ready: detail == "Ready",
        known: online,
    };
    let one = Item {
        real_name: Some("basement-mini".to_owned()),
        ..item("Basement mini", "Ready", true)
    };
    window.show(Contents::Items(vec![one.clone()]));
    save("one.png")?;
    // For the README.
    window.show(Contents::Items(vec![
        one.clone(),
        item("office-studio", "New", true),
        item("garage-mini", "Offline", false),
    ]));
    save("readme.png")?;
    window.show(Contents::Items(vec![
        one,
        item("office-mac-studio-with-a-long-name", "New", true),
        item("render-node", "Connecting…", true),
        item("garage-mini", "Offline", false),
    ]));
    save("several.png")?;
    window.show(Contents::Message {
        porthole: Some(true),
        title: "Set up your first Mac".to_owned(),
        text: "On the Mac you want to reach, open Porthole, choose Settings → This Mac, and allow connections. It then appears here by itself.".to_owned(),
        details: String::new(),
        buttons: vec![(1, "Let Others Connect to This Mac…".to_owned())],
        usual: false,
    });
    save("none.png")?;
    window.show(Contents::Message {
        porthole: Some(false),
        title: "Tailscale isn’t connected".to_owned(),
        text: "Porthole finds your other Macs through Tailscale. Open Tailscale and connect it, or install it from \
               tailscale.com."
            .to_owned(),
        details: String::new(),
        buttons: vec![
            (1, "Open Tailscale".to_owned()),
            (2, "Let Others Connect to This Mac…".to_owned()),
        ],
        usual: true,
    });
    save("tailscale.png")?;
    window.show(Contents::Message {
        porthole: Some(false),
        title: "Porthole can’t find your Macs".to_owned(),
        text: "Porthole finds your other Macs through your Tailscale app, which has a problem. Check that the app \
               is running."
            .to_owned(),
        details: "Tailscale: /usr/local/bin/tailscale: line 2: /Applications/Tailscale.app/Contents/MacOS/tailscale: \
                  No such file or directory."
            .to_owned(),
        buttons: Vec::new(),
        usual: false,
    });
    save("tailscale-problem.png")?;

    let settings = Settings::new(|_| {});
    settings.bring_forward();
    let row = |title: &str, note: &str, control| Row {
        mark: None,
        title: title.to_owned(),
        note: note.to_owned(),
        is_wrong: false,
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
                "Send macOS shortcuts",
                "Command-Space, Command-Tab and others stay on this Mac.",
                switch(true),
            ),
            Row {
                mark: Some(Mark::Attention),
                ..row(
                    "macOS does not allow this yet",
                    "Turn on Porthole under Privacy & Security → Accessibility.",
                    Control::Button(button("Open System Settings…", true)),
                )
            },
        ],
    );
    let clipboard = group(
        "",
        vec![row(
            "Share the clipboard",
            "Copy on one Mac and paste on the other: text, pictures and files.",
            switch(true),
        )],
    );
    let connections = group(
        "Connections",
        vec![
            row(
                "Allow connections to this Mac",
                "The people below can see and control it from their own Macs.",
                switch(true),
            ),
            Row {
                mark: Some(Mark::Good),
                ..row(
                    "Ready",
                    "Your other Macs show it as basement-mini-porthole, with this code.",
                    Control::Value {
                        name: "Code of this Mac".to_owned(),
                        text: "K7QM 4XRB 9TGD H2WN".to_owned(),
                    },
                )
            },
        ],
    );
    let access = group(
        "Access",
        vec![
            row(
                "People who can connect",
                "Their Tailscale login names, separated by commas. They also need the password of a user of this Mac.",
                Control::Field {
                    id: 0,
                    value: "alice@example.com, bob@github".to_owned(),
                    example: "alice@example.com, bob@example.com".to_owned(),
                    enabled: true,
                },
            ),
            row(
                "Allow Tailscale SSH",
                "For the same people. macOS still asks for a key or a password.",
                switch(true),
            ),
            row(
                "Ask the router for a direct connection",
                "Faster from some networks, if your router allows it. Opens a port on the router for Porthole’s encrypted \
                 connection. Off: it may go through Tailscale’s relay instead.",
                switch(true),
            ),
        ],
    );
    let only_keyboard = Page {
        groups: vec![keyboard, clipboard],
        ..Page::default()
    };
    let pane = |id, title: &str, symbol: &str| Pane {
        id,
        title: title.to_owned(),
        symbol: symbol.to_owned(),
    };
    let all = Page {
        panes: vec![
            pane(1, "Keyboard & Clipboard", "keyboard"),
            pane(2, "This Mac", "desktopcomputer"),
        ],
        pane: 2,
        groups: vec![connections, access],
        note: "Nothing to apply.".to_owned(),
        buttons: vec![button("Revert", false), button("Apply Settings…", false)],
    };
    for (name, page) in [
        ("settings-keyboard.png", only_keyboard),
        ("settings-this-mac.png", all),
    ] {
        settings.show(page)?;
        thread::sleep(Duration::from_millis(500));
        fs::write(folder.join(name), settings.picture()?)?;
    }

    let (screen, _painter) = Window::open("mini", (640.0, 400.0), |_| {})?;
    for (name, title, text) in [
        ("connecting.png", "Connecting to mini…", ""),
        (
            "not-connected.png",
            "mini isn’t connected. Trying again…",
            "connection lost: timed out.",
        ),
    ] {
        screen.set_message(Some((title, text)));
        thread::sleep(Duration::from_millis(500));
        fs::write(folder.join(name), screen.picture()?)?;
    }
    Ok(())
}
