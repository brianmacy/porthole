//! Our own Tailscale node, which hears only users on the allowlist. See ADR 0003.

mod gate;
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
pub use crate::socket::TailnetSocket;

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

/// Joins the tailnet and listens on the configured port.
pub async fn join(config: Config) -> Result<TailnetSocket> {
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
    settings.requested_hostname = Some(config.hostname);
    settings.requested_tags = config.tags;
    settings.udp_buffer_size = config.udp_buffer_bytes;
    settings.udp_message_count = config.udp_buffer_datagrams;

    info!(auth_key = auth_key.is_some(), "joining the tailnet");
    let device = Arc::new(Device::new(&settings, auth_key).await?);
    if let AuthState::NotAuthorized(_) = device.is_authorized().await? {
        bail!("not authorized: the auth key is missing, used up or expired");
    }
    let address = SocketAddr::from((device.ipv4_addr().await?, config.port));
    let socket = device.udp_bind(address).await?;
    info!(%address, users = config.allowed_users.len(), "listening");
    let gate = Gate::new(device, config.allowed_users);
    Ok(TailnetSocket::new(socket, gate, config.socket_queue))
}
