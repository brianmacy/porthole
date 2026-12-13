//! The virtual display that the viewer sees.

use std::{
    sync::{Arc, Mutex, PoisonError},
    thread,
    time::{Duration, Instant},
};

use anyhow::Result;
use mac_sys::{
    capture::{self, Capture, Event},
    display::{self, Virtual},
};
use proto::Size;
use serde::Deserialize;
use tracing::{debug, enabled, info};

/// Without hardware, macOS shows a placeholder that leaves shortly after our display appears.
const PLACEHOLDER: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// As shown in System Settings.
    name: String,
    hertz: f64,
    /// Bundle identifiers of apps that the viewer does not see.
    hidden_apps: Vec<String>,
}

/// Kept between sessions on a Mac without hardware displays, so windows stay where they are.
#[derive(Clone)]
pub struct Screen {
    config: Config,
    display: Arc<Mutex<Option<Virtual>>>,
}

impl Screen {
    pub fn new(config: Config) -> Self {
        Self {
            config,
            display: Arc::default(),
        }
    }

    /// Shows the virtual display in the given size and captures it. Returns its number too. Takes a while.
    pub fn start(
        &self,
        size: Size,
        handler: impl Fn(Event) + Send + Sync + 'static,
    ) -> Result<(u32, Capture)> {
        let mut current = self.display.lock().unwrap_or_else(PoisonError::into_inner);
        let started = Instant::now();
        let display = match &mut *current {
            Some(display) => display,
            none => {
                let max = (Size::MAX.width(), Size::MAX.height());
                none.insert(Virtual::create(&self.config.name, max)?)
            }
        };
        if display::pixels(display.id) != Some((size.width(), size.height())) {
            display.resize(size.width(), size.height(), self.config.hertz)?;
        }
        // Attached displays show exactly what the viewer does.
        let attached = others(display.id)?;
        if !attached.is_empty() {
            display::mirror(display.id, &attached)?;
        }
        if enabled!(tracing::Level::DEBUG) {
            for (app, layer, width, height) in capture::windows()? {
                debug!(app, layer, width, height, "a window");
            }
        }
        let capture = Capture::start(display.id, &self.config.hidden_apps, handler)?;
        info!(took = ?started.elapsed(), attached = attached.len(), "the screen is ready");
        Ok((display.id, capture))
    }

    /// Removes the virtual display.
    pub fn close(&self) {
        *self.display.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// Gives attached displays back to whoever sits there.
    pub fn end(&self) {
        let mut current = self.display.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(display) = &*current
            && display::active().is_ok_and(|all| all.iter().any(|id| *id != display.id))
        {
            *current = None;
        }
    }
}

fn others(ours: u32) -> Result<Vec<u32>> {
    let started = Instant::now();
    loop {
        let mut all = display::active()?;
        all.retain(|id| *id != ours);
        if all.is_empty() || started.elapsed() > PLACEHOLDER {
            return Ok(all);
        }
        thread::sleep(Duration::from_millis(10));
    }
}
