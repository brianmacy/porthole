//! Our own Tailscale node, which hears only users on the allowlist. See ADR 0003.

mod gate;
mod listener;
mod news;
#[cfg(test)]
mod restart;
mod socket;

use std::{
    fs,
    io::ErrorKind,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    pin::Pin,
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result};
use host::Problem;
use serde::Deserialize;
use tailscale::{
    AppInfo, AuthState, Device, ShutdownStatus,
    netstack::{self, UdpSocket},
};
use tracing::{info, warn};

use crate::{
    gate::{Gate, LoginOf, is_allowed},
    listener::{Family, Listening},
};
pub use crate::{listener::TailnetListener, socket::TailnetSocket};
/// For a panic hook that ends the program: whether the node survives this panic. One in its network stack ends only that, a few
/// times, and the node starts another. The socket and the listener here go on with it.
pub use tailscale::netstack_restarts_after_panic as node_survives_panic;

/// How long the node may take to end. The router may need a moment to close the port.
const FAREWELL: Duration = Duration::from_secs(3);

/// How to join the tailnet.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Needed only to join for the first time.
    auth_key_file: Option<PathBuf>,
    /// The node's own keys. Keep it private.
    state_file: PathBuf,
    /// Where the node keeps the chain of Tailnet Lock updates that it has checked. Without it, on a tailnet that uses Tailnet
    /// Lock, the node would leave out every peer that needs a signature. Only the service may write there.
    tailnet_lock_dir: PathBuf,
    port: u16,
    /// For the packets between the nodes, so that a router can have a rule for them. If it is taken, the node uses another one.
    udp_port: u16,
    udp_buffer_bytes: usize,
    udp_buffer_datagrams: usize,
    /// Datagrams waiting between QUIC and the node.
    socket_queue: usize,
}

/// Who our node is and whom it answers.
#[derive(Debug)]
pub struct Identity {
    /// What the others call it.
    pub name: String,
    /// For the rules of the tailnet.
    pub tags: Vec<String>,
    /// Tailscale login names. Everyone else is ignored.
    pub allowed_users: Vec<String>,
    /// For `tailscale ssh` to check.
    pub ssh_host_keys: Vec<String>,
}

/// Our node on the tailnet.
pub struct Tailnet {
    device: Arc<Device>,
    config: Config,
    allowed_users: Vec<String>,
}

/// What the node needs to know besides its keys.
fn configure(
    settings: &mut tailscale::Config,
    config: &Config,
    identity: &Identity,
    port_mapping: bool,
) {
    let version = env!("CARGO_PKG_VERSION");
    settings.client_name = Some(proto::announcement(version, config.port));
    // For the tailnet's admins. The keys are in a plain file, and an update of the service always needs a click and a password.
    settings.app_info = AppInfo {
        version: Some(version.to_owned()),
        package: None,
        allows_update: false,
        state_encrypted: Some(false),
    };
    settings.ssh_host_keys.clone_from(&identity.ssh_host_keys);
    settings.requested_hostname = Some(identity.name.clone());
    settings.requested_tags.clone_from(&identity.tags);
    // The node drops everybody else's packets before its network stack sees them. The gate is the second check.
    settings.allowed_users = Some(identity.allowed_users.clone());
    settings.udp_port = config.udp_port;
    settings.port_mapping = port_mapping;
    settings.udp_buffer_size = config.udp_buffer_bytes;
    settings.udp_message_count = config.udp_buffer_datagrams;
    settings.tailnet_lock_dir = Some(config.tailnet_lock_dir.clone());
}

/// Joins the tailnet. With `port_mapping`, the node asks the router for a port through which others reach it directly.
///
/// If somebody has to sign in first, `sign_in` gets the link that they have to open, and this waits until they have done it.
/// `problems` gets all that is wrong with the node, each time that it changes, also while this still waits.
pub async fn join(
    config: &Config,
    identity: Identity,
    port_mapping: bool,
    sign_in: impl FnOnce(String),
    problems: impl Fn(Vec<Problem>) + Send + Sync + 'static,
) -> Result<Tailnet> {
    let auth_key = match &config.auth_key_file {
        None => None,
        Some(file) => match fs::read_to_string(file) {
            Ok(key) => Some(key.trim().to_owned()),
            Err(e) if e.kind() == ErrorKind::NotFound => None,
            Err(e) => return Err(e).with_context(|| file.display().to_string()),
        },
    };
    let mut settings = tailscale::Config::default_with_key_file(&config.state_file).await?;
    configure(&mut settings, config, &identity, port_mapping);
    let device = enter(&settings, auth_key, sign_in, problems).await?;
    if let Some(file) = config.auth_key_file.as_deref() {
        remove_auth_key(file);
    }
    Ok(Tailnet {
        device,
        config: config.clone(),
        allowed_users: identity.allowed_users,
    })
}

