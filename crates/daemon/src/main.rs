//! `rdd`, the service that viewers connect to.
//!
//! It owns the Tailscale node, the allowlist and the encryption. It never touches the screen: the agent in the user's
//! login session does that and talks to the daemon over a Unix socket.

mod agent;
mod devices;
mod guest;
mod ssh;
mod viewer;

use std::{panic, path::PathBuf, process, sync::Arc};

use anyhow::{Context, Result, bail};
use mux::{Keys, Side, Transport};
use quinn::{Endpoint, EndpointConfig, TokioRuntime};
use serde::Deserialize;
use tracing::info;

use crate::devices::Devices;

const USAGE: &str = "usage: rdd run CONFIG.yaml | rdd code CONFIG.yaml";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    /// How much to log.
    log: String,
    tailnet: tailnet::Config,
    /// Holds host.key and host.pem, which rdd makes itself.
    keys: PathBuf,
    devices: devices::Config,
    transport: Transport,
    agent: agent::Config,
    /// Without it, there is no SSH.
    ssh: Option<ssh::Config>,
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
        // For comparing it with what a new device shows.
        "code" => {
            let config: Config = mux::load(&path)?;
            let keys = Keys::open(&config.keys, Side::Host)?;
            println!("{}", keys.identity().code());
            Ok(())
        }
        _ => bail!(USAGE),
    }
}

/// The Tailscale node runs in tasks of its own. If one of them fails, the others go on without it, and nobody can connect
/// any more. Ending the program is better, because launchd starts it again.
fn end_with_any_panic() {
    let report = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        report(info);
        process::exit(1);
    }));
}

async fn run(config: Config) -> Result<()> {
    mux::start_logging(&config.log)?;
    end_with_any_panic();
    let keys = Keys::open(&config.keys, Side::Host)?;
    info!(code = keys.identity().code(), "this Mac");
    let devices = Devices::load(config.devices)?;
    let server = mux::host_config(keys, &config.transport)?;
    let agents = agent::listen(&config.agent)?;
    let ssh_host_keys = config.ssh.as_ref().map_or(Ok(Vec::new()), ssh::host_keys)?;
    let tailnet = tailnet::join(config.tailnet, ssh_host_keys).await?;
    let endpoint = Endpoint::new_with_abstract_socket(
        EndpointConfig::default(),
        Some(server),
        Arc::new(tailnet.datagrams().await?),
        Arc::new(TokioRuntime),
    )?;
    let viewers = viewer::serve(endpoint, agents, devices, config.lock_after_seconds);
    let Some(ssh) = config.ssh else {
        return viewers.await;
    };
    let connections = tailnet.connections(ssh.port).await?;
    // Both go on forever. Whatever ends one of them ends the program, and launchd starts it again.
    tokio::select! {
        result = viewers => result,
        result = ssh::serve(ssh, connections) => result,
    }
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
    #[test]
    fn a_crash_in_any_task_ends_the_program() {
        // Runs the next test in a process of its own.
        let status = process::Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "tests::crashes_in_a_task"])
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(1));
    }

    #[tokio::test]
    #[ignore = "ends the whole program, and is started by the test above"]
    async fn crashes_in_a_task() {
        end_with_any_panic();
        let _ = tokio::spawn(async { panic!("on purpose") }).await;
    }
}
