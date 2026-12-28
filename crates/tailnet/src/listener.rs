//! TCP connections to our Tailscale node.

use std::{future::pending, net::SocketAddr, pin::Pin};

use anyhow::Result;
use tailscale::netstack::{TcpListener, TcpStream};
use tracing::warn;

use crate::gate::Gate;

/// Accepts connections from allowed users only, on the node's IPv4 address and, once it has one, its IPv6 address. A Mac that
/// looks up the node's name gets both, and may try IPv6 first.
pub struct TailnetListener {
    ipv4: TcpListener,
    ipv6: Ipv6,
    gate: Gate,
}

/// Listens, or tells why not.
pub(crate) type Listening = Pin<Box<dyn Future<Output = Result<TcpListener>> + Send>>;

/// The node may never have such an address, and IPv4 does not wait for it.
enum Ipv6 {
    Waiting(Listening),
    Listening(TcpListener),
    Failed,
}

impl Ipv6 {
    /// Like the listener's own, but waits forever without one. Loses nothing if it is dropped.
    async fn accept(&mut self) -> Result<TcpStream> {
        if let Self::Waiting(listening) = self {
            *self = match listening.await {
                Ok(listener) => Self::Listening(listener),
                Err(e) => {
                    warn!("only IPv4: {e:#}");
                    Self::Failed
                }
            };
        }
        match self {
            Self::Listening(listener) => Ok(listener.accept().await?),
            _ => pending().await,
        }
    }
}

impl TailnetListener {
    pub(crate) fn new(ipv4: TcpListener, ipv6: Listening, gate: Gate) -> Self {
        let ipv6 = Ipv6::Waiting(ipv6);
        Self { ipv4, ipv6, gate }
    }

    /// Waits for the next connection. Closes those from anybody else.
    pub async fn accept(&mut self) -> Result<(TcpStream, SocketAddr)> {
        loop {
            let stream = tokio::select! {
                stream = self.ipv4.accept() => stream?,
                stream = self.ipv6.accept() => stream?,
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
