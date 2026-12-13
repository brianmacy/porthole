//! S7 spike (throwaway): can a LaunchAgent see and operate the login page and lock screen?
//!
//! Usage: `s7-login run <config.yaml>`, `s7-login lock-test <config.yaml>` (spike S8) or
//! `s7-login request-permissions`.

mod config;
mod image;
mod lock_test;
mod mac;

use std::{
    env,
    error::Error,
    fs::{self, File, OpenOptions},
    io::Write,
    path::Path,
    process, thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use config::{Config, Step};
use image::Frame;
use mac::{Capture, Scope, Screen};

const POLL: Duration = Duration::from_millis(250);
const RETRY: Duration = Duration::from_secs(3);
/// Let a new screen finish appearing, so snapshots never show what was there before it.
const SCREEN_SETTLE: Duration = Duration::from_secs(3);
/// Run the steps after this long even if no frame has arrived, to test input on its own.
const FRAME_WAIT: Duration = Duration::from_secs(12);

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["run", path] => Probe::new(Config::load(Path::new(path))?)?.run(),
        ["lock-test", path] => lock_test::run(Path::new(path)),
        ["request-permissions"] => {
            let granted = mac::request_permissions();
            println!("screen={} input={}", granted.screen, granted.input);
            Ok(())
        }
        _ => Err(
            "usage: s7-login run <config.yaml> | lock-test <config.yaml> | request-permissions"
                .into(),
        ),
    }
}

struct Probe {
    config: Config,
    log: File,
    capture: Option<Capture>,
}

impl Probe {
    fn new(config: Config) -> Result<Self, Box<dyn Error>> {
        fs::create_dir_all(&config.output_dir)?;
        let path = config.output_dir.join(format!("log-{}.txt", process::id()));
        let log = OpenOptions::new().create(true).append(true).open(path)?;
        Ok(Self {
            config,
            log,
            capture: None,
        })
    }

