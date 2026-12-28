//! Shows an area as a video for as long as it changes faster than the connection can take it exactly. See ADR 0006.

use std::{
    sync::mpsc::{Receiver, TryRecvError, channel},
    thread,
};

use anyhow::{Context, Result, bail};
use engine::{Frame, Motion, Rect};
use mac_sys::{capture::Pixels, video::Encoder};
use tracing::{info, warn};

/// A video ends when nothing in it has changed for so many seconds.
pub const REST: f64 = 0.25;
/// How much of the connection a video takes.
const SHARE: f64 = 0.8;
/// It also ends when exact pixels would take less than this share. They have to take more than all of it before it begins.
const EASY: f64 = 0.5;
/// The bit rate follows the connection in steps of at least this much.
const STEP: f64 = 0.05;
/// The first time that the encoder fails, everything is exact for so many seconds. Each time after that it is twice as long, up to the
/// second number, until it has made a picture again.
const PAUSE: (f64, f64) = (2.0, 300.0);
/// Another area only takes over after so many seconds, so that it does not go back and forth.
const STAY: f64 = 1.0;

/// What the pipeline knows about the newest picture.
pub struct Now {
    /// On the clock of [`mac_sys::now`].
    pub time: f64,
    /// Bytes per second that reach the viewer, or 0 if there must be no video.
    pub speed: u64,
}

struct Running {
    area: Rect,
    encoder: Encoder,
    /// In bytes per second.
    speed: f64,
    since: f64,
    /// Its first picture has not been sent yet.
    fresh: bool,
}

/// An encoder takes a while to make, and exact pictures go on until it is there.
struct Starting {
    area: Rect,
    encoder: Receiver<Result<Encoder>>,
}

impl Starting {
    fn new(area: Rect, speed: u64) -> Result<Self> {
        let (send, encoder) = channel();
        let bits = bits(speed as f64 * SHARE);
        thread::Builder::new()
            .name("video encoder".to_owned())
            .spawn(move || {
                // Nobody listens when it is no longer wanted.
                let _ = send.send(Encoder::new(area.width, area.height, bits));
            })
            .context("start a thread")?;
        Ok(Self { area, encoder })
    }
}

/// The video, if there is one.
#[derive(Default)]
pub struct Film {
    running: Option<Running>,
    starting: Option<Starting>,
    /// What is over, until [`Film::follow`]. An encoder can take long to end.
    over: Vec<(Option<Running>, Option<Starting>)>,
    /// Since the encoder has failed: until when there is no video, and for how many seconds that was.
    pause: Option<(f64, f64)>,
}

impl Film {
    /// The area that is a video.
    pub fn area(&self) -> Option<Rect> {
        self.running.as_ref().map(|it| it.area)
    }

    /// Begins or ends the video if it is time. `exactly` is how many bytes an area takes without one. Never waits for an encoder,
    /// so this may hold up others.
    pub fn direct(&mut self, now: &Now, motion: &Motion, exactly: impl Fn(&Rect) -> usize) {
        if now.speed == 0 {
            self.end();
            return;
        }
        // Which share of the connection an area would take without a video.
        let load = |area: &Rect| {
            let each_second = motion.changes(area, REST, now.time) as f64 / REST;
            exactly(area) as f64 * each_second / now.speed as f64
        };
        if let Some(running) = &self.running {
            let area = &running.area;
            let easy = load(area) < EASY;
            if motion.rests(area, REST, now.time) || easy {
                info!(easy, seconds = now.time - running.since, "the video ends");
                self.end();
            }
        }
        if let Err(e) = self.start(now, motion, load) {
            self.fail(&e, now.time);
        }
    }

    /// Makes an encoder if there should be a video soon or elsewhere, and begins with it once it is ready and certain.
    fn start(&mut self, now: &Now, motion: &Motion, load: impl Fn(&Rect) -> f64) -> Result<()> {
        if self.pause.is_some_and(|(until, _)| now.time < until) {
            return Ok(());
        }
        let wanted = match &self.running {
            None => motion.soon(now.time).filter(|area| load(area) > 1.0),
            Some(running) if now.time - running.since > STAY => {
                let busiest = motion.busiest(now.time);
                busiest.filter(|area| is_elsewhere(area, &running.area))
            }
            Some(_) => None,
        };
        let Some(wanted) = wanted else {
            let starting = self.starting.take();
            self.over.push((None, starting));
            return Ok(());
        };
        let old = |it: &mut Starting| is_elsewhere(&wanted, &it.area);
        let old = self.starting.take_if(old);
        self.over.push((None, old));
        let Some(starting) = self.starting.take() else {
            self.starting = Some(Starting::new(wanted, now.speed)?);
            return Ok(());
        };
        let certain = self.running.is_some() || motion.area(now.time).is_some();
        let made = certain.then(|| starting.encoder.try_recv());
        match made {
            None | Some(Err(TryRecvError::Empty)) => self.starting = Some(starting),
            Some(Err(TryRecvError::Disconnected)) => bail!("making a video encoder has crashed"),
            Some(Ok(encoder)) => {
                let encoder = encoder?;
                let area = starting.area;
                info!(?area, speed_kb = now.speed / 1000, "a video begins");
                let new = Running {
                    area,
                    encoder,
                    speed: 0.0,
                    since: now.time,
                    fresh: true,
                };
                let old = self.running.replace(new);
                self.over.push((old, None));
            }
        }
        Ok(())
    }

