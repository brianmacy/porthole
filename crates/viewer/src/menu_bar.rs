//! What the icon in the menu bar shows. See ADR 0015.

use host::Phase;
use mac_sys::status_item::{Glyph, Line, Look};

/// What a line of the menu does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pick {
    /// Install the update.
    Update,
    /// Connect to the Mac with this id.
    Host(String),
    /// Settings, page This Mac.
    ThisMac,
    Open,
    Settings,
    Quit,
}

/// One of the user's Macs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mac {
    pub id: String,
    pub name: String,
    /// Such as Ready or Offline.
    pub detail: String,
}

/// What the menu is made of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    /// The version of an update that is ready. Filled by whatever checks for updates, which is not built yet.
    pub update: Option<String>,
    /// The user's Macs, or why there are none.
    pub macs: Result<Vec<Mac>, String>,
    /// What the service on this Mac says, if it runs and this user may read it.
    pub this_mac: Option<(Phase, Option<String>)>,
}

/// The icon, the lines of the menu, and what each of them does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Menu {
    pub look: Look,
    pub lines: Vec<Line>,
    pub picks: Vec<Option<Pick>>,
}

/// The host's menu bar icon opens it. Any program or web page can open a link, so only exactly this one does anything.
const THIS_MAC_LINK: &str = "porthole://settings/this-mac";

/// Whether `link` asks for the settings page This Mac. Nothing else of it is used.
pub fn opens_this_mac(link: &str) -> bool {
    link == THIS_MAC_LINK
}

/// Such as "Ready".
pub fn phase(phase: &Phase) -> &'static str {
    match phase {
        Phase::Joining => "Starting",
        Phase::SignIn(_) => "Waiting for you to sign in",
        Phase::Ready(_) => "Ready",
    }
}

pub fn build(state: &State) -> Menu {
    let mut menu = Menu {
        look: Look {
            glyph: match &state.this_mac {
                Some((_, Some(_))) => Glyph::Connected,
                _ => Glyph::Ring,
            },
            badge: state.update.is_some(),
        },
        lines: Vec::new(),
        picks: Vec::new(),
    };
    let mut add = |line, pick| {
        menu.lines.push(line);
        menu.picks.push(pick);
    };
    let item = |title: &str, detail: Option<&str>, enabled| Line::Item {
        title: title.to_owned(),
        detail: detail.map(str::to_owned),
        enabled,
    };
    if let Some(version) = &state.update {
        let title = format!("Update to {version}…");
        add(item(&title, None, true), Some(Pick::Update));
        add(Line::Separator, None);
    }
    match &state.macs {
        Ok(macs) => {
            for mac in macs {
                let pick = Pick::Host(mac.id.clone());
                add(item(&mac.name, Some(&mac.detail), true), Some(pick));
            }
        }
        Err(why) => add(item(why, None, false), None),
    }
    if let Some((status, visitor)) = &state.this_mac {
        add(Line::Separator, None);
        add(Line::Heading("This Mac".to_owned()), None);
        add(item(phase(status), None, true), Some(Pick::ThisMac));
        if let Some(visitor) = visitor {
            let title = format!("Connected: {visitor}");
            add(item(&title, None, true), Some(Pick::ThisMac));
        }
    }
    add(Line::Separator, None);
    add(item("Open Porthole", None, true), Some(Pick::Open));
    add(item("Settings…", None, true), Some(Pick::Settings));
    add(Line::Separator, None);
    add(item("Quit Porthole", None, true), Some(Pick::Quit));
    menu
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mac(id: &str, detail: &str) -> Mac {
        Mac {
            id: id.into(),
            name: format!("{id}-mini"),
            detail: detail.into(),
        }
    }

    fn titles(menu: &Menu) -> Vec<String> {
        let title = |line: &Line| match line {
            Line::Item { title, detail, .. } => match detail {
                Some(detail) => format!("{title} ({detail})"),
                None => title.clone(),
            },
            Line::Heading(title) => format!("# {title}"),
            Line::Separator => "—".to_owned(),
        };
        menu.lines.iter().map(title).collect()
    }

    fn state() -> State {
        State {
            update: None,
            macs: Ok(vec![mac("a", "Ready"), mac("b", "Offline")]),
            this_mac: None,
        }
    }

    #[test]
    fn lists_macs_between_the_update_and_the_rest() {
        let mut state = state();
        let menu = build(&state);
        assert_eq!(
            titles(&menu),
            [
                "a-mini (Ready)",
                "b-mini (Offline)",
                "—",
                "Open Porthole",
                "Settings…",
                "—",
                "Quit Porthole"
            ]
        );
        assert_eq!(menu.picks[1], Some(Pick::Host("b".into())));
        assert_eq!(menu.picks[6], Some(Pick::Quit));
        assert!(!menu.look.badge);
        state.update = Some("1.2.0".into());
        let menu = build(&state);
        assert_eq!(
            titles(&menu)[..3],
            ["Update to 1.2.0…", "—", "a-mini (Ready)"]
        );
        assert_eq!(menu.picks[0], Some(Pick::Update));
        assert!(menu.look.badge);
        assert_eq!(menu.lines.len(), menu.picks.len());
    }

    #[test]
    fn this_mac_part_only_with_a_status() {
        let mut state = state();
        assert!(!titles(&build(&state)).contains(&"# This Mac".to_owned()));
        state.this_mac = Some((Phase::Ready([100, 64, 0, 1].into()), None));
        let menu = build(&state);
        let titles = titles(&menu);
        let at = titles.iter().position(|t| t == "# This Mac").unwrap();
        assert_eq!(titles[at + 1], "Ready");
        assert_eq!(titles[at + 2], "—");
        assert_eq!(menu.picks[at + 1], Some(Pick::ThisMac));
    }

    #[test]
    fn the_icon_fills_while_somebody_is_here() {
        let mut state = state();
        assert_eq!(build(&state).look.glyph, Glyph::Ring);
        let visitor = "alice@example.com on alices-macbook";
        state.this_mac = Some((Phase::Ready([100, 64, 0, 1].into()), Some(visitor.into())));
        let menu = build(&state);
        assert_eq!(menu.look.glyph, Glyph::Connected);
        assert!(titles(&menu).contains(&format!("Connected: {visitor}")));
    }

    #[test]
    fn only_the_one_link_is_heard() {
        assert!(opens_this_mac("porthole://settings/this-mac"));
        for other in [
            "porthole://settings/this-mac/",
            "porthole://settings/this-mac?apply=1",
            "porthole://settings/this-mac#apply",
            "porthole://settings/this-mac/../general",
            "porthole://settings/",
            "porthole://connect/basement-mini",
            "PORTHOLE://settings/this-mac",
            " porthole://settings/this-mac",
            "https://settings/this-mac",
            "",
        ] {
            assert!(!opens_this_mac(other), "{other}");
        }
    }

    #[test]
    fn without_tailscale_the_basics_remain() {
        let state = State {
            update: None,
            macs: Err("Tailscale isn’t connected".into()),
            this_mac: None,
        };
        let menu = build(&state);
        assert_eq!(
            titles(&menu),
            [
                "Tailscale isn’t connected",
                "—",
                "Open Porthole",
                "Settings…",
                "—",
                "Quit Porthole"
            ]
        );
        assert_eq!(menu.picks[0], None);
    }
}
