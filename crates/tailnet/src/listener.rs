//! TCP connections to our Tailscale node.

use std::net::SocketAddr;

use anyhow::Result;
use tailscale::netstack::{TcpListener, TcpStream};
use tracing::warn;

use crate::gate::Gate;

/// Accepts connections from allowed users only, on the node's IPv4 address and, if it has one, its IPv6 address. A Mac that
/// looks up the node's name gets both, and may try IPv6 first.
pub struct TailnetListener {
    ipv4: TcpListener,
    ipv6: Option<TcpListener>,
    gate: Gate,
}

impl TailnetListener {
    pub(crate) fn new(ipv4: TcpListener, ipv6: Option<TcpListener>, gate: Gate) -> Self {
        Self { ipv4, ipv6, gate }
    }

    /// Waits for the next connection. Closes those from anybody else.
    pub async fn accept(&mut self) -> Result<(TcpStream, SocketAddr)> {
        loop {
            let stream = match &self.ipv6 {
                Some(ipv6) => tokio::select! {
                    stream = self.ipv4.accept() => stream?,
                    stream = ipv6.accept() => stream?,
                },
                None => self.ipv4.accept().await?,
            };
            let from = stream.remote_addr();
            if self.gate.look_up(from.ip()).await {
                return Ok((stream, from));
            }
            // The gate says why, but only when that changes.
            warn!(%from, "refused a connection");
        }
    }
}
