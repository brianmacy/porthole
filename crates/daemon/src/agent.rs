//! Waits for the agent in the user's login session.

use std::{
    fs::{self, Permissions},
    os::unix::fs::{FileTypeExt, PermissionsExt},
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
    /// The only user whose agent is accepted.
    pub uid: u32,
}

/// The newest agent that no viewer uses yet. Each serves one session and then connects again.
#[derive(Default)]
pub struct Agents {
    ready: Mutex<Option<UnixStream>>,
    arrived: Notify,
}

impl Agents {
    fn lock(&self) -> MutexGuard<'_, Option<UnixStream>> {
        // Replacing or taking the stream cannot be interrupted halfway.
        self.ready.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits for an agent if none is ready.
    pub async fn next(&self) -> UnixStream {
        loop {
            let stream = self.lock().take();
            match stream {
                Some(stream) => return stream,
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
    // Anyone may connect, but only the configured user gets any further.
    fs::set_permissions(path, Permissions::from_mode(0o666)).with_context(name)?;
    let agents = Arc::new(Agents::default());
    tokio::spawn(accept(listener, config.uid, agents.clone()));
    Ok(agents)
}

async fn accept(listener: UnixListener, uid: u32, agents: Arc<Agents>) {
    loop {
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            Err(e) => {
                error!("could not accept an agent: {e}");
                tokio::time::sleep(RETRY).await;
                continue;
            }
        };
        match stream.peer_cred() {
            Ok(peer) if peer.uid() == uid => {
                info!("an agent is ready");
                *agents.lock() = Some(stream);
                agents.arrived.notify_one();
            }
            Ok(peer) => warn!(uid = peer.uid(), "refused another user's agent"),
            Err(e) => warn!("refused an agent: {e}"),
        }
    }
}
