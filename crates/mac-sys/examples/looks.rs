//! Writes what the device window, the icon and the menu bar icon look like into a folder, for reviewing the design:
//! `cargo run -p mac-sys --example looks -- FOLDER`. Add `--icons` for the icons only, without
//! opening any window, and `-NSRequiresAquaSystemAppearance YES` for light mode.

use std::{
    env, fs,
    path::{Path, PathBuf},
    process, thread,
    time::Duration,
};

use anyhow::{Context, Result};
use mac_sys::{
    app,
    devices::{Contents, Devices, Item, Standing},
    porthole,
    settings::{Button, Control, Group, Mark, Page, Pane, Row, Settings},
    status_item::{self, Bar, Glyph, Look},
    window::{Answers, Message, Question, Window},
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

/// Every state of the windows, with the words of the app.
fn draw(folder: &Path) -> Result<()> {
    main_window(folder)?;
    settings(folder)?;
    session(folder)
}

/// For layout and animations.
fn settle() {
    thread::sleep(Duration::from_millis(500));
}

fn main_window(folder: &Path) -> Result<()> {
    let window = Devices::open("Porthole", (640.0, 420.0), |_| {})?;
    window.bring_back();
    let save = |name: &str| {
        settle();
        anyhow::Ok(fs::write(folder.join(name), window.picture()?)?)
    };
    let item = |name: &str, standing| Item {
        id: name.to_owned(),
        name: name.to_owned(),
        real_name: None,
        standing,
        known: matches!(standing, Standing::Open | Standing::Ready),
    };
    let basement = |standing| Item {
        real_name: Some("basement-mini".to_owned()),
        ..item("Basement mini", standing)
    };
    for (name, only) in [
        ("one.png", basement(Standing::Ready)),
        ("one-open.png", basement(Standing::Open)),
        ("one-connecting.png", basement(Standing::Connecting)),
        ("one-new.png", item("office-studio", Standing::New)),
        ("one-offline.png", item("garage-mini", Standing::Offline)),
    ] {
        window.show(Contents::Items(vec![only]));
        save(name)?;
    }
    // For the README.
    window.show(Contents::Items(vec![
        basement(Standing::Ready),
        item("office-studio", Standing::New),
        item("garage-mini", Standing::Offline),
    ]));
    save("readme.png")?;
    window.show(Contents::Items(vec![
        basement(Standing::Open),
        item("kitchen-mini", Standing::Connecting),
        item("office-mac-studio-wing-2", Standing::Ready),
        item("office-mac-studio-wing-3", Standing::New),
        item("garage-mini", Standing::Offline),
    ]));
    save("several.png")?;
    let set_up = || (2, "Let Others Connect to This Mac…".to_owned());
    let message =
        |porthole, title: &str, text: &str, details: &str, buttons, usual| Contents::Message {
            porthole,
            title: title.to_owned(),
            text: text.to_owned(),
            details: details.to_owned(),
            buttons,
            usual,
        };
    for (name, contents) in [
        (
            "looking.png",
            message(None, "Looking for your Macs…", "", "", vec![], false),
        ),
        (
            "none.png",
            message(
                Some(true),
                "Set up your first Mac",
                "On the Mac you want to reach, open Porthole, choose Settings → This Mac, and allow connections. It then \
                 appears here by itself.",
                "",
                vec![set_up()],
                false,
            ),
        ),
        (
            "tailscale.png",
            message(
                Some(false),
                "Tailscale isn’t connected",
                "Porthole finds your other Macs through it. Connect it, and they appear here by themselves.",
                "",
                vec![(1, "Open Tailscale".to_owned()), set_up()],
                true,
            ),
        ),
        (
            "tailscale-problem.png",
            message(
                Some(false),
                "Porthole can’t find your Macs",
                "The Tailscale app or Taillight does not answer. Check that it is running. Porthole keeps looking.",
                "Tailscale: No such file or directory",
                vec![set_up()],
                false,
            ),
        ),
    ] {
        window.show(contents);
        save(name)?;
    }
    let compare = "On Basement mini, open Porthole → Settings → This Mac. Its code must be the same as this one:";
    for (name, question) in [
        (
            "ask-new.png",
            Question {
                code: Some((
                    "K7QM 4XRB 9TGD H2WN",
                    "Then log in with your macOS password for Basement mini.",
                )),
                ..Question::new(
                    "Is this Basement mini?",
                    compare,
                    Answers::Careful("Codes Match", "Cancel"),
                )
            },
        ),
        (
            "ask-changed.png",
            Question {
                wrong: true,
                ..Question::new(
                    "This may not be Basement mini",
                    "Its code is not the one from last time, so Porthole did not connect.\n\nIf you have set it up again, \
                     choose Forget Its Code… in its ⋯ menu and compare the new one. If not, do not connect.",
                    Answers::Ok,
                )
            },
        ),
        (
            "ask-forget.png",
            Question::new(
                "Forget the code of Basement mini?",
                "The next time you connect, Porthole shows you its code again to compare.",
                Answers::Delete("Forget Its Code", "Cancel"),
            ),
        ),
        (
            "ask-problem.png",
            Question::problem(
                "The window of Basement mini closed",
                "Something on this Mac went wrong. Connect again.",
                "no memory for the picture",
            ),
        ),
    ] {
        window.ask(question, |_| {});
        save(name)?;
        window.dismiss();
        settle();
    }
    window.ask_text(
        Question::new(
            "Restart Basement mini?",
            "Programs there end at once, and what is not saved is lost.\n\nTerminal opens and asks for your password there. \
             This needs Allow Tailscale SSH on that Mac, and a user who is an administrator.\n\nYour user name on that Mac:",
            Answers::Careful("Restart…", "Cancel"),
        ),
        "alice",
        |_| {},
    );
    save("ask-restart.png")?;
    window.dismiss();
    Ok(())
}

fn settings(folder: &Path) -> Result<()> {
    let settings = Settings::new("Porthole Settings", |_| {});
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
    let pane = |id, title: &str, symbol: &str| Pane {
        id,
        title: title.to_owned(),
        symbol: symbol.to_owned(),
    };
    let page = |pane_, groups| Page {
        panes: vec![
            pane(1, "General", "gearshape"),
            pane(2, "This Mac", "desktopcomputer"),
            pane(3, "Updates", "arrow.down.circle"),
        ],
        pane: pane_,
        groups,
        ..Page::default()
    };
    let shortcuts =
        "Command-Space, Command-Tab and others go to the other Mac while its window is active.";
    let general = page(
        1,
        vec![
            group(
                "",
                vec![row(
                    "Open at Login",
                    "Porthole waits in the menu bar, ready to connect.",
                    switch(true),
                )],
            ),
            group(
                "In Windows of Other Macs",
                vec![
                    row("Send macOS Shortcuts", shortcuts, switch(true)),
                    Row {
                        mark: Some(Mark::Waiting),
                        ..row(
                            "macOS does not allow this yet",
                            "Turn on Porthole under Privacy & Security → Accessibility.",
                            Control::Button(button("Open System Settings…", true)),
                        )
                    },
                    row(
                        "Share the Clipboard",
                        "Copy on one Mac and paste on the other: text, pictures and files.",
                        switch(true),
                    ),
                ],
            ),
        ],
    );
    let this_mac = |users: &str, problem: Option<&str>, note: &str, can_apply| {
        Page {
        note: note.to_owned(),
        buttons: vec![
            button("Revert", can_apply || problem.is_some()),
            button("Apply Settings…", can_apply),
        ],
        ..page(
            2,
            vec![
                group(
                    "",
                    vec![
                        row(
                            "Allow Connections to This Mac",
                            "The people below can see and control it from their own Macs.",
                            switch(true),
                        ),
                        Row {
                            mark: Some(Mark::Good),
                            ..row(
                                "Ready",
                                "Your other Macs show it as basement-mini-porthole.",
                                Control::None,
                            )
                        },
                        row(
                            "Code of This Mac",
                            "A Mac that connects for the first time shows a code. It must be this one.",
                            Control::Value {
                                name: "Code of This Mac".to_owned(),
                                text: "K7QM 4XRB 9TGD H2WN".to_owned(),
                            },
                        ),
                        row(
                            "New Devices",
                            "After the first device, each new one shows a code of its own when it connects. Enter it here \
                             to let that device in.",
                            Control::Button(button("Enter Code…", true)),
                        ),
                    ],
                ),
                group(
                    "",
                    vec![
                        Row {
                            mark: problem.map(|_| Mark::Wrong),
                            ..row(
                                "People Who Can Connect",
                                problem.unwrap_or(
                                    "Their Tailscale login names, separated by commas. They also need the password of a \
                                     user of this Mac.",
                                ),
                                Control::Field {
                                    id: 0,
                                    value: users.to_owned(),
                                    example: "alice@example.com, bob@example.com".to_owned(),
                                    enabled: true,
                                },
                            )
                        },
                        row(
                            "Allow Tailscale SSH",
                            "For the same people. macOS still asks for a key or a password.",
                            switch(!can_apply),
                        ),
                        row(
                            "Ask the Router for a Direct Connection",
                            "Faster from some networks. Opens a port on your router for Porthole’s encrypted connection. If \
                             this is off, the connection may go through Tailscale’s relay.",
                            switch(true),
                        ),
                    ],
                ),
            ],
        )
    }
    };
    let updates = |mark, title: &str, note: &str, action: &str| {
        page(
            3,
            vec![
                group(
                    "",
                    vec![Row {
                        mark,
                        ..row(title, note, Control::Button(button(action, true)))
                    }],
                ),
                group(
                    "",
                    vec![
                        row(
                            "Check for Updates Automatically",
                            "Porthole asks GitHub once a day. GitHub sees this Mac’s address.",
                            switch(true),
                        ),
                        row(
                            "Install Updates Automatically",
                            "Porthole closes and opens again. Only while no window to another Mac is open, and if no \
                             password is needed.",
                            switch(false),
                        ),
                    ],
                ),
            ],
        )
    };
    let people = "alice@example.com, bob@example.com";
    for (name, page) in [
        ("settings-general.png", general),
        (
            "settings-this-mac.png",
            this_mac(
                people,
                None,
                "Changes here need an administrator’s password.",
                false,
            ),
        ),
        (
            "settings-changed.png",
            this_mac(
                people,
                None,
                "Not applied yet. Applying cuts off whoever is connected for a few seconds.",
                true,
            ),
        ),
        (
            "settings-wrong.png",
            this_mac(
                "alice@example.com, bob",
                Some("“bob” is not a Tailscale login name, such as alice@example.com."),
                "Correct who can connect before you apply.",
                false,
            ),
        ),
        (
            "settings-updates.png",
            updates(
                None,
                "Porthole 1.2.0 is ready",
                "You have Porthole 1.1.0. Updating closes your windows to other Macs, and Porthole opens again.",
                "Update and Relaunch",
            ),
        ),
        (
            "settings-update-failed.png",
            updates(
                Some(Mark::Wrong),
                "Porthole could not check for updates",
                "Check that this Mac is online, then choose Check Now.",
                "Check Now",
            ),
        ),
    ] {
        settings.show(page)?;
        settle();
        fs::write(folder.join(name), settings.picture()?)?;
    }
    Ok(())
}

fn session(folder: &Path) -> Result<()> {
    let (screen, _painter) = Window::open("Basement mini", (640.0, 400.0), |_| {})?;
    for (name, message) in [
        (
            "connecting.png",
            Message {
                is_cut_off: false,
                title: "Connecting to Basement mini…",
                text: "",
                button: None,
            },
        ),
        (
            "not-connected.png",
            Message {
                is_cut_off: true,
                title: "Basement mini isn’t connected",
                text: "The connection was lost. Porthole keeps trying.",
                button: None,
            },
        ),
        (
            "in-use.png",
            Message {
                is_cut_off: true,
                title: "Basement mini is in use in another window",
                text: "Another Porthole has connected, maybe on another Mac.",
                button: Some("Use It Here"),
            },
        ),
    ] {
        screen.set_message(Some(message));
        settle();
        fs::write(folder.join(name), screen.picture()?)?;
    }
    Ok(())
}