/// Starts the node, and waits until others can reach it.
async fn enter(
    settings: &tailscale::Config,
    auth_key: Option<String>,
    sign_in: impl FnOnce(String),
    problems: impl Fn(Vec<Problem>) + Send + Sync + 'static,
) -> Result<Arc<Device>> {
    info!(auth_key = auth_key.is_some(), "joining the tailnet");
    let device = Arc::new(Device::new(settings, auth_key).await?);
    tokio::spawn(follow(
        "what is wrong with the node",
        news::follow_problems(device.clone(), problems),
    ));
    tokio::spawn(follow(
        "how the others reach the node",
        news::follow_paths(device.clone()),
    ));
    match device.is_authorized().await? {
        AuthState::Authorized => {}
        AuthState::NotAuthorized(link) => {
            info!("somebody has to sign in");
            sign_in(link.into());
        }
        AuthState::NeedsApproval => {
            warn!(
                "an admin of the tailnet has to approve this device in Tailscale's admin console"
            );
        }
    }
    // The node has an address only once it has joined, and may have to wait for it even then.
    device.ipv4_addr().await?;
    info!("joined");
    Ok(device)
}

/// Nobody can connect any worse without it.
async fn follow(what: &str, news: impl Future<Output = Result<()>>) {
    if let Err(e) = news.await {
        warn!("nobody hears any more {what}: {e:#}");
    }
}

/// It has done its work, and whoever finds it later could add devices to the tailnet.
fn remove_auth_key(file: &Path) {
    match fs::remove_file(file) {
        Ok(()) => info!("removed the auth key, which is not needed any more"),
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => warn!(
            "remove {}, which is not needed any more: {e}",
            file.display()
        ),
    }
}

/// Whether the node's network stack has ended. All that was open on it fails like this.
fn is_gone(e: &netstack::Error) -> bool {
    let closed = netstack::InternalErrorKind::InternalChannelClosed;
    matches!(e, netstack::Error::Internal(kind) if *kind == closed)
}

/// Opens something on the node's network stack, or on the next one if that ends meanwhile. The node starts only a few, and then
/// ends itself.
async fn open<T, F>(what: impl Fn() -> F) -> Result<T>
where
    F: Future<Output = Result<T, tailscale::Error>>,
{
    const TRIES: usize = 4;
    for _ in 1..TRIES {
        match what().await {
            Ok(opened) => return Ok(opened),
            Err(e) => warn!("trying again on the node's network stack: {e}"),
        }
    }
    Ok(what().await?)
}

impl Tailnet {
    /// Leaves the tailnet for now, and closes the port on the router.
    pub async fn end(&self) {
        // Forced, because the gates still hold the device: a plain shutdown would only drop
        // this reference.
        if self.device.force_shutdown(Some(FAREWELL)).await == ShutdownStatus::TimedOut {
            warn!("the node did not end in time");
        }
    }

    /// Where the others reach this node.
    pub async fn address(&self) -> Result<Ipv4Addr> {
        Ok(self.device.ipv4_addr().await?)
    }

    /// For QUIC, on the configured port.
    pub async fn datagrams(&self) -> Result<TailnetSocket> {
        let address = SocketAddr::from((self.address().await?, self.config.port));
        let device = self.device.clone();
        let bind = move || -> Pin<Box<dyn Future<Output = Result<UdpSocket>> + Send>> {
            let device = device.clone();
            Box::pin(async move { open(|| device.udp_bind(address)).await })
        };
        let socket = bind().await?;
        info!(%address, users = self.allowed_users.len(), "listening");
        let queue = self.config.socket_queue;
        Ok(TailnetSocket::new(
            socket,
            Box::new(bind),
            self.gate(),
            queue,
        ))
    }

    /// TCP connections to `port`, on both of the node's addresses. Those over IPv6 begin once the node has such an address.
    pub async fn connections(&self, port: u16) -> Result<TailnetListener> {
        let device = self.device.clone();
        let listen = move |family| -> Listening {
            let device = device.clone();
            Box::pin(async move {
                let ip: IpAddr = match family {
                    Family::Ipv4 => device.ipv4_addr().await?.into(),
                    Family::Ipv6 => device.ipv6_addr().await?.into(),
                };
                let address = SocketAddr::from((ip, port));
                let listener = open(|| device.tcp_listen(address)).await;
                let listener = listener.with_context(|| address.to_string())?;
                info!(%address, "accepting connections");
                Ok(listener)
            })
        };
        TailnetListener::new(Box::new(listen), self.gate()).await
    }

