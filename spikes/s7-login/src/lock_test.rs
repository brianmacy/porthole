//! S8 spike (throwaway): how fast does the screen lock, and do unlocked frames leak afterwards?
//!
//! A magenta window stands in for private desktop content. Two captures run side by side: the whole
//! display, and only the lock screen's own windows. No picture is saved.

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
    lock: bool,
    password_file: Option<PathBuf>,
    once_file: Option<PathBuf>,
    finished_file: Option<PathBuf>,
    fps: i32,
    capture_width: usize,
    unlocked_wait_ms: u64,
    lock_timeout_ms: u64,
    watch_ms: u64,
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
    /// Lock screen capture: frames showing the marker at any time, frames in total, and frames
    /// after the lock report.
    filtered_leaks: usize,
    filtered_frames: usize,
    filtered_after: usize,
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
            if config.lock
                && number < config.rounds
                && let Some(password) = &password
            {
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
    let filtered = Capture::start(config.capture_width, config.fps, Scope::LoginWindow)?;
    marker.keep_visible(Duration::from_millis(config.unlocked_wait_ms));
    if display
        .delivered()
        .sightings
        .last()
        .is_none_or(|s| s.1 < VISIBLE)
    {
        return Err("the marker never appeared in the display capture".into());
    }

    let requested = Instant::now();
    if config.lock {
        mac::press_lock_shortcut()?;
        wait_for(
            Screen::Locked,
            Duration::from_millis(config.lock_timeout_ms),
        )?;
    }
    let reported = Instant::now();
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
    let leaks: Vec<_> = display.iter().filter(after).filter(shows_marker).collect();
    Round {
        lock_ms: reported.duration_since(requested).as_millis(),
        display_leaks: leaks.len(),
        last_leak_ms: leaks
            .last()
            .map_or(0, |s| s.0.duration_since(reported).as_millis()),
        filtered_leaks: filtered.iter().filter(shows_marker).count(),
        filtered_frames: filtered.len(),
        filtered_after: filtered.iter().filter(after).count(),
    }
}

fn totals(rounds: &[Round]) -> String {
    let mut lock_ms: Vec<_> = rounds.iter().map(|r| r.lock_ms).collect();
    lock_ms.sort_unstable();
    format!(
        "total: rounds={} lock ms median={:?} worst={:?}; display leaks={} last at {:?} ms; \
         lock screen capture leaks={} of {} frames, rounds without a frame after the lock={}",
        rounds.len(),
        lock_ms.get(lock_ms.len() / 2),
        lock_ms.last(),
        rounds.iter().map(|r| r.display_leaks).sum::<usize>(),
        rounds.iter().map(|r| r.last_leak_ms).max(),
        rounds.iter().map(|r| r.filtered_leaks).sum::<usize>(),
        rounds.iter().map(|r| r.filtered_frames).sum::<usize>(),
        rounds.iter().filter(|r| r.filtered_after == 0).count(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filtered_capture_counts_marker_frames_from_before_the_lock_too() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let display = [(at(50), 0.25), (at(120), 0.2), (at(140), 0.0)];
        let filtered = [(at(50), 0.25), (at(60), 0.0), (at(130), 0.0)];
        let round = measure(&display, &filtered, start, at(100));
        let expected = Round {
            lock_ms: 100,
            display_leaks: 1,
            last_leak_ms: 20,
            filtered_leaks: 1,
            filtered_frames: 3,
            filtered_after: 1,
        };
        assert_eq!(round, expected);
    }

    #[test]
    fn shipped_config_loads() {
        let text = include_str!("../config/s8.yaml");
        let config: Config = serde_saphyr::from_str(text).unwrap();
        assert!(config.lock && config.password_file.is_some());

        let text = include_str!("../config/s8-filter-check.yaml");
        let config: Config = serde_saphyr::from_str(text).unwrap();
        assert!(!config.lock && config.password_file.is_none());
    }
}
