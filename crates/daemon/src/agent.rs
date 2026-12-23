//! Waits for the agent of whoever is on the Mac's screen: a user, or root at the login page.

use std::{
    fs::{self, Permissions},
    io::ErrorKind,
    mem,
    os::{
        fd::AsFd,
        unix::fs::{FileTypeExt, MetadataExt, PermissionsExt},
    },
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use mac_sys::signature::Requirement;
use serde::Deserialize;
use tokio::{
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

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub socket: PathBuf,
    /// Belongs to whoever is on the screen. Only their agent is accepted, so that nobody else can show the viewer a
    /// false login page.
    pub console: PathBuf,
    /// The agent's name in its signature. Another program of the same user is refused, if this one is signed too.
    pub identifier: String,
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
        let Some(signed) = self.signed.clone() else {
            return Ok(None);
        };
        let agent = agent.as_fd().try_clone_to_owned()?;
        // macOS may have to read the whole program.
        let checked = spawn_blocking(move || signed.check(&agent)).await?;
        Ok(checked.err().map(|e| format!("another program: {e:#}")))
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

pub fn listen(config: &Config) -> Result<Arc<Agents>> {
    let path = &config.socket;
    let name = || path.display().to_string();
    // Left over from an earlier run.
    if let Ok(old) = fs::symlink_metadata(path) {
        ensure!(old.file_type().is_socket(), "{} is not a socket", name());
        fs::remove_file(path).with_context(name)?;
    }
    let listener = UnixListener::bind(path).with_context(name)?;
    let signed = Requirement::same_developer(&config.identifier)?.map(Arc::new);
    if signed.is_none() {
        warn!(
            "this program has no developer's signature, so any program of the user on the screen can pose as the agent"
        );
    }
    // Anyone may connect, because the agents of all users have to, but only the agent of the user on the screen gets any further.
    fs::set_permissions(path, Permissions::from_mode(0o666)).with_context(name)?;
    let agents = Arc::new(Agents {
        ready: Mutex::default(),
        arrived: Notify::new(),
        console: config.console.clone(),
        signed,
    });
    tokio::spawn(accept(listener, agents.clone()));
    Ok(agents)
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
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;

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
        let config = Config {
            socket: folder.join("agent.sock"),
            console: folder.clone(),
            identifier: "com.example.agent".into(),
        };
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
