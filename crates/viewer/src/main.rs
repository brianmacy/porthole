//! `rd-viewer` shows the host's screen in a window. It reaches the host through the Tailscale app on this Mac.

mod session;

use std::{path::PathBuf, process, thread};

use anyhow::{Context, Result, bail};
use mac_sys::window::{self, Event};
use mux::Side;
use serde::Deserialize;
use tokio::{
    runtime::Runtime,
    sync::{mpsc, watch},
};
use tracing::{error, warn};

const USAGE: &str = "usage: rd-viewer run CONFIG.yaml | rd-viewer keys FOLDER";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    /// How much to log.
    log: String,
    connection: session::Config,
    window: WindowSize,
}

/// What the user does with the window itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    Resized,
    Closed,
}

/// In points.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WindowSize {
    width: f64,
    height: f64,
}

fn main() -> Result<()> {
    let mut arguments = std::env::args().skip(1);
    let command = arguments.next().context(USAGE)?;
    let path = PathBuf::from(arguments.next().context(USAGE)?);
    match command.as_str() {
        "run" => run(mux::load(&path)?),
        "keys" => mux::generate(&path, Side::Viewer),
        _ => bail!(USAGE),
    }
}

fn run(config: Config) -> Result<()> {
    mux::start_logging(&config.log)?;
    if !mac_sys::input::allowed() {
        warn!(
            "allow this app under Accessibility in System Settings, or shortcuts such as Command-Space stay on this Mac"
        );
    }
    let runtime = Runtime::new()?;
    let size = (config.window.width, config.window.height);
    let (send, changes) = watch::channel(Change::Resized);
    let (send_input, input) = mpsc::unbounded_channel();
    let handler = move |event| {
        let change = match event {
            Event::Resized => Change::Resized,
            Event::Closed => Change::Closed,
            input => {
                // Nobody listens only while the program ends.
                let _ = send_input.send(input);
                return;
            }
        };
        // Closing is final.
        send.send_if_modified(|last| {
            let open = *last != Change::Closed;
            if open {
                *last = change;
            }
            open
        });
    };
    window::run("Remote Desktop", size, handler, move |window, painter| {
        thread::spawn(move || {
            let result = runtime.block_on(session::run(
                config.connection,
                window,
                painter,
                changes,
                input,
            ));
            if let Err(e) = &result {
                error!("{e:#}");
            }
            process::exit(result.is_err().into());
        });
    })
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    #[test]
    fn the_example_config_loads() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/viewer.yaml");
        mux::load::<Config>(&path).unwrap();
    }
}
