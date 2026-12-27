//! `rd-agent`, the part of the host that runs at the login page and in each user's login session.
//!
//! It creates and captures the screen, and sends the changes to the daemon over a Unix socket.

mod film;
mod guard;
mod hands;
mod input;
mod link;
mod log;
mod menu;
mod pipeline;
mod report;
mod screen;
mod seat;

use std::{
    path::{Path, PathBuf},
    process, thread,
};

use anyhow::{Context, Result};
use serde::Deserialize;
use tracing::{error, warn};

// For the benchmark.
pub use crate::{
    link::{End, Outgoing},
    pipeline::{Picture, Pipeline},
    report::Report,
};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    /// How much to log.
    log: String,
    daemon: link::Config,
    /// Where the log goes.
    log_to: log::Config,
    /// Belongs to whoever is on the screen.
    console: PathBuf,
    /// The service's status. The app shows this Mac in its menu only for users who can read it.
    status: PathBuf,
    screen: screen::Config,
    /// How often to log speed and delay. 0 is never.
    report_seconds: u64,
}

/// Whoever chooses the settings chooses the service that gets the screen and types here, with the permissions that macOS gave this
/// program. So only root may, except in a development build. Nothing can switch this at run time.
fn load(path: &Path) -> Result<Config> {
    if cfg!(debug_assertions) {
        return mux::load(path);
    }
    let text = mac_sys::root_only::read(path)?;
    mux::from_text(&text).with_context(|| path.display().to_string())
}

/// Runs the program.
pub fn main() -> Result<()> {
    const USAGE: &str = "usage: rd-agent CONFIG.yaml, or rd-agent check PATH";
    let mut arguments = std::env::args_os().skip(1).map(PathBuf::from);
    let path = arguments.next().context(USAGE)?;
    // For the installer: whether a file or folder is one that only root can change.
    if path == Path::new("check") {
        return mac_sys::root_only::open(&arguments.next().context(USAGE)?).map(drop);
    }
    let config = load(&path)?;
    log::start(&config.log, config.log_to.clone())?;
    if !mac_sys::capture::allowed() {
        warn!("allow this program under Screen & System Audio Recording in System Settings");
    }
    if !mac_sys::input::allowed() {
        warn!(
            "allow this program under Accessibility in System Settings, or typing and clicking do nothing"
        );
    }
    if let Err(e) = mac_sys::animations::restore() {
        warn!("{e:#}");
    }
    let runtime = mux::runtime()?;
    let (presence, watched) = tokio::sync::watch::channel(menu::Presence::NoService);
    // The login page has no menu bar for us.
    if !rustix::process::getuid().is_root() {
        runtime.spawn(menu::run(watched, config.status.clone()));
    }
    thread::spawn(move || {
        mux::hurry();
        if let Err(e) = runtime.block_on(link::run(config, presence)) {
            error!("{e:#}");
        }
        // launchd starts it again.
        process::exit(1);
    });
    mac_sys::app::run_in_background()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_example_config_loads() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/agent.yaml");
        mux::load::<Config>(&path).unwrap();
    }
}
