//! Waits for the agent of whoever is on the Mac's screen: a user, or root at the login page.

use std::{
    fs::{self, File, OpenOptions, Permissions},
    io::{ErrorKind, Write},
    mem,
    os::{
        fd::AsFd,
        unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use mac_sys::signature::Requirement;
use serde::Deserialize;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, BufReader},
    net::{UnixListener, UnixStream},
    sync::{Notify, Semaphore},
    task::spawn_blocking,
};
use tracing::{error, info, warn};

/// Only after an error, such as too many open files.
const RETRY: Duration = Duration::from_secs(1);
const WARN_EVERY: Duration = Duration::from_secs(60);
/// Signatures checked at a time. Others who connect meanwhile are turned away, and the agent connects again a second later.
const CHECKS: usize = 32;
/// Agents that send their log at a time: one for each user who is logged in, and one at the login page.
const LOGGING: usize = 64;
/// Bytes. A longer line is cut into several.
const LONGEST_LINE: usize = 4096;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub socket: PathBuf,
    /// Belongs to whoever is on the screen. Only their agent is accepted, so that nobody else can show the viewer a
    /// false login page.
    pub console: PathBuf,
    /// The agent's name in its signature. Another program of the same user is refused, if this one is signed too.
    pub identifier: String,
    /// Where the agents of all users send their log.
    pub log_socket: PathBuf,
    /// Where it goes, with the user of each line. Only this program writes it.
    pub log: PathBuf,
}

/// The agent that no viewer uses yet. Each serves one session and then connects again.
pub struct Agents {
    ready: Mutex<Option<UnixStream>>,
    arrived: Notify,
    console: PathBuf,
    signed: Option<Arc<Requirement>>,
}

impl Agents {
    fn lock(&self) -> MutexGuard<'_, Option<UnixStream>> {
        // Replacing or taking the stream cannot be interrupted halfway.
        self.ready.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Who is on the screen. Root at the login page.
    pub fn on_screen(&self) -> Result<u32> {
        let console = fs::metadata(&self.console);
        let owner = console.with_context(|| self.console.display().to_string())?;
        Ok(owner.uid())
    }

    fn is_on_screen(&self, agent: &UnixStream) -> Result<bool> {
        Ok(agent.peer_cred()?.uid() == self.on_screen()?)
    }

    /// Why this is not the agent of whoever is on the screen.
    async fn refuse(&self, agent: &UnixStream) -> Result<Option<String>> {
        if !self.is_on_screen(agent)? {
            return Ok(Some("somebody who is not on the screen".into()));
        }
        check(self.signed.clone(), agent).await
    }

    /// Keeps `agent` for the next viewer. Returns false if there is one that still waits.
    fn keep(&self, agent: UnixStream) -> bool {
        let mut ready = self.lock();
        // It says nothing before a viewer is there, so there is only its end to read.
        let waits = |old: &UnixStream| {
            matches!(old.try_read(&mut [0]), Err(e) if e.kind() == ErrorKind::WouldBlock)
                && self.is_on_screen(old).unwrap_or(false)
        };
        if ready.as_ref().is_some_and(waits) {
            return false;
        }
        *ready = Some(agent);
        drop(ready);
        self.arrived.notify_one();
        true
    }

    /// Waits for an agent if none is ready.
    pub async fn next(&self) -> UnixStream {
        loop {
            let stream = self.lock().take();
            match stream {
                // The screen may have gone to somebody else since it connected.
                Some(stream) => match self.is_on_screen(&stream) {
                    Ok(true) => return stream,
                    Ok(false) => info!("the agent is no longer on the screen"),
                    Err(e) => error!("dropped an agent: {e:#}"),
                },
                None => self.arrived.notified().await,
            }
        }
    }
}

/// A socket that anyone may connect to, because the agents of all users have to.
fn bind(path: &Path) -> Result<UnixListener> {
    let name = || path.display().to_string();
    // Left over from an earlier run.
    if let Ok(old) = fs::symlink_metadata(path) {
        ensure!(old.file_type().is_socket(), "{} is not a socket", name());
        fs::remove_file(path).with_context(name)?;
    }
    let listener = UnixListener::bind(path).with_context(name)?;
    fs::set_permissions(path, Permissions::from_mode(0o666)).with_context(name)?;
    Ok(listener)
}

