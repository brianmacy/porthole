//! S8 spike (throwaway): how fast does the screen lock, and do unlocked frames leak afterwards?
//!
//! A magenta window stands in for private desktop content. Two captures overlap: the whole display
//! from before the lock, and only the lock screen's own windows from as soon as macOS offers them,
//! which is not until the screen is locking. No picture is saved.

use std::{
    error::Error,
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    process, thread,
    time::{Duration, Instant},
};

use serde::Deserialize;

use crate::{
    config::{self, Key},
    mac::{self, Capture, Marker, Scope, Screen},
};

const POLL: Duration = Duration::from_millis(1);
/// Frames with at least this share of marker pixels still show the desktop.
const VISIBLE: f64 = 0.001;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    output_dir: PathBuf,
    rounds: usize,
    password_file: Option<PathBuf>,
    once_file: Option<PathBuf>,
    finished_file: Option<PathBuf>,
    fps: i32,
    capture_width: usize,
    marker_timeout_ms: u64,
    unlocked_wait_ms: u64,
    lock_timeout_ms: u64,
    watch_ms: u64,
    unlock_wait_ms: u64,
    unlock_timeout_ms: u64,
    marker_size: f64,
}

/// When a frame arrived and how much of it showed the marker.
pub type Sighting = (Instant, f64);

#[derive(Debug, PartialEq)]
struct Round {
    /// From the request until macOS reports the lock.
    lock_ms: u128,
    /// Frames showing the marker after that report, and when the last one arrived.
    display_leaks: usize,
    last_leak_ms: u128,
    /// Lock screen capture: first frame after the request, frames in total, frames showing the
    /// marker, and frames that arrived while the display capture still showed it.
    filtered_first_ms: Option<u128>,
    filtered_frames: usize,
    filtered_leaks: usize,
    filtered_overlap: usize,
}

pub fn run(path: &Path) -> Result<(), Box<dyn Error>> {
    let config: Config = serde_saphyr::from_str(&fs::read_to_string(path)?)?;
    let password = config
        .password_file
        .as_deref()
        .map(config::first_line)
        .transpose()
        .map_err(|e| format!("password file: {e}"))?;
    if let Some(file) = &config.once_file
        && !config::claim(file)?
    {
        return Ok(());
    }
    let log_path = config
        .output_dir
        .join(format!("lock-{}.txt", process::id()));
    let mut log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path)?;

    let mut rounds = Vec::new();
    for number in 1..=config.rounds {
        while mac::screen_state() != Screen::Unlocked {
            thread::sleep(Duration::from_millis(100));
        }
        let outcome = round(&config).and_then(|round| {
            // The last round leaves the Mac locked.
            if number < config.rounds
                && let Some(password) = &password
            {
                let held = mac::lock_modifiers_held();
                mac::release_lock_modifiers()?;
                thread::sleep(Duration::from_millis(config.unlock_wait_ms));
                let after = mac::lock_modifiers_held();
                writeln!(log, "control, command held: {held:?}, released: {after:?}")?;
                unlock(password, Duration::from_millis(config.unlock_timeout_ms))?;
            }
            Ok(round)
        });
        match outcome {
            Ok(round) => {
                writeln!(log, "round {number}: {round:?}")?;
                rounds.push(round);
            }
            Err(error) => {
                writeln!(log, "round {number} FAILED, stopping: {error}")?;
                break;
            }
        }
    }
    writeln!(log, "{}\nfinished", totals(&rounds))?;
    if rounds.len() == config.rounds
        && let Some(file) = &config.finished_file
    {
        config::claim(file)?;
    }
    Ok(())
}

fn round(config: &Config) -> Result<Round, Box<dyn Error>> {
    let marker = Marker::show(config.marker_size)?;
    let display = Capture::start(config.capture_width, config.fps, Scope::Display)?;
    // Just after a login or unlock, macOS is still fading in the desktop.
    let shown = Instant::now();
    while display
        .delivered()
        .sightings
        .last()
        .is_none_or(|s| s.1 < VISIBLE)
    {
        if shown.elapsed() > Duration::from_millis(config.marker_timeout_ms) {
            let seen = display.delivered();
            let (frames, stopped) = (seen.sightings.len(), &seen.stopped);
            return Err(format!("marker not visible; frames={frames} stopped={stopped:?}").into());
        }
        marker.keep_visible(Duration::from_millis(50));
    }
    marker.keep_visible(Duration::from_millis(config.unlocked_wait_ms));

    let requested = Instant::now();
    mac::press_lock_shortcut()?;
    let timeout = Duration::from_millis(config.lock_timeout_ms);
    wait_for(Screen::Locked, timeout)?;
    let reported = Instant::now();
    let filtered = loop {
        match Capture::start(config.capture_width, config.fps, Scope::LoginWindow) {
            Ok(capture) => break capture,
            Err(error) if reported.elapsed() > timeout => return Err(error.into()),
            Err(_) => thread::sleep(POLL),
        }
    };
    thread::sleep(Duration::from_millis(config.watch_ms));
    for (name, capture) in [("display", &display), ("lock screen", &filtered)] {
        if let Some(reason) = &capture.delivered().stopped {
            return Err(format!("{name} capture stopped: {reason}").into());
        }
    }
    let round = measure(
        &display.delivered().sightings,
        &filtered.delivered().sightings,
        requested,
        reported,
    );
    display.stop()?;
    filtered.stop()?;
    Ok(round)
}

