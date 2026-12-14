//! `rd-agent`, the part of the host that runs at the login page and in each user's login session.
//!
//! It creates and captures the screen, and sends the changes to the daemon over a Unix socket.

mod guard;
mod input;
mod link;
mod pipeline;
mod report;
mod screen;
mod seat;

use std::{path::PathBuf, process, thread};

use anyhow::{Context, Result};
use host::Choices;
use serde::Deserialize;
use tracing::{error, warn};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    /// How much to log.
    log: String,
    daemon: link::Config,
    /// What the user wants, which can change at any time.
    choices: PathBuf,
    /// Belongs to whoever is on the screen.
    console: PathBuf,
    screen: screen::Config,
    /// How often to log speed and delay. 0 is never.
    report_seconds: u64,
    /// Shown when macOS may not restart or shut down.
    no_restart: String,
}

fn main() -> Result<()> {
    let path = std::env::args()
        .nth(1)
        .context("usage: rd-agent CONFIG.yaml")?;
    let config: Config = mux::load(&PathBuf::from(path))?;
    mux::start_logging(&config.log)?;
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
    let (no_restart, choices) = (config.no_restart.clone(), config.choices.clone());
    let runtime = tokio::runtime::Runtime::new()?;
    thread::spawn(move || {
        if let Err(e) = runtime.block_on(link::run(config)) {
            error!("{e:#}");
        }
        // launchd starts it again.
        process::exit(1);
    });
    mac_sys::app::run_in_background(move || match Choices::load(&choices) {
        Ok(choices) => choices.block_restarts.then(|| no_restart.clone()),
        // Being locked out is worse than having to try again.
        Err(e) => {
            error!("{e:#}");
            Some(no_restart.clone())
        }
    })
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
