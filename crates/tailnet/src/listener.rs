//! TCP connections to our Tailscale node.

use std::net::SocketAddr;

use anyhow::Result;
use tailscale::netstack::{TcpListener, TcpStream};

use crate::gate::Gate;

/// Accepts connections from allowed users only.
pub struct TailnetListener {
    listener: TcpListener,
    gate: Gate,
}

impl TailnetListener {
    pub(crate) fn new(listener: TcpListener, gate: Gate) -> Self {
        Self { listener, gate }
    }

    /// Waits for the next connection. Closes those from anybody else.
    pub async fn accept(&mut self) -> Result<(TcpStream, SocketAddr)> {
        loop {
            let stream = self.listener.accept().await?;
            let from = stream.remote_addr();
            if self.gate.look_up(from.ip()).await {
                return Ok((stream, from));
            }
        }
    }
}