/// Types the password once. Never retries, so a wrong one cannot lock the account.
fn unlock(password: &str, timeout: Duration) -> Result<(), Box<dyn Error>> {
    mac::type_keys(&config::key_codes(password)?)?;
    mac::press_key(Key::Return.code())?;
    Ok(wait_for(Screen::Unlocked, timeout)?)
}

fn wait_for(wanted: Screen, timeout: Duration) -> Result<(), String> {
    let started = Instant::now();
    while mac::screen_state() != wanted {
        if started.elapsed() > timeout {
            return Err(format!("not {wanted:?} after {timeout:?}"));
        }
        thread::sleep(POLL);
    }
    Ok(())
}

fn measure(
    display: &[Sighting],
    filtered: &[Sighting],
    requested: Instant,
    reported: Instant,
) -> Round {
    let shows_marker = |s: &&Sighting| s.1 >= VISIBLE;
    let after = |s: &&Sighting| s.0 > reported;
    let last_marker = display.iter().rfind(shows_marker).map(|s| s.0);
    let leaks: Vec<_> = display.iter().filter(after).filter(shows_marker).collect();
    Round {
        lock_ms: reported.duration_since(requested).as_millis(),
        display_leaks: leaks.len(),
        last_leak_ms: leaks
            .last()
            .map_or(0, |s| s.0.duration_since(reported).as_millis()),
        filtered_first_ms: filtered
            .first()
            .map(|s| s.0.duration_since(requested).as_millis()),
        filtered_frames: filtered.len(),
        filtered_leaks: filtered.iter().filter(shows_marker).count(),
        filtered_overlap: filtered.iter().filter(|s| Some(s.0) < last_marker).count(),
    }
}

fn totals(rounds: &[Round]) -> String {
    let spread = |mut values: Vec<u128>| {
        values.sort_unstable();
        (
            values.get(values.len() / 2).copied(),
            values.last().copied(),
        )
    };
    format!(
        "total: rounds={} lock ms (median, worst)={:?}; display leaks={} last at {:?} ms; lock \
         screen capture: leaks={} of {} frames, {} during display leaks, first frame ms (median, \
         worst)={:?}, rounds without a frame={}",
        rounds.len(),
        spread(rounds.iter().map(|r| r.lock_ms).collect()),
        rounds.iter().map(|r| r.display_leaks).sum::<usize>(),
        rounds.iter().map(|r| r.last_leak_ms).max(),
        rounds.iter().map(|r| r.filtered_leaks).sum::<usize>(),
        rounds.iter().map(|r| r.filtered_frames).sum::<usize>(),
        rounds.iter().map(|r| r.filtered_overlap).sum::<usize>(),
        spread(rounds.iter().filter_map(|r| r.filtered_first_ms).collect()),
        rounds.iter().filter(|r| r.filtered_frames == 0).count(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measures_leaks_and_overlap() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let display = [(at(50), 0.25), (at(120), 0.2), (at(140), 0.0)];
        let filtered = [(at(110), 0.25), (at(115), 0.0), (at(130), 0.0)];
        let round = measure(&display, &filtered, start, at(100));
        let expected = Round {
            lock_ms: 100,
            display_leaks: 1,
            last_leak_ms: 20,
            filtered_first_ms: Some(110),
            filtered_frames: 3,
            filtered_leaks: 1,
            filtered_overlap: 2,
        };
        assert_eq!(round, expected);
    }

    #[test]
    fn shipped_config_loads() {
        let text = include_str!("../config/s8.yaml");
        let config: Config = serde_saphyr::from_str(text).unwrap();
        assert!(config.password_file.is_some());
    }
}
