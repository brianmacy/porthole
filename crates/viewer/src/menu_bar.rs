//! What the icon in the menu bar shows. See ADR 0015.

use host::Phase;
use mac_sys::{
    devices::Standing,
    status_item::{Glyph, Line, Look},
};

/// What a line of the menu does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pick {
    /// Install the update.
    Update,
    /// Connect to the Mac with this id.
    Host(String),
    /// Restart the Mac with this id.
    Restart(String),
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
            Self::Restart(id) => format!("restart:{id}"),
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
            _ => match key.split_once(':')? {
                ("host", id) => Self::Host(id.to_owned()),
                ("restart", id) => Self::Restart(id.to_owned()),
                _ => return None,
            },
        })
    }
}

/// One of the user's Macs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mac {
    pub id: String,
    pub name: String,
    pub standing: Standing,
    /// Whether it can be restarted.
    pub known: bool,
}

/// Why there are no Macs to list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoMacs {
    pub title: &'static str,
    pub detail: Option<&'static str>,
    /// Whether something does not work that should.
    pub wrong: bool,
}

/// What the menu is made of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    /// The version of an update of the app that is ready to install.
    pub update: Option<String>,
    /// The user's Macs, or why there are none.
    pub macs: Result<Vec<Mac>, NoMacs>,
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

fn item(title: &str, detail: Option<&str>, pick: Pick) -> Line {
    Line::Item {
        key: pick.key(),
        title: title.to_owned(),
        detail: detail.map(str::to_owned),
    }
}

/// How things stand: the most important of what is going on.
fn header(state: &State) -> Line {
    let line = |title: String, detail: Option<&str>| Line::Header {
        title,
        detail: detail.map(str::to_owned),
        wrong: false,
    };
    if let Some((_, Some(visitor))) = &state.this_mac {
        return line(
            "Somebody is connected to this Mac".to_owned(),
            Some(visitor),
        );
    }
    let macs = match &state.macs {
        Ok(macs) => macs,
        Err(why) => {
            return Line::Header {
                title: why.title.to_owned(),
                detail: why.detail.map(str::to_owned),
                wrong: why.wrong,
            };
        }
    };
    let names = |standing| -> Vec<&str> {
        let those = macs.iter().filter(|mac| mac.standing == standing);
        those.map(|mac| mac.name.as_str()).collect()
    };
    if let [first, ..] = names(Standing::Connecting)[..] {
        return line(format!("Connecting to {first}…"), None);
    }
    match names(Standing::Open)[..] {
        [] => {}
        [one] => return line(format!("Connected to {one}"), None),
        ref more => return line(format!("Connected to {} Macs", more.len()), None),
    }
    match names(Standing::Ready).len() {
        0 if names(Standing::New).is_empty() => line(
            "No Mac ready".to_owned(),
            Some("They are off, asleep or without internet"),
        ),
        0 => line(
            "No Mac ready".to_owned(),
            Some("Connect to a new one to compare its code"),
        ),
        1 => line("1 Mac ready".to_owned(), None),
        more => line(format!("{more} Macs ready"), None),
    }
}

