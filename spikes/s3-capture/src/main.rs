//! S3 spike (throwaway): how well does ScreenCaptureKit work on a Mac without a monitor?
//!
//! Usage: `s3-capture <config.yaml>`.

mod analysis;
mod config;
mod mac;

use std::{
    env,
    error::Error,
    fmt::Display,
    fs::{self, File, OpenOptions},
    io::Write,
    time::{SystemTime, UNIX_EPOCH},
};

use analysis::{delays, summary};
use config::Config;
use mac::{Capture, TestWindow, Virtual};
use s7_login::mac::{Screen, screen_state};

/// Let a new display or window settle before measuring.
const SETTLE: f64 = 2.0;
/// Longer than any sensible delay. Varied a little, so changes do not line up with the refresh.
const BETWEEN_CHANGES: f64 = 0.25;

fn main() -> Result<(), Box<dyn Error>> {
    let path = env::args()
        .nth(1)
        .ok_or("usage: s3-capture <config.yaml>")?;
    let config: Config = serde_saphyr::from_str(&fs::read_to_string(path)?)?;
    if env::var("USER")? != config.user {
        return Err(format!("this only runs as {}", config.user).into());
    }
    let seconds = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let name = format!("capture-{seconds}.txt");
    let file = OpenOptions::new()
        .create_new(true)
        .append(true)
        .open(config.output_dir.join(name))?;
    let mut log = Log(file);
    let result = run(&config, &mut log);
    match &result {
        Ok(()) => log.line("finished")?,
        Err(e) => log.line(format!("stopped: {e}"))?,
    }
    result
}

struct Log(File);

impl Log {
    fn line(&mut self, text: impl Display) -> std::io::Result<()> {
        writeln!(self.0, "{text}")
    }
}

fn run(config: &Config, log: &mut Log) -> Result<(), Box<dyn Error>> {
    if screen_state() != Screen::Unlocked {
        return Err("the screen is locked".into());
    }
    if !mac::may_capture() {
        return Err(
            "waiting for the Screen Recording permission; run again after allowing it".into(),
        );
    }
    let physical = mac::displays()?;
    log.line(format!("displays at the start: {physical:?}"))?;
    if config.physical {
        for display in &physical {
            measure("physical", *display, config, log)?;
        }
    }
    for wanted in &config.virtual_displays {
        match Virtual::create(wanted) {
            Ok(made) => {
                mac::wait(SETTLE);
                log.line(format!("displays now: {:?}", mac::displays()?))?;
                if let Err(e) = measure(&wanted.name, made.id, config, log) {
                    log.line(format!("{}: {e}", wanted.name))?;
                }
            }
            Err(e) => log.line(format!("{}: {e}", wanted.name))?,
        }
        mac::wait(SETTLE);
    }
    log.line(format!("displays at the end: {:?}", mac::displays()?))?;
    Ok(())
}

fn measure(name: &str, display: u32, config: &Config, log: &mut Log) -> Result<(), Box<dyn Error>> {
    let modes = mac::modes(display);
    log.line(format!(
        "\n== {name}, display {display}, {} modes",
        modes.len()
    ))?;
    log.line(format!("modes, current first: {}", modes.join(" ")))?;
    let window = TestWindow::show(display)?;
    mac::wait(SETTLE);

    let capture = Capture::start(display, config.fps, true)?;
    mac::wait(SETTLE);
    capture.restart_counting();
    mac::wait(config.static_seconds);
    let still = capture.stop()?;
    let changed: u64 = still.frames.iter().map(|f| f.change.changed).sum();
    log.line(format!(
        "static {} s: {} new frames with {changed} changed pixels, {} idle, {} other",
        config.static_seconds,
        still.frames.len(),
        still.idle,
        still.other
    ))?;

    let capture = Capture::start(display, config.fps, false)?;
    let mut changes = Vec::new();
    for i in 0..config.delay_samples {
        mac::wait(BETWEEN_CHANGES + (i % 10) as f64 * 0.0037);
        let light = i % 2 == 0;
        changes.push((window.paint(light), light));
    }
    mac::wait(BETWEEN_CHANGES);
    let seen = capture.stop()?.frames;
    let arrivals: Vec<_> = seen.iter().map(|f| (f.arrived, f.light)).collect();
    let found = delays(&changes, &arrivals);
    log.line(format!(
        "delay from drawing to our callback: {}, {} of {} seen",
        summary(found.iter().copied()),
        found.len(),
        changes.len()
    ))?;
    window.paint(false);

    window.start_motion();
    for compare in [false, true] {
        let capture = Capture::start(display, config.fps, compare)?;
        mac::wait(SETTLE);
        capture.restart_counting();
        mac::wait(config.motion_seconds);
        let moving = capture.stop()?;
        let frames = &moving.frames;
        let gaps = frames.windows(2).map(|f| f[1].displayed - f[0].displayed);
        log.line(format!(
            "motion{}: {:.1} fps, {} idle, {} other; between frames {}; shown to callback {}",
            if compare { " while comparing" } else { "" },
            frames.len() as f64 / config.motion_seconds,
            moving.idle,
            moving.other,
            summary(gaps),
            summary(frames.iter().map(|f| f.arrived - f.displayed)),
        ))?;
        if compare {
            let sum = |value: fn(&mac::Seen) -> u64| frames.iter().map(value).sum::<u64>();
            let (changed, reported) = (sum(|f| f.change.changed), sum(|f| f.change.reported));
            log.line(format!(
                "dirty rectangles: {} missed pixels in {} of {} frames; {} changed per frame; \
                 reported area is {:.2}x that, in {} rectangles per frame at most",
                sum(|f| f.change.missed),
                frames.iter().filter(|f| f.change.missed > 0).count(),
                frames.len(),
                changed / (frames.len() as u64).max(1),
                reported as f64 / changed as f64,
                frames.iter().map(|f| f.areas).max().unwrap_or(0),
            ))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shipped_config_loads() {
        let config: Config = serde_saphyr::from_str(include_str!("../config/s3.yaml")).unwrap();
        assert!(config.physical && !config.virtual_displays.is_empty());
    }
}
