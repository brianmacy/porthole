//! Finds the Macs on the tailnet that run Porthole, by asking a Tailscale app on this Mac: Tailscale's own,
//! through its command, or Taillight, through its library. The first one that is connected is used.

#[cfg(feature = "taillight")]
mod taillight;
mod tailscale;

use std::{
    future::Future,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    num::NonZeroU64,
    path::PathBuf,
    pin::Pin,
};

use anyhow::Result;
use serde::Deserialize;
use tracing::{debug, warn};

/// A Mac that can be connected to.
#[derive(Debug, Clone, PartialEq)]
pub struct Host {
    /// Tailscale's, and different after the Mac has joined anew.
    pub id: String,
    pub name: String,
    pub address: SocketAddr,
    pub online: bool,
    /// The login name of whoever it belongs to, if that is somebody else.
    pub owner: Option<String>,
}

#[derive(Debug, Default, PartialEq)]
pub struct Tailnet {
    /// The login name of whoever uses this Mac.
    pub login: Option<String>,
    pub hosts: Vec<Host>,
    /// Other Macs of this user, which do not run Porthole.
    pub others: Vec<String>,
}

/// How packets get to a device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Way {
    Direct,
    /// Through another device of the tailnet.
    PeerRelay,
    /// Through one of Tailscale's relays, which are slower.
    Relay,
}

