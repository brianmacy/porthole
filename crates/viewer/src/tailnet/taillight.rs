//! Taillight, a Tailscale app on tailscale-rs, asked through its library: no program runs. Its extension
//! answers only apps signed by its team, and fails at once when Taillight is missing or stopped.

use std::{net::IpAddr, sync::Arc, time::Duration};

use taillight_client::{Client, Error, Status};
use tracing::debug;

use super::{Asking, AskingWay, Device, Source, TaillightConfig, Tailnet, Way, tailnet};

/// What Taillight's tunnel answers when it runs but could not make its status.
const FAILED: &str = "the tunnel failed while answering";

pub struct Taillight {
    client: Arc<Client>,
}

impl Taillight {
    pub fn new(config: &TaillightConfig) -> Taillight {
        let timeout = Duration::from_millis(config.timeout_ms.get());
        Taillight::with(Client::new(&config.team, timeout).with_cli(&config.cli))
    }

    fn with(client: Client) -> Taillight {
        Taillight {
            client: Arc::new(client),
        }
    }
}

impl Source for Taillight {
    fn name(&self) -> &'static str {
        "Taillight"
    }

    fn find(&self) -> Asking<'_> {
        Box::pin(async move { Ok(self.status().await?.as_ref().map(listed)) })
    }

    fn way(&self, address: IpAddr) -> AskingWay<'_> {
        Box::pin(async move { Ok(self.status().await?.map(|status| way(&status, address))) })
    }
}

impl Taillight {
    /// `None` if Taillight is missing or not connected.
    async fn status(&self) -> anyhow::Result<Option<Status>> {
        let client = self.client.clone();
        // The client waits for XPC's answer, for at most its timeout.
        match tokio::task::spawn_blocking(move || client.status()).await? {
            Ok(status) if taillight_client::is_connected(&status) => Ok(Some(status)),
            Ok(status) => {
                debug!(state = ?status.state, "Taillight is not connected");
                Ok(None)
            }
            Err(Error::Unavailable) => Ok(None),
            // A stopped tunnel says why. One that failed says this.
            Err(Error::Refused(why)) if !why.contains(FAILED) => {
                debug!(why, "Taillight is not connected");
                Ok(None)
            }
            Err(e) => Err(e.into()),
        }
    }
}

/// How Taillight reaches the device with this address: `None` while it is idle. Taillight has no peer relays.
fn way(status: &Status, address: IpAddr) -> Option<Way> {
    let peer = status
        .peers
        .iter()
        .find(|peer| address == IpAddr::V4(peer.ipv4) || address == IpAddr::V6(peer.ipv6))?;
    if !peer.cur_addr.is_empty() {
        Some(Way::Direct)
    } else if !peer.relay.is_empty() {
        Some(Way::Relay)
    } else {
        None
    }
}

