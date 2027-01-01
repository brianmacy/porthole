//! Porthole, the app that lists the user's Macs and shows their screens. It reaches them through the Tailscale app on
//! this Mac.

mod admin;
mod desk;
mod known;
mod log;
mod menu_bar;
mod session;
mod settings;
mod ssh;
mod tailnet;
mod this_mac;
mod updates;

use std::{env, ffi::OsString, path::PathBuf, process, thread};

use anyhow::{Context, Result};
use mac_sys::{app, signature};
use mux::Transport;
use serde::{Deserialize, Deserializer, de::Error as _};
use tokio::sync::mpsc;
use tracing::{error, warn};

use crate::desk::Event;
// For the benchmark.
pub use crate::session::{Canvas, Listener, Streams};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    log: log::Config,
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

/// Reads the name of a developer's team or of an app, which becomes part of a rule about who signed something.
fn plain<'de, D: Deserializer<'de>>(from: D) -> Result<String, D::Error> {
    let text = String::deserialize(from)?;
    if signature::is_plain(&text) {
        Ok(text)
    } else {
        Err(D::Error::custom(format!("a strange name: {text:?}")))
    }
}

/// Which settings to use. Whoever chooses them chooses what Porthole asks an administrator's password for, and where its updates come
/// from. So they are always the app's own, except in a development build. Nothing can switch this at run time.
fn settings(argument: Option<OsString>, development: bool) -> Option<PathBuf> {
    argument.filter(|_| development).map(PathBuf::from)
}

/// Runs the program.
pub fn main() -> Result<()> {
    let argument = env::args_os().nth(1);
    let given = settings(argument.clone(), cfg!(debug_assertions));
    let is_ignored = argument.is_some() && given.is_none();
    let path = given.map_or_else(bundled, Ok)?;
    let config: Config = mux::load(&path)?;
    let home = env::home_dir().context("no home folder")?;
    log::start(&config.log, &home)?;
    if is_ignored {
        warn!("only development builds take other settings than the app's own");
    }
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

    #[test]
    fn only_a_development_build_takes_other_settings() {
        let other = || Some("other.yaml".into());
        assert_eq!(settings(other(), true), Some("other.yaml".into()));
        assert_eq!(settings(other(), false), None);
        assert_eq!(settings(None, true), None);
    }

    #[test]
    fn a_name_cannot_change_the_rule_that_it_is_part_of() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/viewer.yaml");
        let text = std::fs::read_to_string(path).unwrap();
        for name in ["YRJ3RU94RD", "io.github.brianmacy.porthole"] {
            assert!(text.contains(name));
            let evil = text.replace(name, "'x\" or anchor apple or identifier \"y'");
            let error = mux::from_text::<Config>(&evil).unwrap_err();
            assert!(format!("{error:#}").contains("a strange name"), "{error:#}");
        }
    }
}