/// How it stands with this Mac, for the line that opens its settings.
fn this_mac(phase: &Phase, visited: bool) -> &'static str {
    match phase {
        _ if visited => "Connected",
        Phase::Joining => "Starting…",
        Phase::SignIn(_) => "Not signed in",
        Phase::Ready(_) => "Ready",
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
    let macs = state.macs.as_deref().unwrap_or_default();
    let mut lines = vec![header(state), Line::Separator];
    // Connecting is what people do every day, so it takes one click. The rest is below.
    for mac in macs {
        let pick = Pick::Host(mac.id.clone());
        lines.push(item(&mac.name, Some(mac.standing.word()), pick));
    }
    if !macs.is_empty() {
        lines.push(Line::Separator);
    }
    lines.push(item("Open Porthole", None, Pick::Open));
    let restarts: Vec<_> = macs
        .iter()
        .filter(|mac| mac.known)
        .map(|mac| {
            item(
                &format!("{}…", mac.name),
                None,
                Pick::Restart(mac.id.clone()),
            )
        })
        .collect();
    if !restarts.is_empty() {
        lines.push(Line::Submenu {
            title: "Restart".to_owned(),
            lines: restarts,
        });
    }
    if let Some((phase, visitor)) = &state.this_mac {
        let standing = this_mac(phase, visitor.is_some());
        lines.push(item("This Mac…", Some(standing), Pick::ThisMac));
    }
    lines.push(Line::Separator);
    // Either way Settings → Updates says more.
    let updates = match &state.update {
        Some(version) => format!("Update to {version}…"),
        None => "Check for Updates…".to_owned(),
    };
    lines.push(item(&updates, None, Pick::Update));
    lines.push(item("Settings…", None, Pick::Settings));
    lines.push(Line::Separator);
    lines.push(item("Quit Porthole", None, Pick::Quit));
    Menu { look, lines }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mac(id: &str, standing: Standing) -> Mac {
        Mac {
            id: id.into(),
            name: format!("{id}-mini"),
            standing,
            known: standing != Standing::New,
        }
    }

    fn state(standings: &[Standing]) -> State {
        let ids = ["a", "b", "c"];
        State {
            update: None,
            macs: Ok(ids
                .iter()
                .zip(standings)
                .map(|(id, standing)| mac(id, *standing))
                .collect()),
            this_mac: None,
        }
    }

    fn ready() -> Phase {
        Phase::Ready([100, 64, 0, 1].into())
    }

    /// The menu as text: the header with `#`, what is at the right end or below in parentheses.
    fn shown(lines: &[Line]) -> Vec<String> {
        let with = |title: &str, detail: &Option<String>| match detail {
            Some(detail) => format!("{title} ({detail})"),
            None => title.to_owned(),
        };
        let line = |line: &Line| match line {
            Line::Header {
                title,
                detail,
                wrong,
            } => {
                let sign = if *wrong { "! " } else { "" };
                format!("# {sign}{}", with(title, detail))
            }
            Line::Item { title, detail, .. } => with(title, detail),
            Line::Submenu { title, lines } => format!("{title} > {}", shown(lines).join(", ")),
            Line::Separator => "—".to_owned(),
        };
        lines.iter().map(line).collect()
    }

    fn top(state: &State) -> String {
        shown(&build(state).lines).remove(0)
    }

    /// What the line with this title does.
    fn pick(menu: &Menu, wanted: &str) -> Option<Pick> {
        fn find(lines: &[Line], wanted: &str) -> Option<Pick> {
            lines.iter().find_map(|line| match line {
                Line::Item { key, title, .. } if title == wanted => Pick::from_key(key),
                Line::Submenu { lines, .. } => find(lines, wanted),
                _ => None,
            })
        }
        find(&menu.lines, wanted)
    }

    #[test]
    fn every_pick_comes_back_from_its_key() {
        let all = [
            Pick::Update,
            Pick::Host("n1:x".into()),
            Pick::Restart("n1:x".into()),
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
        assert_eq!(Pick::from_key("other:n1"), None);
    }

    #[test]
    fn state_first_then_the_macs_then_the_rest() {
        let mut state = state(&[Standing::Ready, Standing::New, Standing::Offline]);
        let menu = build(&state);
        assert_eq!(
            shown(&menu.lines),
            [
                "# 1 Mac ready",
                "—",
                "a-mini (Ready)",
                "b-mini (New)",
                "c-mini (Offline)",
                "—",
                "Open Porthole",
                "Restart > a-mini…, c-mini…",
                "—",
                "Check for Updates…",
                "Settings…",
                "—",
                "Quit Porthole"
            ]
        );
        assert_eq!(pick(&menu, "b-mini"), Some(Pick::Host("b".into())));
        assert_eq!(pick(&menu, "c-mini…"), Some(Pick::Restart("c".into())));
        assert_eq!(pick(&menu, "Check for Updates…"), Some(Pick::Update));
        assert_eq!(pick(&menu, "Quit Porthole"), Some(Pick::Quit));
        assert!(!menu.look.badge);
        state.update = Some("1.2.0".into());
        let menu = build(&state);
        assert_eq!(pick(&menu, "Update to 1.2.0…"), Some(Pick::Update));
        // Only one line about updates.
        assert_eq!(pick(&menu, "Check for Updates…"), None);
        assert!(menu.look.badge);
    }

    #[test]
    fn the_top_says_what_matters_most() {
        use Standing::*;
        for (standings, expected) in [
            (&[Ready, Ready, New][..], "# 2 Macs ready"),
            (&[Open, Ready], "# Connected to a-mini"),
            (&[Open, Open], "# Connected to 2 Macs"),
            (&[Open, Connecting], "# Connecting to b-mini…"),
            (
                &[New, Offline],
                "# No Mac ready (Connect to a new one to compare its code)",
            ),
            (
                &[Offline, Offline],
                "# No Mac ready (They are off, asleep or without internet)",
            ),
        ] {
            assert_eq!(top(&state(standings)), expected);
        }
    }

    #[test]
    fn this_mac_only_with_a_status() {
        let mut state = state(&[Standing::Ready]);
        assert_eq!(pick(&build(&state), "This Mac…"), None);
        let sign_in = Phase::SignIn("https://example.com".into());
        for (phase, expected) in [
            (ready(), "This Mac… (Ready)"),
            (Phase::Joining, "This Mac… (Starting…)"),
            (sign_in, "This Mac… (Not signed in)"),
        ] {
            state.this_mac = Some((phase, None));
            let menu = build(&state);
            assert!(shown(&menu.lines).contains(&expected.to_owned()));
            assert_eq!(pick(&menu, "This Mac…"), Some(Pick::ThisMac));
        }
    }

    #[test]
    fn a_visitor_fills_the_icon_and_comes_first() {
        let mut state = state(&[Standing::Open]);
        assert_eq!(build(&state).look.glyph, Glyph::Ring);
        let visitor = "alice@example.com on alices-macbook";
        state.this_mac = Some((ready(), Some(visitor.into())));
        let menu = build(&state);
        assert_eq!(menu.look.glyph, Glyph::Connected);
        assert_eq!(
            top(&state),
            format!("# Somebody is connected to this Mac ({visitor})")
        );
        assert!(shown(&menu.lines).contains(&"This Mac… (Connected)".to_owned()));
    }

    #[test]
    fn without_macs_the_basics_remain() {
        let state = State {
            update: None,
            macs: Err(NoMacs {
                title: "Porthole can’t find your Macs",
                detail: Some("Open Porthole to see why"),
                wrong: true,
            }),
            this_mac: None,
        };
        assert_eq!(
            shown(&build(&state).lines),
            [
                "# ! Porthole can’t find your Macs (Open Porthole to see why)",
                "—",
                "Open Porthole",
                "—",
                "Check for Updates…",
                "Settings…",
                "—",
                "Quit Porthole"
            ]
        );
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
}
