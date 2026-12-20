//! The host's icon in the menu bar: whether the service runs, and who is connected. See ADR 0015.

use std::{fs::File, path::PathBuf, time::Duration};

use mac_sys::status_item::{Choice, Glyph, Line, Look, StatusItem};
use tokio::{sync::watch, time::sleep};
use tracing::warn;

/// The app, which shows this Mac in its own menu while it runs.
const APP: &str = "io.github.brianmacy.porthole";
/// Opens the app's settings, page This Mac.
const SETTINGS: &str = "porthole://settings/this-mac";
/// How often to look whether the app runs.
const LOOK: Duration = Duration::from_secs(2);

/// What this agent knows about the service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Presence {
    /// Somebody else is on the screen, so this user sees nothing of us.
    Away,
    /// The service does not answer.
    NoService,
    /// The service runs, and nobody is connected.
    Ready,
    /// Somebody is connected, such as "alice@example.com on alices-macbook".
    Visited(String),
}

/// What the icon shows, or `None` if it is hidden. `app_shows_it` if the app runs and shows this Mac in its own menu.
pub fn build(presence: &Presence, app_shows_it: bool) -> Option<(Look, Vec<Line>)> {
    let (glyph, title, detail) = match presence {
        Presence::Away => return None,
        _ if app_shows_it => return None,
        Presence::NoService => (
            Glyph::Closed,
            "Not running",
            "Nobody can connect to this Mac. If this stays, restart it.",
        ),
        Presence::Ready => (Glyph::Ring, "Ready", "You can connect to this Mac"),
        Presence::Visited(visitor) => (Glyph::Connected, "Connected", visitor.as_str()),
    };
    let lines = vec![
        Line::Header {
            title: title.to_owned(),
            detail: Some(detail.to_owned()),
            wrong: *presence == Presence::NoService,
        },
        Line::Separator,
        Line::Item {
            key: String::new(),
            title: "Porthole Settings…".to_owned(),
            detail: None,
        },
    ];
    let look = Look {
        glyph,
        badge: false,
    };
    Some((look, lines))
}

/// Keeps the icon up to date until the program ends. Only who can read `status` sees this Mac in the app's menu.
pub async fn run(mut presence: watch::Receiver<Presence>, status: PathBuf) {
    let item = StatusItem::new(|choice| {
        // Only the last line can be chosen.
        if let Choice::Picked(_) = choice
            && let Err(e) = mac_sys::app::open(SETTINGS)
        {
            warn!("{e:#}");
        }
    });
    loop {
        let app_shows_it = mac_sys::app::is_running(APP) && File::open(&status).is_ok();
        match build(&presence.borrow_and_update(), app_shows_it) {
            Some((look, lines)) => item.show(look, lines),
            None => item.hide(),
        }
        tokio::select! {
            changed = presence.changed() => {
                if changed.is_err() {
                    return item.hide();
                }
            }
            () = sleep(LOOK) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The icon, and the header's title, detail and sign.
    fn shown(presence: &Presence) -> (Glyph, String, String, bool) {
        let (look, lines) = build(presence, false).unwrap();
        let [
            Line::Header {
                title,
                detail: Some(detail),
                wrong,
            },
            Line::Separator,
            Line::Item {
                title: settings, ..
            },
        ] = &lines[..]
        else {
            panic!("{lines:?}")
        };
        assert_eq!(settings, "Porthole Settings…");
        (look.glyph, title.clone(), detail.clone(), *wrong)
    }

    #[test]
    fn the_icon_and_the_words_say_the_same() {
        let visitor = "alice@example.com on alices-macbook";
        for (presence, glyph, title, detail, wrong) in [
            (
                Presence::Ready,
                Glyph::Ring,
                "Ready",
                "You can connect to this Mac",
                false,
            ),
            (
                Presence::Visited(visitor.into()),
                Glyph::Connected,
                "Connected",
                visitor,
                false,
            ),
            (
                Presence::NoService,
                Glyph::Closed,
                "Not running",
                "Nobody can connect to this Mac. If this stays, restart it.",
                true,
            ),
        ] {
            assert_eq!(
                shown(&presence),
                (glyph, title.into(), detail.into(), wrong)
            );
        }
    }

    #[test]
    fn hidden_while_the_app_runs_or_somebody_else_is_on_the_screen() {
        assert_eq!(build(&Presence::Ready, true), None);
        assert_eq!(build(&Presence::Away, false), None);
    }
}
