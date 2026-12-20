//! Whether this agent's session is the one on the Mac's screen. One agent runs at the login page and one for each user
//! who is logged in.

use std::{
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result};
use tokio::{sync::Mutex, time::sleep};

/// How soon to notice that the screen went to another user.
const POLL: Duration = Duration::from_millis(200);

#[derive(Clone)]
pub struct Seat {
    /// macOS gives this file to whoever is on the screen, which is root at the login page.
    console: PathBuf,
    uid: u32,
    /// Held while the screen is being locked.
    pub locking: Arc<Mutex<()>>,
}

impl Seat {
    pub fn new(console: PathBuf) -> Self {
        let uid = rustix::process::geteuid().as_raw();
        Self {
            console,
            uid,
            locking: Arc::default(),
        }
    }

    pub fn is_ours(&self) -> Result<bool> {
        Ok(owner(&self.console)? == self.uid)
    }

    /// Waits until the screen belongs to us, or no longer does.
    pub async fn wait(&self, ours: bool) -> Result<()> {
        while self.is_ours()? != ours {
            sleep(POLL).await;
        }
        Ok(())
    }
}

fn owner(path: &Path) -> Result<u32> {
    let file = fs::metadata(path).with_context(|| path.display().to_string())?;
    Ok(file.uid())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn follows_the_owner_of_the_file() {
        // This folder is ours and the root folder is not.
        let ours = Seat::new(env!("CARGO_MANIFEST_DIR").into());
        assert!(ours.is_ours().unwrap());
        let roots = Seat::new("/".into());
        assert!(!roots.is_ours().unwrap());
        roots.wait(false).await.unwrap();
    }
}