    /// Everything is exact for a while.
    fn fail(&mut self, e: &anyhow::Error, now: f64) {
        let (first, longest) = PAUSE;
        let seconds = self
            .pause
            .map_or(first, |(_, last)| longest.min(last * 2.0));
        warn!(seconds, "no video for a while: {e:#}");
        self.pause = Some((now + seconds, seconds));
        self.end();
    }

    fn end(&mut self) {
        self.over.push((self.running.take(), self.starting.take()));
    }

    /// Sets the bit rate, and lets go of what is over. Nothing may wait for this, because an encoder can hang.
    pub fn follow(&mut self, now: &Now) {
        self.over.clear();
        let Some(running) = &mut self.running else {
            return;
        };
        let speed = now.speed as f64 * SHARE;
        if (speed - running.speed).abs() > running.speed * STEP {
            // The video goes on as it was. Not tried again before there is another speed.
            if let Err(e) = running.encoder.set_speed(bits(speed)) {
                warn!(speed, "the video keeps its speed: {e:#}");
            }
            running.speed = speed;
        }
    }

    /// The next picture of the video, if there is one and it has `changed`.
    pub fn picture(
        &mut self,
        frame: &Frame<'_>,
        time: f64,
        changed: impl FnOnce(&Rect) -> bool,
    ) -> Result<Option<(Rect, Vec<u8>)>> {
        let Some(running) = &mut self.running else {
            return Ok(None);
        };
        let area = running.area;
        if !running.fresh && !changed(&area) {
            return Ok(None);
        }
        let (bytes, stride) = frame
            .part(&area)
            .context("the video is outside the screen")?;
        let pixels = Pixels {
            bytes,
            stride,
            width: area.width,
            height: area.height,
        };
        match running.encoder.encode(pixels, time) {
            Ok(body) => {
                running.fresh &= body.is_none();
                if body.is_some() {
                    self.pause = None;
                }
                Ok(body.map(|body| (area, body)))
            }
            Err(e) => {
                self.fail(&e, mac_sys::now());
                Ok(None)
            }
        }
    }
}

fn bits(bytes_per_second: f64) -> u64 {
    (bytes_per_second * 8.0) as u64
}

/// Whether `new` reaches out of `old`, or needs less than half of it.
fn is_elsewhere(new: &Rect, old: &Rect) -> bool {
    let inside = new.x >= old.x
        && new.y >= old.y
        && new.x + new.width <= old.x + old.width
        && new.y + new.height <= old.y + old.height;
    !inside || new.width * new.height * 2 < old.width * old.height
}

#[cfg(test)]
mod tests {
    use engine::Dirty;
    use proto::Size;

    use super::*;

    const AREA: Rect = Rect {
        x: 128,
        y: 64,
        width: 512,
        height: 512,
    };

    /// Something moves in [`AREA`] until it should be a video. Returns when that is.
    fn moving(motion: &mut Motion) -> f64 {
        let mut time = 0.0;
        while motion.area(time).is_none() {
            time += 1.0 / 30.0;
            assert!(time < 1.0, "no area for a video");
            motion.changed(&Dirty::In(vec![AREA]), time);
            motion.sent(true, time);
        }
        time
    }

    /// As when the thread that makes it panics.
    #[test]
    fn without_an_encoder_everything_stays_exact_for_a_while() {
        let mut motion = Motion::new(Size::new(1280, 800).unwrap());
        let time = moving(&mut motion);
        let mut film = Film::default();
        let speed = 1_000_000;
        // Each time for longer.
        for seconds in [2.0, 4.0] {
            let (_, encoder) = channel();
            film.starting = Some(Starting {
                area: AREA,
                encoder,
            });
            film.pause = film.pause.map(|(_, seconds)| (time, seconds));
            for _ in 0..2 {
                film.direct(&Now { time, speed }, &motion, |_| 1_000_000);
                assert_eq!(film.pause, Some((time + seconds, seconds)));
                assert!(film.starting.is_none() && film.area().is_none());
            }
        }
        // Then it tries again.
        film.pause = Some((time, 4.0));
        film.direct(&Now { time, speed }, &motion, |_| 1_000_000);
        assert!(film.starting.is_some());
    }

    /// The viewer may say any speed. `Encoder` keeps to what a video needs.
    #[test]
    fn no_speed_ends_the_video() {
        // Not every Mac that tests has the hardware.
        let encoder = match Encoder::new(AREA.width, AREA.height, 8_000_000) {
            Ok(encoder) => encoder,
            Err(e) => return eprintln!("skipped: {e:#}"),
        };
        let mut film = Film {
            running: Some(Running {
                area: AREA,
                encoder,
                speed: 1_000_000.0,
                since: 0.0,
                fresh: true,
            }),
            ..Film::default()
        };
        let bytes = vec![90; 1280 * 800 * 4];
        let frame = Frame::new(&bytes, 1280 * 4, 1280, 800).unwrap();
        for (step, speed) in [3_000_000_000, 1, u64::MAX, 2_000_000]
            .into_iter()
            .enumerate()
        {
            let time = step as f64 / 60.0;
            film.follow(&Now { time, speed });
            let picture = film.picture(&frame, time, |_| true).unwrap();
            assert!(picture.is_some(), "no picture at {speed}");
            assert!(film.pause.is_none());
        }
    }
}
