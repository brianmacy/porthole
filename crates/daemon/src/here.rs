//! The service without a tailnet, for the benchmark. Not in the program that is released.

use std::{
    net::{Ipv4Addr, SocketAddr},
    path::Path,
};

use anyhow::Result;
use mux::{Keys, Side, Transport};
use quinn::Endpoint;
use tailnet::Visitor;

use crate::{
    Config, agent,
    devices::Devices,
    viewer::{self, Seen, Visits, WhoIs},
};

/// Serves the viewer whose key is in `folder` on this Mac's own network, without a tailnet, for the benchmark. Everything that
/// is kept goes into `folder` too, where the agent finds `agent.sock`. Returns the address, and the settings that the viewer
/// needs.
pub fn serve_here(folder: &Path, settings: &Path) -> Result<(SocketAddr, Transport)> {
    let mut config: Config = mux::load(settings)?;
    config.agent.socket = folder.join("agent.sock");
    config.agent.log_socket = folder.join("agent-log.sock");
    config.agent.log = folder.join("agent.log");
    // Belongs to whoever runs this, like the agent.
    config.agent.console = folder.to_owned();
    let keys = Keys::open(folder, Side::Host)?;
    let key = keys.identity();
    let devices = Devices::load(config.devices.within(folder))?;
    let (login, name) = ("alice@example.com", "alice@example.com on alices-macbook");
    let viewer = Keys::open(folder, Side::Viewer)?.identity();
    devices.pair(viewer, login, Ipv4Addr::LOCALHOST.into())?;
    let agents = agent::listen(&config.agent)?;
    let server = mux::host_config(keys, &config.transport)?;
    let endpoint = Endpoint::server(server, (Ipv4Addr::LOCALHOST, 0).into())?;
    let address = endpoint.local_addr()?;
    let who: WhoIs = Box::new(move |_| {
        let (login, name) = (login.to_owned(), name.to_owned());
        Box::pin(async { Ok(Some(Visitor { login, name })) })
    });
    let seen: Seen = Box::new(|_| {});
    let lock_after = config.lock_after_seconds;
    tokio::spawn(viewer::serve(
        (endpoint, key),
        agents,
        devices,
        lock_after,
        Visits { who, seen },
    ));
    Ok((address, config.transport))
}
