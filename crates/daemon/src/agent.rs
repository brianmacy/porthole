//! Waits for the agent of whoever is on the Mac's screen: a user, or root at the login page.

use std::{
    fs::{self, Permissions},
    os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt},
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use tokio::{
    net::{UnixListener, UnixStream},
    sync::Notify,
};
use tracing::{error, info, warn};

/// Only after an error, such as too many open files.
const RETRY: Duration = Duration::from_secs(1);

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub socket: PathBuf,
    /// Belongs to whoever is on the screen. Only their agent is accepted, so that nobody else can show the viewer a
    /// false login page.
    pub console: PathBuf,
}

/// The newest agent that no viewer uses yet. Each serves one session and then connects again.
pub struct Agents {
    ready: Mutex<Option<UnixStream>>,
    arrived: Notify,
    console: PathBuf,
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
    // Anyone may connect, but only the user on the screen gets any further.
    fs::set_permissions(path, Permissions::from_mode(0o666)).with_context(name)?;
    let agents = Arc::new(Agents {
        ready: Mutex::default(),
        arrived: Notify::new(),
        console: config.console.clone(),
    });
    tokio::spawn(accept(listener, agents.clone()));
    Ok(agents)
}

async fn accept(listener: UnixListener, agents: Arc<Agents>) {
    loop {
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            Err(e) => {
                error!("could not accept an agent: {e}");
                tokio::time::sleep(RETRY).await;
                continue;
            }
        };
        match agents.is_on_screen(&stream) {
            Ok(true) => {
                info!("an agent is ready");
                *agents.lock() = Some(stream);
                agents.arrived.notify_one();
            }
            Ok(false) => warn!("refused the agent of somebody who is not on the screen"),
            Err(e) => error!("refused an agent: {e:#}"),
        }
    }
}