pub fn listen(config: &Config) -> Result<Arc<Agents>> {
    let listener = bind(&config.socket)?;
    let signed = Requirement::same_developer(&config.identifier)?.map(Arc::new);
    if signed.is_none() {
        warn!(
            "this program has no developer's signature, so any program of the user on the screen can pose as the agent, and any program can add to the agents' log"
        );
    }
    let log = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o640)
        .open(&config.log);
    match log {
        Ok(log) => {
            let logs = bind(&config.log_socket)?;
            tokio::spawn(take_logs(logs, signed.clone(), Arc::new(Mutex::new(log))));
        }
        // The agents still work, and log only to their stderr.
        Err(e) => error!("{}: {e}", config.log.display()),
    }
    // Only the agent of the user on the screen gets any further.
    let agents = Arc::new(Agents {
        ready: Mutex::default(),
        arrived: Notify::new(),
        console: config.console.clone(),
        signed,
    });
    tokio::spawn(accept(listener, agents.clone()));
    Ok(agents)
}

/// Why this is not an agent, if it is not.
async fn check(signed: Option<Arc<Requirement>>, agent: &UnixStream) -> Result<Option<String>> {
    let Some(signed) = signed else {
        return Ok(None);
    };
    let agent = agent.as_fd().try_clone_to_owned()?;
    // macOS may have to read the whole program.
    let checked = spawn_blocking(move || signed.check(&agent)).await?;
    Ok(checked.err().map(|e| format!("another program: {e:#}")))
}

/// Adds what agents log to the agents' log, each line with the agent's user, as long as each is there.
async fn take_logs(
    listener: UnixListener,
    signed: Option<Arc<Requirement>>,
    log: Arc<Mutex<File>>,
) {
    let refusals = Arc::new(Mutex::new(Refusals::default()));
    let warn = move |reason: &str| {
        let mut refusals = refusals.lock().unwrap_or_else(PoisonError::into_inner);
        refusals.warn(reason);
    };
    let connected = Arc::new(Semaphore::new(LOGGING));
    loop {
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            Err(e) => {
                error!("could not accept an agent's log: {e}");
                tokio::time::sleep(RETRY).await;
                continue;
            }
        };
        let Ok(connection) = connected.clone().try_acquire_owned() else {
            warn("too many send their log at once");
            continue;
        };
        // Not to be had any more once the agent has gone.
        let uid = match stream.peer_cred() {
            Ok(credentials) => credentials.uid(),
            Err(e) => {
                warn(&format!("its log: {e}"));
                continue;
            }
        };
        let (signed, log, warn) = (signed.clone(), log.clone(), warn.clone());
        tokio::spawn(async move {
            match check(signed, &stream).await {
                Ok(None) => {}
                Ok(Some(reason)) => return warn(&format!("its log: {reason}")),
                Err(e) => return warn(&format!("its log: {e:#}")),
            }
            if let Err(e) = copy_log(stream, uid, &log).await {
                warn(&format!("its log: {e:#}"));
            }
            drop(connection);
        });
    }
}

async fn copy_log(stream: UnixStream, uid: u32, log: &Mutex<File>) -> Result<()> {
    let mut lines = BufReader::new(stream);
    let mut line = Vec::with_capacity(LONGEST_LINE);
    loop {
        line.clear();
        // A longer one goes on in the next.
        let mut limited = (&mut lines).take(LONGEST_LINE as u64);
        if limited.read_until(b'\n', &mut line).await? == 0 {
            return Ok(());
        }
        let text = String::from_utf8_lossy(&line);
        let mut log = log.lock().unwrap_or_else(PoisonError::into_inner);
        writeln!(log, "{uid}: {}", text.trim_end_matches('\n'))?;
    }
}

/// Warns at most once a minute, or any program on this Mac could fill the disk with the log.
#[derive(Default)]
struct Refusals {
    said: Option<Instant>,
    unsaid: u32,
}

impl Refusals {
    /// How many there were since the last warning, if it is time for another.
    fn count(&mut self) -> Option<u32> {
        self.unsaid = self.unsaid.saturating_add(1);
        if self.said.is_some_and(|at| at.elapsed() < WARN_EVERY) {
            return None;
        }
        self.said = Some(Instant::now());
        Some(mem::take(&mut self.unsaid))
    }

