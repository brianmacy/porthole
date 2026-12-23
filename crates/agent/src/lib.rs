//! `rd-agent`, the part of the host that runs at the login page and in each user's login session.
//!
//! It creates and captures the screen, and sends the changes to the daemon over a Unix socket.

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

use std::{path::PathBuf, process, thread};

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

/// Runs the program.
pub fn main() -> Result<()> {
    let path = std::env::args()
        .nth(1)
        .context("usage: rd-agent CONFIG.yaml")?;
    let config: Config = mux::load(&PathBuf::from(path))?;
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
    use std::path::Path;

    use super::*;

    #[test]
    fn the_example_config_loads() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/agent.yaml");
        mux::load::<Config>(&path).unwrap();
    }
}