/// The tailnet as Taillight's status says.
fn listed(status: &Status) -> Tailnet {
    // Control's user ids are positive.
    let id = |id: i64| u64::try_from(id).ok();
    let user = status
        .this_device
        .as_ref()
        .and_then(|this| id(this.user_id));
    let login = |user: u64| {
        let user = status.users.iter().find(|it| id(it.id) == Some(user))?;
        Some(user.login_name.clone())
    };
    let devices = status.peers.iter().map(|peer| Device {
        id: peer.id.clone(),
        name: peer.name.clone(),
        ipv4: Some(peer.ipv4),
        os: peer.os.clone(),
        user: id(peer.user_id),
        online: peer.online,
        app: Some(peer.app.clone()),
    });
    tailnet(user, login, devices)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::net::{Ipv4Addr, Ipv6Addr};

    use taillight_client::{State, User, testing};

    use super::*;

    const PATIENCE: Duration = Duration::from_secs(5);

    fn device(name: &str, last: u8, user_id: i64, os: &str, app: &str) -> taillight_client::Device {
        taillight_client::Device {
            id: format!("n{last}CNTRL"),
            name: name.into(),
            dns_name: format!("{name}.example.ts.net"),
            ipv4: Ipv4Addr::new(100, 64, 0, last),
            ipv6: Ipv6Addr::new(0xfd7a, 0x115c, 0xa1e0, 0, 0, 0, 0, last.into()),
            online: true,
            exit_node_option: false,
            subnet_routes: vec![],
            key: format!("nodekey:{last:064x}"),
            os: os.into(),
            app: app.into(),
            user_id,
            cur_addr: String::new(),
            relay: String::new(),
            post_quantum: true,
            tagged: false,
            peerapi_port: None,
            unsigned_peer_api_only: false,
        }
    }

    /// The tests' made-up tailnet (see `tailnet::tests::expected`) as Taillight says it.
    pub(crate) fn status() -> Status {
        Status {
            state: State::Running,
            this_device: Some(device("macbook", 1, 7, "macOS", "tailscale-rs (Taillight)")),
            peers: vec![
                device("imac", 5, 7, "macOS", ""),
                device(
                    "mini",
                    2,
                    7,
                    "macOS",
                    "tailscale-rs (porthole/0.1.3 port/4500)",
                ),
                device("phone", 4, 8, "iOS", ""),
                device(
                    "studio",
                    3,
                    8,
                    "",
                    "tailscale-rs (porthole/0.1.3 port/4501)",
                ),
            ],
            users: vec![
                User {
                    id: 7,
                    login_name: "me@example.com".into(),
                    display_name: "Me".into(),
                },
                User {
                    id: 8,
                    login_name: "friend@example.com".into(),
                    display_name: "Friend".into(),
                },
            ],
            magic_dns_suffix: "example.ts.net".into(),
            ..Status::default()
        }
    }

    /// Taillight in this process, answering over XPC as its extension does.
    pub(crate) fn serve(
        answer: impl Fn() -> Result<Status, String> + Send + Sync + 'static,
    ) -> (testing::Taillight, Taillight) {
        let taillight = testing::Taillight::serve(answer);
        let source = Taillight::with(taillight.client(PATIENCE));
        (taillight, source)
    }

    #[tokio::test]
    async fn lists_what_taillight_says() {
        let (_running, source) = serve(|| Ok(status()));
        assert_eq!(
            source.find().await.unwrap(),
            Some(super::super::tests::expected())
        );
    }

    #[tokio::test]
    async fn knows_the_way() {
        let with = |cur_addr: &str, relay: &str| {
            let mut status = status();
            status.peers[0].cur_addr = cur_addr.into();
            status.peers[0].relay = relay.into();
            status
        };
        let peer = &status().peers[0];
        let (v4, v6) = (IpAddr::V4(peer.ipv4), IpAddr::V6(peer.ipv6));
        assert_eq!(way(&with("192.0.2.2:41641", ""), v4), Some(Way::Direct));
        assert_eq!(way(&with("", "nyc"), v6), Some(Way::Relay));
        assert_eq!(way(&with("", ""), v4), None);
        assert_eq!(way(&status(), "100.64.0.250".parse().unwrap()), None);

        let (_running, source) = serve(move || Ok(with("192.0.2.2:41641", "")));
        assert_eq!(source.way(v4).await.unwrap(), Some(Some(Way::Direct)));
    }

    #[tokio::test]
    async fn a_stopped_or_missing_taillight_is_not_connected() {
        let (_stopped, source) =
            serve(|| Err("the tunnel has no engine: it was stopped or did not start".into()));
        assert_eq!(source.find().await.unwrap(), None);
        let (_signed_out, source) = serve(|| {
            Ok(Status {
                state: State::NeedsLogin,
                ..Status::default()
            })
        });
        assert_eq!(source.find().await.unwrap(), None);
        // No Taillight of this team is installed.
        let missing = Taillight::new(&super::super::tests::no_taillight());
        assert_eq!(missing.find().await.unwrap(), None);
    }

    #[tokio::test]
    async fn a_failing_taillight_is_a_problem() {
        let (_running, source) =
            serve(|| Err("the tunnel failed while answering; see the system log".into()));
        assert!(source.find().await.is_err());
    }

    #[tokio::test]
    async fn a_slow_taillight_is_a_problem() {
        let slow = testing::Taillight::serve(|| {
            std::thread::sleep(Duration::from_millis(500));
            Ok(status())
        });
        let source = Taillight::with(slow.client(Duration::from_millis(50)));
        let problem = source.find().await.unwrap_err();
        assert_eq!(problem.to_string(), "Taillight did not answer in time");
    }
}