    fn warn(&mut self, reason: &str) {
        if let Some(times) = self.count() {
            warn!(times, "refused as the agent: {reason}");
        }
    }
}

/// Checks each agent beside the others, so that programs that connect again and again do not hold up the real one.
async fn accept(listener: UnixListener, agents: Arc<Agents>) {
    let refusals = Arc::new(Mutex::new(Refusals::default()));
    let warn = move |reason: &str| {
        let mut refusals = refusals.lock().unwrap_or_else(PoisonError::into_inner);
        refusals.warn(reason);
    };
    let checks = Arc::new(Semaphore::new(CHECKS));
    loop {
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            Err(e) => {
                error!("could not accept an agent: {e}");
                tokio::time::sleep(RETRY).await;
                continue;
            }
        };
        let Ok(checking) = checks.clone().try_acquire_owned() else {
            warn("too many connect at once");
            continue;
        };
        let (agents, warn) = (agents.clone(), warn.clone());
        tokio::spawn(async move {
            match agents.refuse(&stream).await {
                Ok(None) if agents.keep(stream) => info!("an agent is ready"),
                Ok(None) => warn("another one is waiting already"),
                Ok(Some(reason)) => warn(&reason),
                Err(e) => warn(&format!("{e:#}")),
            }
            drop(checking);
        });
    }
}

#[cfg(test)]
pub mod tests {
    use tokio::io::AsyncWriteExt;

    use super::*;

    pub fn config(folder: &Path) -> Config {
        Config {
            socket: folder.join("agent.sock"),
            console: folder.to_owned(),
            identifier: "com.example.agent".into(),
            log_socket: folder.join("agent-log.sock"),
            log: folder.join("agent.log"),
        }
    }

    #[tokio::test]
    async fn the_agents_log_says_whose_each_line_is() {
        let folder = std::env::temp_dir().join(format!("rdd-{}-agent-log", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let config = config(&folder);
        let _agents = listen(&config).unwrap();
        let mode = fs::metadata(&config.log).unwrap().mode();
        assert_eq!(mode & 0o777, 0o640);
        let me = fs::metadata(&folder).unwrap().uid();
        let mut agent = UnixStream::connect(&config.log_socket).await.unwrap();
        let long = "x".repeat(LONGEST_LINE + 10);
        let text = format!("one\nfrom me: two\n{long}\nlast\n");
        agent.write_all(text.as_bytes()).await.unwrap();
        let expected = format!(
            "{me}: one\n{me}: from me: two\n{me}: {}\n{me}: {}\n{me}: last\n",
            &long[..LONGEST_LINE],
            &long[LONGEST_LINE..]
        );
        let mut log = String::new();
        for _ in 0..100 {
            log = fs::read_to_string(&config.log).unwrap();
            if log.len() >= expected.len() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(log == expected, "{}", &log[..log.len().min(200)]);
        drop(agent);
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn many_refusals_are_one_warning() {
        let mut refusals = Refusals::default();
        assert_eq!(refusals.count(), Some(1));
        assert_eq!(refusals.count(), None);
        assert_eq!(refusals.count(), None);
        refusals.said = Instant::now().checked_sub(WARN_EVERY);
        assert_eq!(refusals.count(), Some(3));
    }

    #[tokio::test]
    async fn a_waiting_agent_is_replaced_only_when_it_is_gone() {
        let folder = std::env::temp_dir().join(format!("rdd-{}-agents", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let config = config(&folder);
        let agents = listen(&config).unwrap();
        let connect = || UnixStream::connect(&config.socket);
        let mut first = connect().await.unwrap();
        agents.arrived.notified().await;
        // Closed at once, because the first one still waits.
        let mut second = connect().await.unwrap();
        assert_eq!(second.read(&mut [0]).await.unwrap(), 0);
        agents.next().await.write_all(b"1").await.unwrap();
        assert_eq!(first.read(&mut [0]).await.unwrap(), 1);

        let third = connect().await.unwrap();
        agents.arrived.notified().await;
        drop(third);
        tokio::time::sleep(Duration::from_millis(50)).await;
        let mut fourth = connect().await.unwrap();
        agents.arrived.notified().await;
        agents.next().await.write_all(b"4").await.unwrap();
        assert_eq!(fourth.read(&mut [0]).await.unwrap(), 1);
        fs::remove_dir_all(&folder).unwrap();
    }
}
