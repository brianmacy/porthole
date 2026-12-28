//! What the node says while it runs: what is wrong with it, and how the others reach it.

use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

use anyhow::Result;
use host::Problem;
use tailscale::{Device, DisplayMessage, PeerPath};
use tracing::{info, warn};

/// The longest title and text that are shown, in characters.
const TITLE: usize = 100;
const TEXT: usize = 500;
/// The longest link that can be opened, in bytes.
const LINK: usize = 1000;
/// So many problems are shown at most, the worst first.
const PROBLEMS: usize = 5;

/// Logs what is wrong with the node, and gives it to `tell`, each time that it changes. Ends with the node.
pub(crate) async fn follow_problems(
    device: Arc<Device>,
    tell: impl Fn(Vec<Problem>),
) -> Result<()> {
    let mut said = device.control_messages().await?;
    let mut has_address = device.self_node().await?.tailnet_address.ipv4.is_some();
    let address = device.ipv4_addr();
    tokio::pin!(address);
    let mut before = Vec::new();
    loop {
        let mut problems = cleaned(&said.borrow_and_update());
        if !has_address {
            problems.insert(0, no_address());
        }
        if problems != before {
            for Problem { title, text, link } in &problems {
                warn!(link, "{title}: {text}");
            }
            if problems.is_empty() {
                info!("no problems any more");
            }
            tell(problems.clone());
            before = problems;
        }
        tokio::select! {
            changed = said.changed() => if changed.is_err() {
                return Ok(());
            },
            address = &mut address, if !has_address => {
                address?;
                has_address = true;
            }
        }
    }
}

/// Our own words, because Tailscale's server need not say why.
fn no_address() -> Problem {
    Problem {
        title: "No IPv4 address".to_owned(),
        text: "Tailscale has given this Mac no IPv4 address. Porthole needs one, and waits for it."
            .to_owned(),
        link: None,
    }
}

/// What Tailscale's server says is wrong, fit to be shown.
fn cleaned(said: &BTreeMap<String, DisplayMessage>) -> Vec<Problem> {
    let mut said: Vec<_> = said.values().collect();
    said.sort_by_key(|it| match it.severity.as_str() {
        "high" => 0,
        "medium" => 1,
        _ => 2,
    });
    let problems = said.into_iter().take(PROBLEMS).map(|it| Problem {
        title: plain(&it.title, TITLE),
        text: plain(&it.text, TEXT),
        link: it.primary_action.as_ref().and_then(|it| link(&it.url)),
    });
    problems.collect()
}

/// One line without anything that changes how the rest looks. What is longer than `most` characters ends with "…".
fn plain(text: &str, most: usize) -> String {
    let unseen = |c: char| {
        c.is_control()
            || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}')
    };
    // One more than there is room for shows whether there is more.
    let text = text.chars().map(|c| if unseen(c) { ' ' } else { c });
    let mut text: String = text.skip_while(|c| *c == ' ').take(most + 1).collect();
    if let Some((end, _)) = text.char_indices().nth(most) {
        let end = text[..end].char_indices().last().map_or(0, |(at, _)| at);
        text.truncate(end);
        text.push('…');
    }
    text.trim_end().to_owned()
}

/// The whole link or none: a part of one leads somewhere else.
fn link(url: &str) -> Option<String> {
    let fits = url.len() <= LINK && url.chars().all(|c| c.is_ascii_graphic());
    (fits && host::is_web_page(url)).then(|| url.to_owned())
}

/// Logs how each peer is reached, each time that it changes, except through DERP, which the node logs itself. It logs a way through
/// a peer relay as a direct one, so `config/daemon.yaml` leaves that line of the node out. Ends with the node.
pub(crate) async fn follow_paths(device: Arc<Device>) -> Result<()> {
    let mut changes = device.peer_health_changes().await?;
    let mut logged = HashMap::new();
    loop {
        for (key, health) in device.peer_health().await? {
            let Some(way) = health.path.as_ref().map(way) else {
                continue;
            };
            if logged.insert(key, way) == Some(way) {
                continue;
            }
            if let Some(way) = way {
                let peers = device.peers().await?;
                let peer = peers.into_iter().find(|it| it.node_key == key);
                info!(peer = peer.map(|it| it.hostname), "{way}");
            }
        }
        if changes.changed().await.is_err() {
            return Ok(());
        }
    }
}

/// What to call it, without addresses. `None` for DERP.
fn way(path: &PeerPath) -> Option<&'static str> {
    match path {
        PeerPath::Direct(_) => Some("direct path"),
        PeerPath::PeerRelay { .. } => Some("no direct path, going through a peer relay"),
        PeerPath::Relay(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use tailscale::DisplayMessageAction;

    use super::*;

    #[test]
    fn text_is_one_short_line() {
        assert_eq!(plain("  a\r\nb\u{1b}[31m\u{202e}c\n", 100), "a  b [31m c");
        assert_eq!(plain("äöüß", 4), "äöüß");
        assert_eq!(plain("äöüßx", 4), "äöü…");
        assert_eq!(plain("", 4), "");
    }

    #[test]
    fn a_link_is_whole_or_not_there() {
        let good = "https://login.tailscale.com/admin/machines?q=1#a";
        assert_eq!(link(good).as_deref(), Some(good));
        for bad in [
            "",
            "https://",
            "http://example.com",
            "file:///Applications/Calculator.app",
            "javascript:alert(1)",
            "https://example.com/a b",
            "https://example.com/\nb",
            "https://exämple.com",
        ] {
            assert_eq!(link(bad), None, "{bad:?}");
        }
        let long = format!("https://example.com/{}", "a".repeat(LINK));
        assert_eq!(link(&long), None);
    }

    #[test]
    fn the_worst_problems_come_first_and_not_too_many() {
        let message = |severity: &str| DisplayMessage {
            title: severity.into(),
            severity: severity.into(),
            primary_action: Some(DisplayMessageAction {
                url: "https://example.com".into(),
                label: "Look".into(),
            }),
            ..DisplayMessage::default()
        };
        let mut said: BTreeMap<_, _> = (0..9).map(|i| (i.to_string(), message("low"))).collect();
        said.insert("x".into(), message("medium"));
        said.insert("y".into(), message("high"));
        let problems = cleaned(&said);
        let titles: Vec<_> = problems.iter().map(|it| it.title.as_str()).collect();
        assert_eq!(titles, ["high", "medium", "low", "low", "low"]);
        assert_eq!(problems[0].link.as_deref(), Some("https://example.com"));
    }

    #[test]
    fn a_peer_relay_is_not_a_direct_path() {
        let server = "192.0.2.1:7777".parse().unwrap();
        assert_eq!(way(&PeerPath::Direct(server)), Some("direct path"));
        let relayed = way(&PeerPath::PeerRelay { server, vni: 7 });
        assert_eq!(relayed, Some("no direct path, going through a peer relay"));
        assert_eq!(way(&PeerPath::Relay("nyc".into())), None);
    }
}
