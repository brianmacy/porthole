//! Our own Tailscale node, which hears only users on the allowlist. See ADR 0003.

mod gate;
mod listener;
mod socket;

use std::{
    fs::{self, Permissions},
    io::ErrorKind,
    net::SocketAddr,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    sync::Arc,
};

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use tailscale::{AuthState, Device};
use tracing::info;

use crate::gate::Gate;
pub use crate::{listener::TailnetListener, socket::TailnetSocket};

/// How to join the tailnet and whom to answer.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Needed only to join for the first time.
    auth_key_file: Option<PathBuf>,
    /// The node's own keys. Keep it private.
    state_file: PathBuf,
    /// Tailscale login names. Everyone else is ignored.
    allowed_users: Vec<String>,
    hostname: String,
    tags: Vec<String>,
    port: u16,
    udp_buffer_bytes: usize,
    udp_buffer_datagrams: usize,
    /// Datagrams waiting between QUIC and the node.
    socket_queue: usize,
}

/// Our node on the tailnet.
pub struct Tailnet {
    device: Arc<Device>,
    config: Config,
}

/// Joins the tailnet. Announces `ssh_host_keys`, so that `tailscale ssh` can check them.
pub async fn join(config: Config, ssh_host_keys: Vec<String>) -> Result<Tailnet> {
    let auth_key = match &config.auth_key_file {
        None => None,
        Some(file) => match fs::read_to_string(file) {
            Ok(key) => Some(key.trim().to_owned()),
            Err(e) if e.kind() == ErrorKind::NotFound => None,
            Err(e) => return Err(e).with_context(|| file.display().to_string()),
        },
    };
    let mut settings = tailscale::Config::default_with_key_file(&config.state_file).await?;
    // tailscale-rs creates it readable by everyone.
    fs::set_permissions(&config.state_file, Permissions::from_mode(0o600))?;
    // Every device on the tailnet sees this, so viewers can find hosts without any setup.
    let version = env!("CARGO_PKG_VERSION");
    settings.client_name = Some(format!("porthole/{version} port/{}", config.port));
    settings.ssh_host_keys = ssh_host_keys;
    settings.requested_hostname = Some(config.hostname.clone());
    settings.requested_tags = config.tags.clone();
    settings.udp_buffer_size = config.udp_buffer_bytes;
    settings.udp_message_count = config.udp_buffer_datagrams;

    info!(auth_key = auth_key.is_some(), "joining the tailnet");
    let device = Arc::new(Device::new(&settings, auth_key).await?);
    if let AuthState::NotAuthorized(_) = device.is_authorized().await? {
        bail!("not authorized: the auth key is missing, used up or expired");
    }
    Ok(Tailnet { device, config })
}

impl Tailnet {
    /// For QUIC, on the configured port.
    pub async fn datagrams(&self) -> Result<TailnetSocket> {
        let address = SocketAddr::from((self.device.ipv4_addr().await?, self.config.port));
        let socket = self.device.udp_bind(address).await?;
        info!(%address, users = self.config.allowed_users.len(), "listening");
        let queue = self.config.socket_queue;
        Ok(TailnetSocket::new(socket, self.gate(), queue))
    }

    /// TCP connections to `port`.
    pub async fn connections(&self, port: u16) -> Result<TailnetListener> {
        let address = SocketAddr::from((self.device.ipv4_addr().await?, port));
        let listener = self.device.tcp_listen(address).await?;
        info!(%address, "accepting connections");
        Ok(TailnetListener::new(listener, self.gate()))
    }

    fn gate(&self) -> Gate {
        Gate::new(self.device.clone(), self.config.allowed_users.clone())
    }
}