    fn gate(&self) -> Gate {
        let device = self.device.clone();
        let login_of: LoginOf = Box::new(move |ip| {
            let device = device.clone();
            Box::pin(async move {
                let user = device.user_by_tailnet_ip(ip).await?;
                Ok(user.map(|user| user.login_name))
            })
        });
        Gate::new(login_of, self.allowed_users.clone())
    }

    /// Who is at `ip` now. `None` unless it is somebody who may connect.
    pub async fn visitor(&self, ip: IpAddr) -> Result<Option<Visitor>> {
        let user = self.device.user_by_tailnet_ip(ip).await?;
        let Some(user) = user.filter(|it| is_allowed(&self.allowed_users, &it.login_name)) else {
            return Ok(None);
        };
        let node = self.device.peer_by_tailnet_ip(ip).await;
        let machine = node.ok().flatten().map(|node| node.hostname);
        Ok(Some(Visitor {
            name: describe(Some(&user.login_name), machine.as_deref()),
            login: user.login_name.to_lowercase(),
        }))
    }
}

/// Somebody who may connect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Visitor {
    /// Their login name on the tailnet, in lower case.
    pub login: String,
    /// For people: the login and the name of the machine, as far as Tailscale knows it.
    pub name: String,
}

/// Such as "alice@example.com on alices-macbook".
fn describe(login: Option<&str>, machine: Option<&str>) -> String {
    fn known(name: Option<&str>) -> Option<&str> {
        name.map(str::trim).filter(|name| !name.is_empty())
    }
    match (known(login), known(machine)) {
        (Some(login), Some(machine)) => format!("{login} on {machine}"),
        (Some(name), None) | (None, Some(name)) => name.to_owned(),
        (None, None) => "somebody".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{self, Write},
        sync::Mutex,
    };

    use serde_json::json;
    use tailscale::testing::TestControl;
    use tokio::{sync::mpsc::unbounded_channel, time::timeout};

    use super::*;

    #[test]
    fn the_auth_key_goes_once_it_was_used() {
        let file = std::env::temp_dir().join(format!("tailnet-{}-auth-key", std::process::id()));
        fs::write(&file, "x").unwrap();
        remove_auth_key(&file);
        assert!(!file.exists());
        // As on every later start.
        remove_auth_key(&file);
    }

    pub(crate) fn configured() -> (Config, tailscale::Config) {
        let config: Config = serde_saphyr::from_str(
            "state_file: state/node.json\ntailnet_lock_dir: state/tailnet-lock\nport: 4500\nudp_port: 41642\n\
             udp_buffer_bytes: 1048576\nudp_buffer_datagrams: 1024\nsocket_queue: 64\n",
        )
        .unwrap();
        let identity = Identity {
            name: "mini".into(),
            tags: vec!["tag:server".into()],
            allowed_users: vec!["alice@example.com".into()],
            ssh_host_keys: Vec::new(),
        };
        let mut settings = tailscale::Config::default();
        configure(&mut settings, &config, &identity, false);
        (config, settings)
    }

    #[test]
    fn the_node_is_set_up_as_configured() {
        let (_, settings) = configured();
        assert_eq!(
            settings.tailnet_lock_dir.as_deref(),
            Some(Path::new("state/tailnet-lock"))
        );
        // With one, a device that was removed from the tailnet could still connect for up to a day.
        assert_eq!(settings.kept_netmap_file, None);
        assert_eq!(settings.requested_hostname.as_deref(), Some("mini"));
        // Nobody else's packets come near the network stack.
        let allowed = settings.allowed_users.as_deref().unwrap();
        assert_eq!(allowed, ["alice@example.com"]);

        // What the node really sends, which viewers must understand.
        let node = ts_control::Config::from(&settings);
        let sent = node.format_client_name();
        assert_eq!(proto::announced_port(&sent), Some(4500), "{sent}");
        assert_eq!(node.app_info.state_encrypted, Some(false));
        assert!(!node.app_info.allows_update);
    }

    /// Everything that is logged while the tests run.
    #[derive(Clone, Default)]
    struct Log(Arc<Mutex<Vec<u8>>>);

    impl Write for Log {
        fn write(&mut self, line: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().write(line)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// A real node with a server like Tailscale's, which has much to say about it.
    #[tokio::test]
    async fn a_node_waits_for_its_address_and_says_what_is_wrong() {
        const SOON: Duration = Duration::from_secs(10);
        #[derive(Deserialize)]
        struct Daemon {
            log: String,
        }
        let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/daemon.yaml");
        let Daemon { log: filter } = mux::load(&file).unwrap();
        let log = Log::default();
        let writer = log.clone();
        mux::start_logging_to(&filter, move || writer.clone()).unwrap();

        let control = TestControl::start().await;
        let (config, mut settings) = configured();
        settings.control_server_url = control.url.clone();
        settings.udp_port = 0;
        settings.tailnet_lock_dir = None;
        let key = tailscale::keys::NodeState::from(&settings.key_state)
            .node_keys
            .public;
        let (send, mut problems) = unbounded_channel();
        let mut node = tokio::spawn(async move {
            let problems = move |it| send.send(it).unwrap();
            enter(&settings, None, |_| {}, problems).await
        });
        let connected = control.wait_for(|requests| requests.streams == 1);
        timeout(SOON, connected).await.unwrap();

        // What the server hears of us, when the node registers and later. Viewers find the port in it.
        for sent in [control.registered_host_info(), control.host_info()] {
            let version = env!("CARGO_PKG_VERSION");
            assert_eq!(sent["IPNVersion"], format!("porthole-{version}"));
            let app = sent["App"].as_str().unwrap();
            assert!(app.contains(&proto::announcement(version, 4500)), "{app}");
            assert_eq!(proto::announced_port(app), Some(4500), "{app}");
        }

        let netmap = |addresses: &[&str]| {
            json!({
                "ID": 1,
                "StableID": "n1",
                "Name": "mini.example.ts.net.",
                "User": 1,
                "Cap": 152,
                "Key": key,
                "Addresses": addresses,
                "AllowedIPs": addresses,
            })
        };
        control.send(&json!({
            "Node": netmap(&[]),
            "Peers": [],
            "DisplayMessages": {"os": {
                "Title": "The OS\nchanged",
                "Text": "Approve it.\nWARN forged",
                "Severity": "high",
                "PrimaryAction": {"URL": "https://example.com/a", "Label": "Look"},
            }},
        }));
        let no_address = "No IPv4 address";
        let mut heard = async || timeout(SOON, problems.recv()).await.unwrap().unwrap();
        let said = Problem {
            title: "The OS changed".into(),
            text: "Approve it. WARN forged".into(),
            link: Some("https://example.com/a".into()),
        };
        let first = heard().await;
        assert_eq!(first[0].title, no_address);
        assert_eq!(first[1..], [said]);
        // IPv6 alone is not enough.
        control.send(&json!({
            "Node": netmap(&["fd7a:115c:a1e0::1/128"]),
            "DisplayMessages": {"os": null},
        }));
        let second = heard().await;
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].title, no_address);
        assert!(!node.is_finished());

        control.send(&json!({"Node": netmap(&["100.64.0.1/32"])}));
        assert_eq!(heard().await, []);
        let device = timeout(SOON, &mut node).await.unwrap().unwrap().unwrap();
        let tailnet = Tailnet {
            device,
            config,
            allowed_users: Vec::new(),
        };
        assert_eq!(
            tailnet.address().await.unwrap(),
            Ipv4Addr::new(100, 64, 0, 1)
        );
        // The node has no IPv6 address any more, and IPv4 must not wait for one.
        let listener = timeout(SOON, tailnet.connections(22)).await;
        let mut listener = listener.unwrap().unwrap();
        let nobody = timeout(Duration::from_millis(100), listener.accept()).await;
        assert!(nobody.is_err());
        tailnet.end().await;

        // As the node logs a path. It may be one through a peer relay, so ours says it.
        info!(target: "ts_runtime::path", peer = "a", rtt = 1, "direct path");
        info!(target: "ts_runtime::path", peer = "a", region = "nyc", "through DERP");
        let log = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
        assert!(!log.contains("direct path"), "{log}");
        assert!(log.contains("through DERP"), "{log}");
        assert!(
            log.contains("The OS changed: Approve it. WARN forged"),
            "{log}"
        );
        assert!(!log.contains("control reports a problem"), "{log}");
        assert!(!log.contains("\nWARN forged"), "{log}");
        // The rest of what the node says about its server is still there.
        assert!(
            log.contains("control sent this node without addresses"),
            "{log}"
        );
    }

    #[test]
    fn a_visitor_is_described_with_what_is_known() {
        let login = Some("alice@example.com");
        let machine = Some("alices-macbook");
        assert_eq!(
            describe(login, machine),
            "alice@example.com on alices-macbook"
        );
        assert_eq!(describe(login, None), "alice@example.com");
        assert_eq!(describe(None, machine), "alices-macbook");
        assert_eq!(describe(Some(" "), Some("")), "somebody");
        assert_eq!(describe(None, None), "somebody");
    }
}
