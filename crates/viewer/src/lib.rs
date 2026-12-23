//! Porthole, the app that lists the user's Macs and shows their screens. It reaches them through the Tailscale app on
//! this Mac.

mod admin;
mod desk;
mod known;
mod menu_bar;
mod session;
mod settings;
mod ssh;
mod tailnet;
mod this_mac;
mod updates;

use std::{env, path::PathBuf, process, thread};

use anyhow::{Context, Result};
use mac_sys::app;
use mux::Transport;
use serde::Deserialize;
use tokio::sync::mpsc;
use tracing::error;

use crate::desk::Event;
// For the benchmark.
pub use crate::session::{Canvas, Listener, Streams};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    /// How much to log.
    log: String,
    /// For this Mac's own key and the hosts it knows, in the user's home folder.
    data: PathBuf,
    /// The Tailscale apps to ask for the tailnet.
    tailnet: tailnet::Config,
    /// Looks for Macs this often while the window is open.
    search_seconds: u64,
    transport: Transport,
    /// The list of Macs.
    list: WindowSize,
    /// The screen of a host, at first.
    window: WindowSize,
    this_mac: this_mac::Config,
    /// The program on a host that restarts it, over SSH.
    restart: String,
    /// The program on a host that makes a code for a new device, over SSH.
    new_code: String,
    updates: updates::Config,
}

/// In points.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
struct WindowSize {
    width: f64,
    height: f64,
}

impl From<WindowSize> for (f64, f64) {
    fn from(size: WindowSize) -> Self {
        (size.width, size.height)
    }
}

/// Runs the program.
pub fn main() -> Result<()> {
    let path = env::args_os()
        .nth(1)
        .map_or_else(bundled, |path| Ok(path.into()))?;
    let config: Config = mux::load(&path)?;
    mux::start_logging(&config.log)?;
    let home = env::home_dir().context("no home folder")?;
    let data = home.join(&config.data);
    let runtime = mux::runtime()?;
    let (send, events) = mpsc::unbounded_channel();
    let handler = {
        let send = send.clone();
        // Nobody listens only while the program ends.
        move |event| drop(send.send(Event::App(event)))
    };
    app::run(handler, move || {
        thread::spawn(move || {
            mux::hurry();
            let result = runtime.block_on(desk::run(config, data, send, events));
            if let Err(e) = &result {
                error!("{e:#}");
            }
            process::exit(result.is_err().into());
        });
    })
}

/// The settings inside the app.
fn bundled() -> Result<PathBuf> {
    let program = env::current_exe()?;
    let contents = program.parent().and_then(|folder| folder.parent());
    Ok(contents
        .context("this is not an app; which settings file?")?
        .join("Resources/viewer.yaml"))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    #[test]
    fn the_bundled_config_loads() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/viewer.yaml");
        mux::load::<Config>(&path).unwrap();
    }
}
