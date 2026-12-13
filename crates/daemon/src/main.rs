//! `rdd`, the service that viewers connect to.
//!
//! It owns the Tailscale node, the allowlist and the encryption. It never touches the screen: the agent in the user's
//! login session does that and talks to the daemon over a Unix socket.

mod agent;
mod guest;
mod viewer;

use std::{path::PathBuf, sync::Arc};

use anyhow::{Context, Result, bail};
use mux::{Keys, Side, Transport};
use quinn::{Endpoint, EndpointConfig, TokioRuntime};
use serde::Deserialize;

const USAGE: &str = "usage: rdd run CONFIG.yaml | rdd keys FOLDER";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    /// How much to log.
    log: String,
    tailnet: tailnet::Config,
    /// Holds host.key, host.pem and viewer.pem.
    keys: PathBuf,
    transport: Transport,
    agent: agent::Config,
    /// Lock the screen when the viewer has been gone for this long.
    lock_after_seconds: u16,
}

#[tokio::main]
async fn main() -> Result<()> {
    let mut arguments = std::env::args().skip(1);
    let command = arguments.next().context(USAGE)?;
    let path = PathBuf::from(arguments.next().context(USAGE)?);
    match command.as_str() {
        "run" => run(mux::load(&path)?).await,
        "keys" => mux::generate(&path, Side::Host),
        _ => bail!(USAGE),
    }
}

async fn run(config: Config) -> Result<()> {
    mux::start_logging(&config.log)?;
    let server = mux::host_config(Keys::load(&config.keys, Side::Host)?, &config.transport)?;
    let agents = agent::listen(&config.agent)?;
    let socket = tailnet::join(config.tailnet).await?;
    let endpoint = Endpoint::new_with_abstract_socket(
        EndpointConfig::default(),
        Some(server),
        Arc::new(socket),
        Arc::new(TokioRuntime),
    )?;
    viewer::serve(endpoint, agents, config.lock_after_seconds).await
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    #[test]
    fn the_example_config_loads() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/daemon.yaml");
        mux::load::<Config>(&path).unwrap();
    }
}