    fn note(&mut self, text: &str) -> Result<(), Box<dyn Error>> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
        writeln!(self.log, "{now} {text}")?;
        eprintln!("{now} {text}");
        Ok(())
    }

    fn run(mut self) -> Result<(), Box<dyn Error>> {
        let granted = mac::permissions();
        self.note(&format!(
            "start euid={} permissions: screen={} input={}",
            mac::effective_uid(),
            granted.screen,
            granted.input
        ))?;

        let started = Instant::now();
        let mut screen = None;
        let mut entered = started;
        let mut steps_done = false;
        let mut restarted = false;
        let mut last_stats = started;
        let mut next_try = started;

        while self.config.run_seconds == 0
            || started.elapsed() < Duration::from_secs(self.config.run_seconds)
        {
            let now = mac::screen_state();
            if screen != Some(now) {
                self.note(&format!(
                    "screen={now:?} session={}",
                    mac::describe_session()
                ))?;
                screen = Some(now);
                entered = Instant::now();
                steps_done = false;
                restarted = false;
                if let Some(capture) = &self.capture {
                    capture.delivered().latest = None;
                }
            }
            if !restarted
                && entered.elapsed() > SCREEN_SETTLE
                && self.capture.is_some()
                && self.latest().is_none()
            {
                restarted = true;
                self.note("no frame since the screen changed; restarting capture")?;
                if let Some(Err(error)) = self.capture.take().map(Capture::stop) {
                    self.note(&error)?;
                }
            }

            let stopped = self
                .capture
                .as_ref()
                .and_then(|c| c.delivered().stopped.clone());
            if let Some(reason) = stopped {
                self.note(&format!("capture stopped by macOS: {reason}"))?;
                self.capture = None;
            }
            if self.capture.is_none() && Instant::now() >= next_try {
                match Capture::start(self.config.capture_width, self.config.fps, Scope::Display) {
                    Ok(capture) => {
                        self.note(&format!("capturing {}x{}", capture.width, capture.height))?;
                        self.capture = Some(capture);
                    }
                    Err(error) => {
                        self.note(&format!("capture failed: {error}"))?;
                        next_try = Instant::now() + RETRY;
                    }
                }
            }

            let ready = entered.elapsed() > SCREEN_SETTLE && self.latest().is_some()
                || entered.elapsed() > FRAME_WAIT;
            if !steps_done && ready && matches!(now, Screen::LoginPage | Screen::Locked) {
                steps_done = true;
                self.run_steps(now)?;
            }

            if last_stats.elapsed() >= Duration::from_secs(self.config.stats_every_seconds) {
                last_stats = Instant::now();
                self.stats()?;
            }
            thread::sleep(POLL);
        }

        self.stats()?;
        if let Some(capture) = self.capture.take() {
            capture.stop()?;
        }
        self.note("finished")
    }

    fn latest(&self) -> Option<Frame> {
        self.capture.as_ref()?.delivered().latest.clone()
    }

    fn stats(&mut self) -> Result<(), Box<dyn Error>> {
        let Some(capture) = &self.capture else {
            return self.note("stats: not capturing");
        };
        let line = {
            let mut seen = capture.delivered();
            let bad_frame = seen.bad_frame.take();
            format!(
                "stats: complete={} idle={} other={} content={:.3} bad_frame={:?}",
                seen.complete,
                seen.idle,
                seen.other,
                seen.latest.as_ref().map_or(0.0, Frame::content_ratio),
                bad_frame
            )
        };
        self.note(&line)
    }

    fn run_steps(&mut self, screen: Screen) -> Result<(), Box<dyn Error>> {
        if screen == Screen::LoginPage
            && let Some(file) = &self.config.login_after_file
            && !file.try_exists()?
        {
            return self.note("login page steps are not due yet; skipping");
        }
        if screen == Screen::LoginPage
            && let Some(file) = &self.config.login_once_file
            && !config::claim(file)?
        {
            return self.note("login page steps already ran once; skipping");
        }
        let steps = std::mem::take(match screen {
            Screen::LoginPage => &mut self.config.on_login_page,
            _ => &mut self.config.on_lock_screen,
        });
        for step in &steps {
            let before = self.latest();
            let outcome = self.run_step(step, screen);
            thread::sleep(Duration::from_millis(self.config.settle_ms));
            let changed = match (self.latest(), before) {
                (Some(after), Some(before)) => after.diff_ratio(&before),
                _ => None,
            };
            let outcome = outcome.unwrap_or_else(|e| format!("FAILED: {e}"));
            self.note(&format!(
                "step {step:?}: {outcome}; pixels changed={changed:?}"
            ))?;
        }
        *match screen {
            Screen::LoginPage => &mut self.config.on_login_page,
            _ => &mut self.config.on_lock_screen,
        } = steps;
        Ok(())
    }

    fn run_step(&mut self, step: &Step, screen: Screen) -> Result<String, Box<dyn Error>> {
        match step {
            Step::Snapshot(name) => {
                let frame = self.latest().ok_or("no frame captured")?;
                let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
                let file = format!("{now}-{screen:?}-{name}.png");
                frame.write_png(&self.config.output_dir.join(&file))?;
                return Ok(format!("{file} content={:.3}", frame.content_ratio()));
            }
            Step::Move(spot) => mac::move_pointer(*spot)?,
            Step::Click(spot) => mac::click(*spot)?,
            Step::Keys(text) => mac::type_keys(&config::key_codes(text)?)?,
            Step::Press(key) => mac::press_key(key.code())?,
            Step::TypeFile(path) => {
                mac::type_keys(&config::key_codes(&config::first_line(path)?)?)?;
            }
            Step::WaitMs(ms) => thread::sleep(Duration::from_millis(*ms)),
        }
        if let Step::Move(spot) | Step::Click(spot) = step {
            thread::sleep(POLL);
            return Ok(format!(
                "pointer off by {:.1} pt",
                mac::pointer_error(*spot)?
            ));
        }
        Ok("sent".into())
    }
}
