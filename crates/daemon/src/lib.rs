//! `rdd`, the service that viewers connect to.
//!
//! It owns the Tailscale node, the allowlist and the encryption. It never touches the screen: the agent in the user's
//! login session does that and talks to the daemon over a Unix socket.

mod agent;
mod devices;
mod guest;
mod ssh;
mod viewer;

use std::{
    convert::Infallible,
    net::{Ipv4Addr, SocketAddr},
    panic,
    path::{Path, PathBuf},
    process,
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use host::{Choices, Phase, Status};
use mux::{Keys, Side, Transport};
use quinn::{Endpoint, EndpointConfig, TokioRuntime};
use serde::Deserialize;
use tailnet::{Identity, Tailnet};
use tokio::{
    signal::unix::{SignalKind, signal},
    time::sleep,
};
use tracing::{error, info};

use crate::{devices::Devices, viewer::Visits};
// For the benchmark.
pub use crate::viewer::{Seen, WhoIs};

/// After something has failed that SSH does not need.
const RETRY: Duration = Duration::from_secs(10);

const USAGE: &str = "usage: rdd run CONFIG.yaml | rdd code CONFIG.yaml | rdd new-code CONFIG.yaml | rdd check CHOICES.yaml";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    /// How much to log.
    log: String,
    /// Who may connect, and how.
    choices: PathBuf,
    /// For the app on this Mac.
    status: PathBuf,
    tailnet: tailnet::Config,
    /// Holds host.key and host.pem, which rdd makes itself.
    keys: PathBuf,
    devices: devices::Config,
    transport: Transport,
    agent: agent::Config,
    /// Used only if the user wants SSH.
    ssh: ssh::Config,
    /// Lock the screen when the viewer has been gone for this long.
    lock_after_seconds: u16,
}

/// Runs the program.
pub fn main() -> Result<()> {
    mux::hurry();
    mux::runtime()?.block_on(obey())
}

