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
    let (glyph, status) = match presence {
        Presence::Away => return None,
        _ if app_shows_it => return None,
        Presence::NoService => (Glyph::Closed, "Not running"),
        Presence::Ready => (Glyph::Ring, "Ready"),
        Presence::Visited(_) => (Glyph::Connected, "Ready"),
    };
    let item = |title: String, enabled| Line::Item {
        key: String::new(),
        title,
        detail: None,
        enabled,
    };
    let mut lines = vec![
        Line::Heading("Porthole".to_owned()),
        item(status.to_owned(), false),
    ];
    if let Presence::Visited(visitor) = presence {
        lines.push(item(format!("Connected: {visitor}"), false));
    }
    lines.push(Line::Separator);
    lines.push(item("Porthole Settings…".to_owned(), true));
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

    fn titles(lines: &[Line]) -> Vec<String> {
        lines
            .iter()
            .map(|line| match line {
                Line::Item { title, .. } => title.clone(),
                Line::Heading(title) => format!("# {title}"),
                Line::Separator => "—".to_owned(),
            })
            .collect()
    }

    #[test]
    fn ready_shows_the_ring() {
        let (look, lines) = build(&Presence::Ready, false).unwrap();
        assert_eq!(look.glyph, Glyph::Ring);
        assert_eq!(
            titles(&lines),
            ["# Porthole", "Ready", "—", "Porthole Settings…"]
        );
        let last = lines.last().unwrap();
        assert!(matches!(last, Line::Item { enabled: true, .. }));
    }

    #[test]
    fn a_visit_fills_it_and_names_them() {
        let visitor = "alice@example.com on alices-macbook";
        let (look, lines) = build(&Presence::Visited(visitor.into()), false).unwrap();
        assert_eq!(look.glyph, Glyph::Connected);
        assert_eq!(titles(&lines)[2], format!("Connected: {visitor}"));
    }

    #[test]
    fn no_service_closes_it() {
        let (look, lines) = build(&Presence::NoService, false).unwrap();
        assert_eq!(look.glyph, Glyph::Closed);
        assert_eq!(titles(&lines)[1], "Not running");
    }

    #[test]
    fn hidden_while_the_app_runs_or_somebody_else_is_on_the_screen() {
        assert_eq!(build(&Presence::Ready, true), None);
        assert_eq!(build(&Presence::Away, false), None);
    }
}
