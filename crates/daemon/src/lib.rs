//! `rdd`, the service that viewers connect to.
//!
//! It owns the Tailscale node, the allowlist and the encryption. It never touches the screen: the agent in the user's
//! login session does that and talks to the daemon over a Unix socket.

mod agent;
mod devices;
mod guest;
#[cfg(feature = "serve-here")]
mod here;
mod ssh;
mod viewer;
mod waiting;

use std::{
    convert::Infallible,
    panic,
    path::{Path, PathBuf},
    process,
    sync::{Arc, Mutex, PoisonError},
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

#[cfg(feature = "serve-here")]
pub use crate::here::serve_here;
use crate::{devices::Devices, viewer::Visits};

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
    // package/check-serve-here.sh looks for this text.
    if cfg!(feature = "serve-here") {
        bail!("built with serve-here, which is only for the benchmark");
    }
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
/// any more. Ending the program is better, because launchd starts it again. Only the node's network stack is started again by the node
/// itself, a few times, so that a visitor stays connected.
fn end_with_any_panic() {
    let report = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        report(info);
        if !tailnet::node_survives_panic() {
            process::exit(1);
        }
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
    let report = Arc::new(Report::new(&config.status, &code));
    let host_keys = || attempt("the keys of macOS's sshd", ssh::host_keys(&config.ssh));
    let identity = Identity {
        name: choices.name,
        tags: choices.tags,
        allowed_users: choices.users,
        ssh_host_keys: choices.ssh.then(host_keys).flatten().unwrap_or_default(),
    };
    let sign_in = |link| report.change(|status| status.phase = Phase::SignIn(link));
    let wrong = report.clone();
    let problems = move |problems| wrong.change(|status| status.problems = problems);
    let (settings, port_mapping) = (&config.tailnet, choices.port_mapping);
    let tailnet = tailnet::join(settings, identity, port_mapping, sign_in, problems).await?;
    let tailnet = Arc::new(tailnet);
    let address = tailnet.address().await?;
    report.change(|status| status.phase = Phase::Ready(address));
    let screen = async {
        loop {
            let visits = visits(&report, &tailnet);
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

/// How the service is doing, for the app on this Mac.
struct Report {
    file: PathBuf,
    status: Mutex<Status>,
}

impl Report {
    fn new(file: &Path, code: &str) -> Self {
        let report = Self {
            file: file.to_owned(),
            status: Mutex::new(Status {
                code: code.to_owned(),
                phase: Phase::Joining,
                visitor: None,
                problems: Vec::new(),
            }),
        };
        report.change(|_| {});
        report
    }

    /// Changes a part of it, and saves all of it.
    fn change(&self, change: impl FnOnce(&mut Status)) {
        let mut status = self.status.lock().unwrap_or_else(PoisonError::into_inner);
        change(&mut status);
        attempt(
            "the status for Porthole's settings",
            status.save(&self.file),
        );
    }
}

/// Tells the agent and the app who is connected.
fn visits(report: &Arc<Report>, tailnet: &Arc<Tailnet>) -> Visits {
    let (report, tailnet) = (report.clone(), tailnet.clone());
    Visits {
        who: Box::new(move |ip| {
            let tailnet = tailnet.clone();
            Box::pin(async move { tailnet.visitor(ip).await })
        }),
        seen: Box::new(move |visitor| {
            report.change(|status| status.visitor = visitor.map(str::to_owned));
        }),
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

#[cfg(test)]
mod tests {
    use std::{
        cell::Cell,
        fmt::Debug,
        io::{BufRead, BufReader},
        path::Path,
    };

    use tailscale::{Device, testing::TestControl};
    use tokio::time::timeout;
    use tracing::{
        Event, Metadata, Subscriber,
        field::{Field, Visit},
        span,
    };

    use super::*;

    #[test]
    fn the_example_config_loads() {
        let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config");
        let config: Config = mux::load(&folder.join("daemon.yaml")).unwrap();
        Choices::load(&folder.join(config.choices)).unwrap();

        // Or it would refuse its own agent.
        let numbers = |version: &str| -> Vec<u32> {
            let numbers = version.split('.').map(str::parse);
            numbers.collect::<Result<_, _>>().unwrap()
        };
        assert!(numbers(&config.agent.oldest) <= numbers(env!("CARGO_PKG_VERSION")));

        // An idle client is heard only when it answers sshd, and a lost question is asked again.
        let plist = std::fs::read_to_string(folder.join("../package/ssh.plist")).unwrap();
        let (_, asks) = plist.split_once("ClientAliveInterval=").unwrap();
        let (asks, _) = asks.split_once('<').unwrap();
        let asks: u16 = asks.parse().unwrap();
        assert!(config.ssh.silent_after_seconds > 2 * asks);
    }

    #[test]
    fn each_news_leaves_the_rest_of_the_status() {
        let file = std::env::temp_dir().join(format!("rdd-{}-status.yaml", process::id()));
        let report = Report::new(&file, "ABCD");
        let problems = vec![host::Problem {
            title: "No IPv4 address".into(),
            text: "It waits.".into(),
            link: None,
        }];
        report.change(|status| status.problems.clone_from(&problems));
        report.change(|status| status.phase = Phase::Ready([100, 64, 0, 1].into()));
        report.change(|status| status.visitor = Some("alice".into()));
        let saved = Status::load(&file).unwrap();
        std::fs::remove_file(file).unwrap();
        let expected = Status {
            code: "ABCD".into(),
            phase: Phase::Ready([100, 64, 0, 1].into()),
            visitor: Some("alice".into()),
            problems,
        };
        assert_eq!(saved, expected);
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

    /// The node starts a new network stack three times, and the program goes on. The fourth crash ends it.
    #[test]
    fn only_the_last_crash_of_the_network_stack_ends_the_program() {
        let mut command = own_process("tests::crashes_in_the_network_stack");
        let output = command.output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        let said = String::from_utf8(output.stdout).unwrap();
        let survived = said.lines().filter(|line| line.contains("goes on"));
        assert_eq!(survived.count(), 3, "{said}");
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

    /// The network stack panics when it is asked for this port.
    const PANICS: u16 = 4242;

    /// Panics in the middle of the network stack's own code, where that tells which command it handles.
    struct PanicInStack;

    impl Subscriber for PanicInStack {
        fn enabled(&self, metadata: &Metadata<'_>) -> bool {
            metadata.target().starts_with("ts_netstack_smoltcp")
        }

        fn new_span(&self, span: &span::Attributes<'_>) -> span::Id {
            struct Port;
            impl Visit for Port {
                fn record_debug(&mut self, _: &Field, value: &dyn Debug) {
                    let port = format!(":{PANICS}");
                    assert!(!format!("{value:?}").contains(&port), "on purpose");
                }
            }
            span.record(&mut Port);
            span::Id::from_u64(1)
        }

        fn record(&self, _: &span::Id, _: &span::Record<'_>) {}
        fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}
        fn event(&self, _: &Event<'_>) {}
        fn enter(&self, _: &span::Id) {}
        fn exit(&self, _: &span::Id) {}
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "ends the whole program, and is started by the test above"]
    async fn crashes_in_the_network_stack() {
        const SOON: Duration = Duration::from_secs(10);
        tracing::subscriber::set_global_default(PanicInStack).unwrap();
        end_with_any_panic();
        let control = TestControl::start().await;
        let settings = tailscale::Config {
            control_server_url: control.url.clone(),
            ..tailscale::Config::default()
        };
        let device = Device::new(&settings, None).await.unwrap();
        let connected = control.wait_for(|requests| requests.streams == 1);
        timeout(SOON, connected).await.unwrap();
        let keys = tailscale::keys::NodeState::from(&settings.key_state);
        let addresses = ["100.64.0.1/32"];
        control.send(&serde_json::json!({"Node": {
            "ID": 1,
            "StableID": "n1",
            "Name": "mini.example.ts.net.",
            "User": 1,
            "Key": keys.node_keys.public,
            "Addresses": addresses,
            "AllowedIPs": addresses,
        }}));
        let ip = timeout(SOON, device.ipv4_addr()).await.unwrap().unwrap();
        for _ in 0..4 {
            let crash = timeout(SOON, device.udp_bind((ip, PANICS).into())).await;
            assert!(crash.unwrap().is_err());
            // One that still reaches the old stack fails with it.
            let next = async { while device.udp_bind((ip, 4500).into()).await.is_err() {} };
            timeout(SOON, next).await.unwrap();
            println!("the program goes on");
        }
    }
}
