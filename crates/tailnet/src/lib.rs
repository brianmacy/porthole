//! Our own Tailscale node, which hears only users on the allowlist. See ADR 0003.

mod gate;
mod listener;
mod socket;

use std::{
    fs,
    io::ErrorKind,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result};
use serde::Deserialize;
use tailscale::{AppInfo, AuthState, Device, ShutdownStatus};
use tracing::{info, warn};

use crate::gate::{Gate, LoginOf, is_allowed};
pub use crate::{listener::TailnetListener, socket::TailnetSocket};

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
        version: None, // `client_name` has it.
        package: None,
        allows_update: false,
        state_encrypted: Some(false),
    };
    settings.ssh_host_keys.clone_from(&identity.ssh_host_keys);
    settings.requested_hostname = Some(identity.name.clone());
    settings.requested_tags.clone_from(&identity.tags);
    settings.udp_port = config.udp_port;
    settings.port_mapping = port_mapping;
    settings.udp_buffer_size = config.udp_buffer_bytes;
    settings.udp_message_count = config.udp_buffer_datagrams;
    settings.tailnet_lock_dir = Some(config.tailnet_lock_dir.clone());
}

/// Joins the tailnet. With `port_mapping`, the node asks the router for a port through which others reach it directly.
///
/// If somebody has to sign in first, `sign_in` gets the link that they have to open, and this waits until they have done it.
pub async fn join(
    config: &Config,
    identity: Identity,
    port_mapping: bool,
    sign_in: impl FnOnce(String),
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

    info!(auth_key = auth_key.is_some(), "joining the tailnet");
    let device = Arc::new(Device::new(&settings, auth_key).await?);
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
    // The node has an address only once it has joined.
    device.ipv4_addr().await?;
    info!("joined");
    if let Some(file) = config.auth_key_file.as_deref() {
        remove_auth_key(file);
    }
    Ok(Tailnet {
        device,
        config: config.clone(),
        allowed_users: identity.allowed_users,
    })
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
        let socket = self.device.udp_bind(address).await?;
        info!(%address, users = self.allowed_users.len(), "listening");
        let queue = self.config.socket_queue;
        Ok(TailnetSocket::new(socket, self.gate(), queue))
    }

    /// TCP connections to `port`, on both of the node's addresses. Without IPv6 there are only those over IPv4.
    pub async fn connections(&self, port: u16) -> Result<TailnetListener> {
        let address = SocketAddr::from((self.address().await?, port));
        let ipv4 = self.device.tcp_listen(address).await?;
        info!(%address, "accepting connections");
        let ipv6 = match self.device.ipv6_addr().await {
            Ok(ip) => {
                let address = SocketAddr::from((ip, port));
                let listener = self.device.tcp_listen(address).await;
                match listener {
                    Ok(listener) => {
                        info!(%address, "accepting connections");
                        Some(listener)
                    }
                    Err(e) => {
                        warn!(%address, "only IPv4: {e}");
                        None
                    }
                }
            }
            Err(e) => {
                warn!("only IPv4, the node has no IPv6 address: {e}");
                None
            }
        };
        Ok(TailnetListener::new(ipv4, ipv6, self.gate()))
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

    #[test]
    fn the_node_is_set_up_as_configured() {
        let config: Config = serde_saphyr::from_str(
            "state_file: state/node.json\ntailnet_lock_dir: state/tailnet-lock\nport: 4500\nudp_port: 41642\n\
             udp_buffer_bytes: 1048576\nudp_buffer_datagrams: 1024\nsocket_queue: 64\n",
        )
        .unwrap();
        let identity = Identity {
            name: "mini".into(),
            tags: vec!["tag:server".into()],
            allowed_users: Vec::new(),
            ssh_host_keys: Vec::new(),
        };
        let mut settings = tailscale::Config::default();
        configure(&mut settings, &config, &identity, false);
        assert_eq!(
            settings.tailnet_lock_dir.as_deref(),
            Some(Path::new("state/tailnet-lock"))
        );
        assert_eq!(settings.requested_hostname.as_deref(), Some("mini"));

        // What the node really sends, which viewers must understand.
        let node = ts_control::Config::from(&settings);
        let sent = node.format_client_name();
        assert_eq!(proto::announced_port(&sent), Some(4500), "{sent}");
        assert_eq!(node.app_info.state_encrypted, Some(false));
        assert!(!node.app_info.allows_update);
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