async fn obey() -> Result<()> {
    let mut arguments = std::env::args().skip(1);
    let command = arguments.next().context(USAGE)?;
    let path = PathBuf::from(arguments.next().context(USAGE)?);
    match command.as_str() {
        "run" => run(mux::load(&path)?).await,
        "check" => Choices::load(&path).map(drop),
        // For comparing it with what a new device shows.
        "code" => {
            let config: Config = mux::load(&path)?;
            let keys = Keys::open(&config.keys, Side::Host)?;
            println!("{}", keys.identity().code());
            Ok(())
        }
        // For one new device. Run it as the service's user, who has to read the code.
        "new-code" => {
            let config: Config = mux::load(&path)?;
            let (code, minutes) = config.devices.new_code()?;
            println!("{code}");
            eprintln!("Enter this code on the new device. It works once, for {minutes} minutes.");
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

/// SSH is the way in when something else is broken, for example after an update of macOS. So as much as possible may fail
/// without stopping it.
async fn run(config: Config) -> Result<()> {
    mux::start_logging(&config.log)?;
    end_with_any_panic();
    let choices = Choices::load(&config.choices)?;
    let code = attempt("this Mac's key", Keys::open(&config.keys, Side::Host));
    let code = code.map_or_else(String::new, |keys| keys.identity().code());
    info!(code, "this Mac");
    let status = |phase| save_status(&config.status, &code, phase, None);
    status(Phase::Joining);
    let host_keys = || attempt("the keys of macOS's sshd", ssh::host_keys(&config.ssh));
    let identity = Identity {
        name: choices.name,
        tags: choices.tags,
        allowed_users: choices.users,
        ssh_host_keys: choices.ssh.then(host_keys).flatten().unwrap_or_default(),
    };
    let sign_in = |link| status(Phase::SignIn(link));
    let tailnet =
        Arc::new(tailnet::join(&config.tailnet, identity, choices.port_mapping, sign_in).await?);
    let address = tailnet.address().await?;
    status(Phase::Ready(address));
    let screen = async {
        loop {
            let visits = visits(&config, &code, address, &tailnet);
            let Err(e) = serve_screen(&config, &tailnet, visits).await;
            if !choices.ssh {
                return Err::<(), _>(e);
            }
            error!("nobody can see the screen: {e:#}");
            sleep(RETRY).await;
        }
    };
    let ssh = async {
        if !choices.ssh {
            return std::future::pending().await;
        }
        let connections = tailnet.connections(config.ssh.port).await?;
        ssh::serve(&config.ssh, connections).await
    };
    // Both go on forever. Whatever ends one of them ends the program, and launchd starts it again.
    let service = async {
        tokio::select! {
            result = screen => result,
            result = ssh => result,
        }
    };
    until_ended(service, tailnet.end()).await
}

/// Runs the service until it fails or launchd ends it, and `end` afterwards. launchd does so for an update, for other choices,
/// when somebody turns the service off, and when the Mac shuts down.
async fn until_ended(
    service: impl Future<Output = Result<()>>,
    end: impl Future<Output = ()>,
) -> Result<()> {
    let mut asked = signal(SignalKind::terminate())?;
    let result = tokio::select! {
        result = service => result,
        _ = asked.recv() => {
            info!("ending");
            Ok(())
        }
    };
    end.await;
    result
}

/// For the app on this Mac.
fn save_status(file: &Path, code: &str, phase: Phase, visitor: Option<&str>) {
    let status = Status {
        code: code.to_owned(),
        phase,
        visitor: visitor.map(str::to_owned),
    };
    attempt("the status for Porthole's settings", status.save(file));
}

/// Tells the agent and the app who is connected.
fn visits(config: &Config, code: &str, address: Ipv4Addr, tailnet: &Arc<Tailnet>) -> Visits {
    let tailnet = tailnet.clone();
    let (file, code) = (config.status.clone(), code.to_owned());
    Visits {
        who: Box::new(move |ip| {
            let tailnet = tailnet.clone();
            Box::pin(async move { tailnet.visitor(ip).await })
        }),
        seen: Box::new(move |visitor| save_status(&file, &code, Phase::Ready(address), visitor)),
    }
}

/// Reports an error in something that the service can do without.
fn attempt<T>(what: &str, result: Result<T>) -> Option<T> {
    result.inspect_err(|e| error!("{what}: {e:#}")).ok()
}

/// Returns only if something fails.
async fn serve_screen(config: &Config, tailnet: &Tailnet, visits: Visits) -> Result<Infallible> {
    let keys = Keys::open(&config.keys, Side::Host)?;
    let devices = Devices::load(config.devices.clone())?;
    let key = keys.identity();
    let server = mux::host_config(keys, &config.transport)?;
    let agents = agent::listen(&config.agent)?;
    let endpoint = Endpoint::new_with_abstract_socket(
        EndpointConfig::default(),
        Some(server),
        Arc::new(tailnet.datagrams().await?),
        Arc::new(TokioRuntime),
    )?;
    viewer::serve(
        (endpoint, key),
        agents,
        devices,
        config.lock_after_seconds,
        visits,
    )
    .await
}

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
        Box::pin(async { Ok(Some(tailnet::Visitor { login, name })) })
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

#[cfg(test)]
mod tests {
    use std::{
        cell::Cell,
        io::{BufRead, BufReader},
        path::Path,
    };

    use super::*;

    #[test]
    fn the_example_config_loads() {
        let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config");
        let config: Config = mux::load(&folder.join("daemon.yaml")).unwrap();
        Choices::load(&folder.join(config.choices)).unwrap();
    }

    /// Runs one of the tests below in a process of its own.
    fn own_process(test: &str) -> process::Command {
        let mut command = process::Command::new(std::env::current_exe().unwrap());
        command.args(["--ignored", "--exact", "--nocapture", test]);
        command
    }

    #[test]
    fn a_crash_in_any_task_ends_the_program() {
        let status = own_process("tests::crashes_in_a_task").status().unwrap();
        assert_eq!(status.code(), Some(1));
    }

    #[test]
    fn launchd_ends_the_program_in_an_orderly_way() {
        let mut command = own_process("tests::runs_until_launchd_ends_it");
        let mut program = command.stdout(process::Stdio::piped()).spawn().unwrap();
        let mut lines = BufReader::new(program.stdout.take().unwrap()).lines();
        let mut wait_for = |wanted: &str| lines.any(|line| line.unwrap().contains(wanted));
        assert!(wait_for("running"));
        let pid = program.id().to_string();
        let kill = process::Command::new("/bin/kill").arg(&pid).status();
        assert!(kill.unwrap().success());
        assert!(wait_for("cleaned up"));
        assert!(program.wait().unwrap().success());
    }

    #[tokio::test]
    async fn the_program_also_cleans_up_after_an_error() {
        let is_clean = Cell::new(false);
        let service = async { bail!("on purpose") };
        let result = until_ended(service, async { is_clean.set(true) }).await;
        assert!(result.is_err() && is_clean.get());
    }

    #[tokio::test]
    #[ignore = "waits for a signal, and is started by the test above"]
    async fn runs_until_launchd_ends_it() {
        let service = async {
            println!("running");
            std::future::pending().await
        };
        let end = async {
            sleep(Duration::from_millis(100)).await;
            println!("cleaned up");
        };
        until_ended(service, end).await.unwrap();
    }

    #[tokio::test]
    #[ignore = "ends the whole program, and is started by the test above"]
    async fn crashes_in_a_task() {
        end_with_any_panic();
        let _ = tokio::spawn(async { panic!("on purpose") }).await;
    }
}