/// The apps to ask, and how.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Asked in this order; the first that is connected is used.
    pub ask: Vec<App>,
    pub taillight: TaillightConfig,
    /// Where Tailscale's command may be. The first one that exists is used.
    pub tailscale: Vec<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum App {
    Taillight,
    Tailscale,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaillightConfig {
    /// The Developer ID team that signs Taillight. Its extension answers only apps of the same team.
    pub team: String,
    /// How long to wait for Taillight's answer.
    pub timeout_ms: NonZeroU64,
    /// Taillight's command line, which is asked while its extension is not there.
    pub cli: PathBuf,
}

/// A device as a Tailscale app describes it, before it is known whether it runs Porthole.
#[derive(Debug, Clone)]
struct Device {
    id: String,
    name: String,
    ipv4: Option<Ipv4Addr>,
    /// Such as `macOS`; empty if the app doesn't say, as for Tailscale's own node.
    os: String,
    /// Whom it belongs to; `None` if the app names nobody sensible.
    user: Option<u64>,
    online: bool,
    /// What it announces about itself, such as `tailscale-rs (porthole/0.1.0 port/4500)`; `None` if unknown.
    app: Option<String>,
}

impl Device {
    /// Whether it could be a Mac running Porthole: only these are worth asking about.
    fn may_be_a_host(&self) -> bool {
        self.ipv4.is_some() && matches!(self.os.as_str(), "" | "macOS")
    }
}

/// The port from something like `tailscale-rs (porthole/0.1.0 port/4500)`.
fn port(app: &str) -> Option<u16> {
    let mut words = app.split([' ', '(', ')']);
    words.find(|word| word.starts_with("porthole/"))?;
    words.next()?.strip_prefix("port/")?.parse().ok()
}

/// The tailnet of the user `user`, from the devices an app knows and the login names it has for users.
fn tailnet(
    user: Option<u64>,
    login: impl Fn(u64) -> Option<String>,
    devices: impl IntoIterator<Item = Device>,
) -> Tailnet {
    let mut tailnet = Tailnet {
        login: user.and_then(&login),
        ..Tailnet::default()
    };
    for device in devices.into_iter().filter(Device::may_be_a_host) {
        let is_mine = device.user.is_some() && device.user == user;
        let found = device.app.as_deref().and_then(port).zip(device.ipv4);
        match found {
            Some((port, address)) => tailnet.hosts.push(Host {
                name: device.name,
                address: (address, port).into(),
                online: device.online,
                // A device can say anything about itself, but not whom it belongs to.
                owner: (!is_mine).then(|| {
                    let owner = device.user.and_then(&login);
                    owner.unwrap_or_else(|| "somebody unknown".to_owned())
                }),
                id: device.id,
            }),
            None if device.os == "macOS" && is_mine => {
                tailnet.others.push(device.name);
            }
            None => {}
        }
    }
    tailnet
        .hosts
        .sort_by(|a, b| b.online.cmp(&a.online).then(a.name.cmp(&b.name)));
    tailnet.others.sort();
    tailnet
}

type Asking<'a> = Pin<Box<dyn Future<Output = Result<Option<Tailnet>>> + Send + 'a>>;
type AskingWay<'a> = Pin<Box<dyn Future<Output = Result<Option<Option<Way>>>> + Send + 'a>>;

/// A Tailscale app that can be asked for the tailnet.
pub trait Source: Send + Sync {
    /// For logs.
    fn name(&self) -> &'static str;
    /// The tailnet; `None` if the app is missing or not connected, an error if it has a problem.
    fn find(&self) -> Asking<'_>;
    /// How packets get to the device with this address; `None` if the app is missing or not connected,
    /// `Some(None)` if it does not know, for example without traffic.
    fn way(&self, address: IpAddr) -> AskingWay<'_>;
}

/// The apps the config names, in its order. One this build can't ask is left out.
pub fn sources(config: &Config) -> Vec<Box<dyn Source>> {
    let mut sources: Vec<Box<dyn Source>> = Vec::new();
    for app in &config.ask {
        match app {
            #[cfg(feature = "taillight")]
            App::Taillight => sources.push(Box::new(taillight::Taillight::new(&config.taillight))),
            #[cfg(not(feature = "taillight"))]
            App::Taillight => {
                let TaillightConfig {
                    team,
                    timeout_ms,
                    cli,
                } = &config.taillight;
                debug!(team, timeout_ms, ?cli, "this build can't ask Taillight");
            }
            App::Tailscale => sources.push(Box::new(tailscale::Tailscale::new(&config.tailscale))),
        }
    }
    if sources.is_empty() {
        warn!("the config names no Tailscale app that this build can ask");
    }
    sources
}

/// The tailnet of the first source that is connected. Otherwise the first problem, if any: `None` if every
/// app is missing or not connected.
pub async fn find(sources: &[Box<dyn Source>]) -> Result<Option<Tailnet>> {
    let mut problem = None;
    for source in sources {
        match source.find().await {
            Ok(Some(tailnet)) => {
                debug!(
                    source = source.name(),
                    hosts = tailnet.hosts.len(),
                    "found the tailnet"
                );
                if let Some(problem) = problem {
                    warn!(
                        used = source.name(),
                        "another app has a problem: {problem:#}"
                    );
                }
                return Ok(Some(tailnet));
            }
            Ok(None) => debug!(source = source.name(), "not connected"),
            Err(e) => {
                debug!(source = source.name(), "a problem: {e:#}");
                problem.get_or_insert(e);
            }
        }
    }
    problem.map_or(Ok(None), Err)
}

/// How packets get to the device with this address, as the first source that is connected says: the one
/// that [`find`] uses.
pub async fn way(sources: &[Box<dyn Source>], address: IpAddr) -> Result<Option<Way>> {
    let mut problem = None;
    for source in sources {
        match source.way(address).await {
            Ok(Some(way)) => return Ok(way),
            Ok(None) => {}
            Err(e) => {
                problem.get_or_insert(e);
            }
        }
    }
    problem.map_or(Ok(None), Err)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn only_our_announcement_counts() {
        assert_eq!(port("tailscale-rs (porthole/0.1.0 port/4500)"), Some(4500));
        for other in [
            "",
            "tailscale-rs (remote-desktop)",
            "tailscale-rs (porthole/0.1.0)",
            "porthole/0.1.0 port/99999",
            "port/4500",
        ] {
            assert_eq!(port(other), None, "{other}");
        }
    }

    /// No Taillight of this team is installed.
    pub(crate) fn no_taillight() -> TaillightConfig {
        TaillightConfig {
            team: "0000000000".into(),
            timeout_ms: NonZeroU64::new(1000).unwrap(),
            cli: "/nonexistent/Taillight".into(),
        }
    }

    /// With the real backend: an app that fails does not hide one that works, and is heard of if none does.
    #[tokio::test]
    async fn an_app_with_a_problem_is_skipped() {
        use super::tailscale::{
            Tailscale,
            tests::{command, folder},
        };
        let dir = folder("problem");
        let works = command(&dir, true);
        let source = |program| Box::new(Tailscale::new(&[program])) as Box<dyn Source>;
        let broken = || source(PathBuf::from("/usr/bin/false"));
        let found = find(&[broken(), source(works.clone())]).await.unwrap();
        assert_eq!(found, Some(expected()));
        assert!(find(&[broken()]).await.is_err());

        let mini = "100.64.0.2".parse().unwrap();
        assert!(way(&[broken(), source(works)], mini).await.is_ok());
        assert!(way(&[broken()], mini).await.is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Somebody without a sensible id is nobody, also next to another one.
    #[test]
    fn devices_of_nobody_are_not_ours() {
        let device = Device {
            id: "n1".into(),
            name: "mini".into(),
            ipv4: Some(Ipv4Addr::new(100, 64, 0, 2)),
            os: "macOS".into(),
            user: None,
            online: true,
            app: Some("tailscale-rs (porthole/0.1.0 port/4500)".into()),
        };
        let found = tailnet(None, |_| None, [device]);
        assert_eq!(found.hosts[0].owner.as_deref(), Some("somebody unknown"));
    }

    /// What every source must find in the made-up tailnet of the tests: the user `7` (me@example.com) has a
    /// MacBook (this Mac), a mini that runs Porthole, and an iMac that doesn't; the user `8` (friend@example.com)
    /// has a studio that runs Porthole, and a phone.
    pub(crate) fn expected() -> Tailnet {
        Tailnet {
            login: Some("me@example.com".into()),
            hosts: vec![
                Host {
                    id: "n2CNTRL".into(),
                    name: "mini".into(),
                    address: "100.64.0.2:4500".parse().unwrap(),
                    online: true,
                    owner: None,
                },
                Host {
                    id: "n3CNTRL".into(),
                    name: "studio".into(),
                    address: "100.64.0.3:4501".parse().unwrap(),
                    online: true,
                    owner: Some("friend@example.com".into()),
                },
            ],
            others: vec!["imac".into()],
        }
    }

    /// Which app is used, with both real backends: Taillight in this process over XPC, and Tailscale's
    /// command for the same tailnet. Taillight's answer has the mini offline, to tell the two apart.
    #[cfg(feature = "taillight")]
    #[tokio::test]
    async fn the_connected_app_is_used() {
        use super::{
            taillight::tests::{serve, status},
            tailscale::{
                Tailscale,
                tests::{command, folder},
            },
        };
        let dir = folder("which-app");
        let official =
            |connected| Box::new(Tailscale::new(&[command(&dir, connected)])) as Box<dyn Source>;
        let no_official = || Box::new(Tailscale::new(&[dir.join("missing")])) as Box<dyn Source>;
        let taillight = |answer: fn() -> Result<taillight_client::Status, String>| {
            let (running, source) = serve(answer);
            (running, Box::new(source) as Box<dyn Source>)
        };
        let no_taillight =
            || Box::new(super::taillight::Taillight::new(&no_taillight())) as Box<dyn Source>;
        let connected: fn() -> Result<taillight_client::Status, String> = || {
            let mut status = status();
            status
                .peers
                .iter_mut()
                .filter(|peer| peer.name == "mini")
                .for_each(|mini| mini.online = false);
            Ok(status)
        };
        let stopped: fn() -> Result<taillight_client::Status, String> =
            || Err("the tunnel has no engine".into());
        let from_taillight = || {
            let mut tailnet = expected();
            tailnet.hosts[0].online = false;
            tailnet.hosts.reverse();
            tailnet
        };

        // Taillight missing: Tailscale's own, without delay.
        let start = std::time::Instant::now();
        assert_eq!(
            find(&[no_taillight(), official(true)]).await.unwrap(),
            Some(expected())
        );
        assert!(
            start.elapsed() < std::time::Duration::from_secs(1),
            "{:?}",
            start.elapsed()
        );
        // Taillight stopped: the same.
        let (_stopped, stopped_taillight) = taillight(stopped);
        assert_eq!(
            find(&[stopped_taillight, official(true)]).await.unwrap(),
            Some(expected())
        );
        // Only Taillight.
        let (_running, running) = taillight(connected);
        assert_eq!(
            find(&[running, no_official()]).await.unwrap(),
            Some(from_taillight())
        );
        let (_running, running) = taillight(connected);
        assert_eq!(
            find(&[running, official(false)]).await.unwrap(),
            Some(from_taillight())
        );
        // Both connected: the one asked first.
        let (_running, running) = taillight(connected);
        assert_eq!(
            find(&[running, official(true)]).await.unwrap(),
            Some(from_taillight())
        );
        let (_running, running) = taillight(connected);
        assert_eq!(
            find(&[official(true), running]).await.unwrap(),
            Some(expected())
        );
        // Neither.
        assert_eq!(
            find(&[no_taillight(), official(false)]).await.unwrap(),
            None
        );
        assert_eq!(find(&[no_taillight(), no_official()]).await.unwrap(), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Without the feature, only Tailscale's own app is asked, with or without Taillight on this Mac.
    #[tokio::test]
    async fn the_official_app_alone() {
        use super::tailscale::tests::{command, folder};
        let dir = folder("official-alone");
        let config = Config {
            ask: vec![App::Taillight, App::Tailscale],
            taillight: no_taillight(),
            tailscale: vec![dir.join("missing"), command(&dir, true)],
        };
        assert_eq!(find(&sources(&config)).await.unwrap(), Some(expected()));
        let stopped = Config {
            tailscale: vec![command(&dir, false)],
            ..config
        };
        assert_eq!(find(&sources(&stopped)).await.unwrap(), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_config_names_the_apps() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../config/viewer.yaml");
        let config: crate::Config = mux::load(path.as_ref()).unwrap();
        assert_eq!(config.tailnet.ask, [App::Taillight, App::Tailscale]);
        let names: Vec<_> = sources(&config.tailnet)
            .iter()
            .map(|source| source.name())
            .collect();
        if cfg!(feature = "taillight") {
            assert_eq!(names, ["Taillight", "Tailscale"]);
        } else {
            assert_eq!(names, ["Tailscale"]);
        }
    }

    /// Needs a connected Tailscale app: `cargo test -p viewer -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore = "depends on this Mac's tailnet"]
    async fn lists_the_tailnet() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../config/viewer.yaml");
        let config: crate::Config = mux::load(path.as_ref()).unwrap();
        for source in sources(&config.tailnet) {
            match source.find().await {
                Ok(Some(tailnet)) => {
                    let hosts: Vec<_> = tailnet.hosts.iter().map(|h| (&h.name, h.online)).collect();
                    println!(
                        "{}: hosts {hosts:?}, other Macs {:?}",
                        source.name(),
                        tailnet.others
                    );
                    for host in &tailnet.hosts {
                        let way = source.way(host.address.ip()).await;
                        println!("  {}: way {way:?}", host.name);
                    }
                }
                other => println!("{}: {other:?}", source.name()),
            }
        }
        find(&sources(&config.tailnet)).await.unwrap().unwrap();
    }
}
