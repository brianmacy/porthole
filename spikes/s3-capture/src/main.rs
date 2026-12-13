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

use analysis::{delays, percentile, summary};
use config::{Config, VirtualDisplay};
use mac::{Capture, Seen, TestWindow, Virtual};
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
    mac::start_app()?;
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
                mac::wait(SETTLE)?;
                log.line(format!("displays now: {:?}", mac::displays()?))?;
                if let Err(e) = measure_virtual(&made, wanted, &physical, config, log) {
                    log.line(format!("{}: {e}", wanted.name))?;
                }
            }
            Err(e) => log.line(format!("{}: {e}", wanted.name))?,
        }
        mac::wait(SETTLE)?;
    }
    log.line(format!("displays at the end: {:?}", mac::displays()?))?;
    Ok(())
}

fn measure_virtual(
    made: &Virtual,
    wanted: &VirtualDisplay,
    physical: &[u32],
    config: &Config,
    log: &mut Log,
) -> Result<(), Box<dyn Error>> {
    made.select_mode(wanted)?;
    if wanted.mirrored {
        made.mirror_on(physical)?;
    }
    mac::wait(SETTLE)?;
    let mirrored = made.is_mirrored_on(physical);
    log.line(format!(
        "{}: mirrored {mirrored}, displays {:?}",
        wanted.name,
        mac::displays()?
    ))?;
    measure(&wanted.name, made.id, config, log)?;
    if made.is_mirrored_on(physical) != mirrored {
        return Err("mirroring changed during the run".into());
    }
    Ok(())
}

fn measure(name: &str, display: u32, config: &Config, log: &mut Log) -> Result<(), Box<dyn Error>> {
    let modes = mac::modes(display);
    log.line(format!(
        "\n== {name}, display {display}, {} modes",
        modes.len()
    ))?;
    log.line(format!("modes, current first: {}", modes.join(" ")))?;
    let window = TestWindow::show(display, false)?;
    small_changes(&window, "ordinary window", display, config, log)?;
    drop(window);

    let window = TestWindow::show(display, true)?;
    mac::wait(SETTLE)?;

    let capture = Capture::start(display, 0, true)?;
    mac::wait(SETTLE)?;
    capture.restart_counting();
    mac::wait(config.static_seconds)?;
    let still = capture.stop()?;
    log.line(format!(
        "static {} s: {} new frames with {} changed pixels, {} idle, {} other",
        config.static_seconds,
        still.frames.len(),
        sum(&still.frames, |f| f.change.changed),
        still.idle,
        still.other
    ))?;

    small_changes(&window, "covering window", display, config, log)?;

    for fps in &config.fps {
        let capture = Capture::start(display, *fps, false)?;
        let mut changes = Vec::new();
        for i in 0..config.delay_samples {
            mac::wait(BETWEEN_CHANGES + (i % 10) as f64 * 0.0037)?;
            let light = i % 2 == 0;
            changes.push((window.paint(light), light));
        }
        mac::wait(BETWEEN_CHANGES)?;
        let seen = capture.stop()?.frames;
        let arrivals: Vec<_> = seen.iter().map(|f| (f.arrived, f.light)).collect();
        let found = delays(&changes, &arrivals);
        log.line(format!(
            "limit {fps}: delay from drawing to our callback: {}, {} of {} seen",
            summary(found.iter().copied()),
            found.len(),
            changes.len()
        ))?;
    }
    window.paint(false);

    window.start_motion();
    let mut tests: Vec<_> = config.fps.iter().map(|fps| (*fps, false)).collect();
    tests.push((0, true));
    for (fps, compare) in tests {
        let capture = Capture::start(display, fps, compare)?;
        mac::wait(SETTLE)?;
        capture.restart_counting();
        mac::wait(config.motion_seconds)?;
        let moving = capture.stop()?;
        let frames = &moving.frames;
        let gaps = frames.windows(2).map(|f| f[1].displayed - f[0].displayed);
        log.line(format!(
            "limit {fps}, motion{}: {:.1} fps, {} idle, {} other; between frames {}; shown to callback {}",
            if compare { " while comparing" } else { "" },
            frames.len() as f64 / config.motion_seconds,
            moving.idle,
            moving.other,
            summary(gaps),
            summary(frames.iter().map(|f| f.arrived - f.displayed)),
        ))?;
        if compare {
            log_areas("motion", frames, log)?;
        }
    }
    Ok(())
}

fn small_changes(
    window: &TestWindow,
    name: &str,
    display: u32,
    config: &Config,
    log: &mut Log,
) -> Result<(), Box<dyn Error>> {
    for count in [1, 2] {
        let squares = window.corner_squares(count);
        mac::wait(SETTLE)?;
        let capture = Capture::start(display, 0, true)?;
        mac::wait(SETTLE)?;
        capture.restart_counting();
        for i in 0..config.delay_samples {
            mac::paint(&squares, i % 2 == 0);
            mac::wait(BETWEEN_CHANGES)?;
        }
        let name = format!("{count} small square(s) changing, {name}");
        log_areas(&name, &capture.stop()?.frames, log)?;
    }
    Ok(())
}

fn sum(frames: &[Seen], value: fn(&Seen) -> u64) -> u64 {
    frames.iter().map(value).sum()
}

fn log_areas(name: &str, frames: &[Seen], log: &mut Log) -> std::io::Result<()> {
    for (i, frame) in frames
        .iter()
        .enumerate()
        .filter(|(_, f)| f.change.missed > 0)
    {
        let gap = |other: Option<&Seen>| other.map(|o| (o.displayed - frame.displayed) * 1000.0);
        log.line(format!(
            "missed, frame {i}: {:?}, {} areas, skipped {:?}, previous and next shown {:.1?} and {:.1?} ms away",
            frame.change,
            frame.areas,
            frame.skipped,
            i.checked_sub(1).and_then(|p| gap(frames.get(p))),
            gap(frames.get(i + 1)),
        ))?;
    }
    let typical = |value: fn(&Seen) -> u64| {
        let mut values: Vec<f64> = frames.iter().map(|f| value(f) as f64).collect();
        percentile(&mut values, 50)
    };
    log.line(format!(
        "areas, {name}: {} missed pixels in {} of {} frames; typically {} pixels \
         changed and {} reported, in {} rectangles; {} rectangles at most",
        sum(frames, |f| f.change.missed),
        frames.iter().filter(|f| f.change.missed > 0).count(),
        frames.len(),
        typical(|f| f.change.changed),
        typical(|f| f.change.reported),
        typical(|f| f.areas as u64),
        frames.iter().map(|f| f.areas).max().unwrap_or(0),
    ))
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
