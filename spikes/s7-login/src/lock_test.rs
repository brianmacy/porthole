//! S8 spike (throwaway): how fast does the screen lock, and do unlocked frames leak afterwards?
//!
//! A magenta window stands in for private desktop content. Pictures are saved only of the lock screen.

use std::{
    error::Error,
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    process, thread,
    time::{Duration, Instant},
};

use serde::Deserialize;

use crate::mac::{self, Capture, Marker, Scope, Screen};

const POLL: Duration = Duration::from_millis(1);
/// Frames with at least this share of marker pixels still show the desktop.
const VISIBLE: f64 = 0.001;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    output_dir: PathBuf,
    rounds: Vec<Round>,
    fps: i32,
    capture_width: usize,
    unlocked_wait_ms: u64,
    lock_timeout_ms: u64,
    watch_ms: u64,
    marker_size: f64,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
struct Round {
    lock: Method,
    /// `display` captures throughout; `login_window` starts once macOS confirms the lock.
    capture: Scope,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Method {
    Shortcut,
    PrivateCall,
}

/// When a frame arrived and how much of it showed the marker.
pub type Sighting = (Instant, f64);

pub fn run(path: &Path) -> Result<(), Box<dyn Error>> {
    let config: Config = serde_saphyr::from_str(&fs::read_to_string(path)?)?;
    let log_path = config
        .output_dir
        .join(format!("lock-{}.txt", process::id()));
    let mut log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path)?;
    for (index, plan) in config.rounds.iter().enumerate() {
        while mac::screen_state() != Screen::Unlocked {
            thread::sleep(Duration::from_millis(100));
        }
        let outcome = round(&config, *plan, index + 1).unwrap_or_else(|e| format!("FAILED: {e}"));
        writeln!(log, "round {} {plan:?}: {outcome}", index + 1)?;
    }
    writeln!(log, "finished")?;
    Ok(())
}

fn round(config: &Config, plan: Round, number: usize) -> Result<String, Box<dyn Error>> {
    let start = |scope| Capture::start(config.capture_width, config.fps, scope);
    let marker = Marker::show(config.marker_size)?;
    // Always check that the marker is visible before the lock, whatever the round captures later.
    let desktop = start(Scope::Display)?;
    marker.keep_visible(Duration::from_millis(config.unlocked_wait_ms));
    let before = desktop.delivered().sightings.last().map_or(0.0, |s| s.1);
    if before < VISIBLE {
        return Err("the marker never appeared in the capture".into());
    }
    let mut capture = Some(desktop);
    if plan.capture == Scope::LoginWindow {
        capture.take().map(Capture::stop).transpose()?;
    }

    let requested = Instant::now();
    match plan.lock {
        Method::Shortcut => mac::press_lock_shortcut()?,
        Method::PrivateCall => mac::private_lock()?,
    }
    let timeout = Duration::from_millis(config.lock_timeout_ms);
    while mac::screen_state() != Screen::Locked {
        if requested.elapsed() > timeout {
            return Err(format!("not locked after {timeout:?}").into());
        }
        thread::sleep(POLL);
    }
    let confirmed = Instant::now();
    let capture = match capture {
        Some(capture) => capture,
        None => start(plan.capture)?,
    };
    let watch = Duration::from_millis(config.watch_ms);
    let mut covered = None;
    while confirmed.elapsed() < watch {
        if covered.is_none() && mac::lock_window_covers_display() {
            covered = Some(confirmed.elapsed().as_millis());
        }
        thread::sleep(POLL);
    }
    let (stopped, summary, last) = {
        let seen = capture.delivered();
        let summary = summarise(&seen.sightings, requested, confirmed);
        (seen.stopped.clone(), summary, seen.latest.clone())
    };
    capture.stop()?;
    // Only after a full watch on a locked screen, and only if the marker is gone.
    if let Some(frame) = last.filter(|f| f.magenta_ratio() < VISIBLE)
        && mac::screen_state() == Screen::Locked
    {
        let file = format!("lock-{}-round{number}.png", process::id());
        frame.write_png(&config.output_dir.join(file))?;
    }
    Ok(format!(
        "marker before={before:.3}; {summary}; lock window covers display at {covered:?} ms; \
         capture stopped={stopped:?}"
    ))
}

fn summarise(sightings: &[Sighting], requested: Instant, confirmed: Instant) -> String {
    let after: Vec<_> = sightings.iter().filter(|s| s.0 > confirmed).collect();
    let leaked: Vec<_> = after.iter().filter(|s| s.1 >= VISIBLE).collect();
    let since = |from: Instant, at: Instant| at.duration_since(from).as_secs_f64() * 1000.0;
    format!(
        "locked after {:.0} ms; frames after lock={} showing marker={} last at +{:.0} ms most={:.3}",
        since(requested, confirmed),
        after.len(),
        leaked.len(),
        leaked.last().map_or(0.0, |s| since(confirmed, s.0)),
        leaked.iter().map(|s| s.1).fold(0.0, f64::max),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_only_marker_frames_after_the_lock() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let seen = [
            (at(50), 0.25),
            (at(120), 0.2),
            (at(140), 0.0),
            (at(150), 0.0),
        ];
        assert_eq!(
            summarise(&seen, start, at(100)),
            "locked after 100 ms; frames after lock=3 showing marker=1 last at +20 ms most=0.200"
        );
    }

    #[test]
    fn shipped_config_loads() {
        let text = include_str!("../config/s8.yaml");
        let config: Config = serde_saphyr::from_str(text).unwrap();
        assert!(!config.rounds.is_empty());
    }
}
