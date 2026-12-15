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

impl Pick {
    /// For [`Line::Item`], which gives it back when the line is chosen.
    fn key(&self) -> String {
        match self {
            Self::Update => "update".to_owned(),
            Self::Host(id) => format!("host:{id}"),
            Self::ThisMac => "this-mac".to_owned(),
            Self::Open => "open".to_owned(),
            Self::Settings => "settings".to_owned(),
            Self::Quit => "quit".to_owned(),
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Some(match key {
            "update" => Self::Update,
            "this-mac" => Self::ThisMac,
            "open" => Self::Open,
            "settings" => Self::Settings,
            "quit" => Self::Quit,
            _ => Self::Host(key.strip_prefix("host:")?.to_owned()),
        })
    }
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
    /// The version of an update of the app that is ready to install.
    pub update: Option<String>,
    /// The user's Macs, or why there are none.
    pub macs: Result<Vec<Mac>, String>,
    /// What the service on this Mac says, if it runs and this user may read it.
    pub this_mac: Option<(Phase, Option<String>)>,
}

/// The icon and the lines of the menu. Each line that can be chosen has the key of its [`Pick`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Menu {
    pub look: Look,
    pub lines: Vec<Line>,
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

/// A line that can be chosen if it has a `pick`.
fn item(title: &str, detail: Option<&str>, pick: Option<Pick>) -> Line {
    Line::Item {
        key: pick.as_ref().map(Pick::key).unwrap_or_default(),
        title: title.to_owned(),
        detail: detail.map(str::to_owned),
        enabled: pick.is_some(),
    }
}

pub fn build(state: &State) -> Menu {
    let look = Look {
        glyph: match &state.this_mac {
            Some((_, Some(_))) => Glyph::Connected,
            _ => Glyph::Ring,
        },
        badge: state.update.is_some(),
    };
    let mut lines = Vec::new();
    if let Some(version) = &state.update {
        let title = format!("Update to {version}…");
        lines.push(item(&title, None, Some(Pick::Update)));
        lines.push(Line::Separator);
    }
    match &state.macs {
        Ok(macs) => {
            for mac in macs {
                let pick = Pick::Host(mac.id.clone());
                lines.push(item(&mac.name, Some(&mac.detail), Some(pick)));
            }
        }
        Err(why) => lines.push(item(why, None, None)),
    }
    if let Some((status, visitor)) = &state.this_mac {
        lines.push(Line::Separator);
        lines.push(Line::Heading("This Mac".to_owned()));
        lines.push(item(phase(status), None, Some(Pick::ThisMac)));
        if let Some(visitor) = visitor {
            let title = format!("Connected: {visitor}");
            lines.push(item(&title, None, Some(Pick::ThisMac)));
        }
    }
    lines.push(Line::Separator);
    lines.push(item("Open Porthole", None, Some(Pick::Open)));
    lines.push(item("Settings…", None, Some(Pick::Settings)));
    // A ready update is at the top. Otherwise people can still look for one, and Settings → Updates says what was found.
    if state.update.is_none() {
        lines.push(item("Check for Updates…", None, Some(Pick::Update)));
    }
    lines.push(Line::Separator);
    lines.push(item("Quit Porthole", None, Some(Pick::Quit)));
    Menu { look, lines }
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

    /// What each line does.
    fn picks(menu: &Menu) -> Vec<Option<Pick>> {
        let pick = |line: &Line| match line {
            Line::Item { key, .. } => Pick::from_key(key),
            _ => None,
        };
        menu.lines.iter().map(pick).collect()
    }

    #[test]
    fn every_pick_comes_back_from_its_key() {
        let all = [
            Pick::Update,
            Pick::Host("n1:x".into()),
            Pick::ThisMac,
            Pick::Open,
            Pick::Settings,
            Pick::Quit,
        ];
        for pick in all {
            assert_eq!(Pick::from_key(&pick.key()), Some(pick));
        }
        assert_eq!(Pick::from_key(""), None);
        assert_eq!(Pick::from_key("other"), None);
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
                "Check for Updates…",
                "—",
                "Quit Porthole"
            ]
        );
        assert_eq!(picks(&menu)[1], Some(Pick::Host("b".into())));
        assert_eq!(picks(&menu)[5], Some(Pick::Update));
        assert_eq!(picks(&menu)[7], Some(Pick::Quit));
        assert!(!menu.look.badge);
        state.update = Some("1.2.0".into());
        let menu = build(&state);
        assert_eq!(
            titles(&menu)[..3],
            ["Update to 1.2.0…", "—", "a-mini (Ready)"]
        );
        assert_eq!(picks(&menu)[0], Some(Pick::Update));
        // Only one line about updates.
        assert!(!titles(&menu).contains(&"Check for Updates…".to_owned()));
        assert!(menu.look.badge);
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
        assert_eq!(picks(&menu)[at + 1], Some(Pick::ThisMac));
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
                "Check for Updates…",
                "—",
                "Quit Porthole"
            ]
        );
        assert_eq!(picks(&menu)[0], None);
    }
}
