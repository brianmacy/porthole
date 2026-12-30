//! Turns pictures into updates, one at a time and only while there is room on the way to the viewer.

use std::{
    collections::VecDeque,
    mem,
    sync::{Condvar, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use anyhow::{Context, Result};
use engine::{Dirty, Flow, Frame, Motion, Rect, Sender, Sent};
use mac_sys::capture::{Area, Captured};
use proto::{FromAgent, Size, Update, Video};
use tokio::sync::mpsc::UnboundedSender;
use tracing::{debug, enabled, info, warn};

use crate::{
    film::{Film, Now},
    report::Report,
};

/// How often to log a fingerprint of the picture, which the viewer logs too.
pub const FINGERPRINT_EVERY: u64 = 100;
/// macOS says where a picture has changed. So often, in seconds, the whole picture is compared nevertheless, also once more after
/// the last change, so that nothing stays wrong for longer if macOS has left something out.
const CHECK_EVERY: f64 = 1.0;
/// Once macOS has left something out, every whole picture is compared until this long, in seconds, after the last such time.
const DOUBT: f64 = 5.0;
/// How often to see whether the video has to end, in seconds, while nothing changes.
const REST_CHECK: f64 = 0.05;
/// Areas that macOS has named this near to one that it left out, in pixels, are worth knowing.
const NEAR: usize = 64;

/// A picture that can be compared.
pub trait Picture {
    /// When it appeared on the screen.
    fn displayed(&self) -> f64;

    /// Where it may differ from the one before.
    fn dirty(&self) -> Dirty;

    /// Lets `look` see it.
    fn read<T>(&self, look: impl FnOnce(&Frame<'_>) -> T) -> Result<T>;
}

impl Picture for Captured {
    fn displayed(&self) -> f64 {
        self.displayed
    }

    fn dirty(&self) -> Dirty {
        let rect = |area: &Area| Rect {
            x: area.x,
            y: area.y,
            width: area.width,
            height: area.height,
        };
        self.dirty.as_ref().map_or(Dirty::Anywhere, |areas| {
            Dirty::In(areas.iter().map(rect).collect())
        })
    }

    fn read<T>(&self, look: impl FnOnce(&Frame<'_>) -> T) -> Result<T> {
        self.read(|pixels| {
            Frame::new(pixels.bytes, pixels.stride, pixels.width, pixels.height)
                .map(|frame| look(&frame))
        })?
        .context("the picture is incomplete")
    }
}

/// Holds only the newest picture, so nothing old is ever sent.
pub struct Pipeline<P> {
    state: Mutex<State<P>>,
    changed: Condvar,
}

struct State<P> {
    newest: Option<(P, f64)>,
    /// Where it differs from the last one that was compared.
    dirty: Dirty,
    /// Until when whole pictures are compared, because macOS has not said the truth about that.
    doubt: f64,
    /// Where it has not, and when we saw that. Only for the log.
    missed: Option<(Vec<Rect>, f64)>,
    /// What macOS has named since a whole picture was last compared. Only for the log.
    named: Dirty,
    /// When a whole picture was last compared.
    checked: f64,
    /// The last picture, if only parts of it were compared.
    unchecked: Option<P>,
    flow: Flow,
    /// Where the screen keeps changing, and how much of that the viewer shows.
    motion: Motion,
    /// The updates on the way that complete a picture: their numbers, and when the picture came.
    complete: VecDeque<(u64, f64)>,
    /// Bytes per second that reach the viewer, or 0 if that is not known. Only viewers that know video say it.
    speed: u64,
    /// The viewer cannot show video.
    no_video: bool,
    /// The area that is a video at the moment.
    film: Option<Rect>,
    report: Report,
    end: Option<Result<()>>,
}

impl<P> State<P> {
    /// macOS says that a new picture is `dirty`.
    fn hears(&mut self, dirty: &Dirty, now: f64) {
        self.named.add(dirty.clone());
        let Some((missed, since)) = &self.missed else {
            return;
        };
        let Dirty::In(areas) = dirty else { return };
        let later = now - since;
        if areas
            .iter()
            .any(|area| missed.iter().any(|it| it.is_near(area, 0)))
        {
            info!(later, "macOS names now what it had left out");
            self.missed = None;
        } else if now >= self.doubt {
            info!(later, "macOS has not named what it had left out");
            self.missed = None;
        }
    }

    /// A whole picture was compared, and macOS had left out `missed`.
    fn compared(&mut self, missed: &[Rect], now: f64) {
        let named = mem::replace(&mut self.named, Dirty::In(Vec::new()));
        if missed.is_empty() {
            return;
        }
        if now >= self.doubt {
            let near: Vec<_> = match named {
                Dirty::In(mut areas) => {
                    areas.retain(|area| missed.iter().any(|it| it.is_near(area, NEAR)));
                    areas
                }
                Dirty::Anywhere => Vec::new(),
            };
            warn!(
                ?missed,
                ?near,
                "macOS did not say that this has changed, so whole pictures are compared for a while"
            );
            self.missed = Some((missed.to_vec(), now));
        }
        self.doubt = now + DOUBT;
    }
}

/// What to do with a picture.
struct Work<P> {
    picture: P,
    arrived: f64,
    /// How much of it to send at once.
    piece: usize,
    dirty: Dirty,
    /// Compare all of it, although `dirty` says where to look.
    check: bool,
    now: Now,
}

impl<P: Picture> Pipeline<P> {
    /// Without a picture.
    pub fn new(size: Size, report: Report) -> Self {
        Self {
            state: Mutex::new(State {
                newest: None,
                dirty: Dirty::Anywhere,
                doubt: 0.0,
                missed: None,
                named: Dirty::In(Vec::new()),
                checked: 0.0,
                unchecked: None,
                flow: Flow::default(),
                motion: Motion::new(size),
                complete: VecDeque::new(),
                speed: 0,
                no_video: false,
                film: None,
                report,
                end: None,
            }),
            changed: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State<P>> {
        // Every change is complete before anything can panic.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Replaces a picture that was not sent yet.
    pub fn show(&self, picture: P) {
        let mut state = self.lock();
        state.report.captured();
        let (dirty, now) = (picture.dirty(), mac_sys::now());
        state.hears(&dirty, now);
        let way = state.flow.way();
        state.motion.changed(&dirty, way, now);
        state.dirty.add(dirty);
        state.newest = Some((picture, now));
        // Give it back to macOS.
        state.unchecked = None;
        self.changed.notify_one();
    }

    /// The viewer shows this update. Pictures reach it with `speed` bytes per second, or 0 if that is not known.
    pub fn shown(&self, sequence: u64, speed: u64) {
        let mut state = self.lock();
        let now = mac_sys::now();
        state.flow.shown(sequence, speed, now);
        // The viewer answers once for each picture that it shows, whatever arrived for that.
        let mut newest = None;
        while let Some((_, arrived)) = state.complete.pop_front_if(|(it, _)| *it <= sequence) {
            newest = Some(arrived);
        }
        if let Some(arrived) = newest {
            state.motion.shown(arrived);
        }
        let window = state.flow.window();
        state.report.shown(sequence, window, speed);
        state.speed = speed;
        self.changed.notify_one();
    }

    /// The viewer cannot show video, so everything is sent exactly from now on.
    pub fn no_video(&self) {
        // It may say so again and again.
        if !mem::replace(&mut self.lock().no_video, true) {
            warn!("the viewer cannot show video");
        }
        self.changed.notify_one();
    }

    /// Makes [`Pipeline::run`] return `result`.
    pub fn end(&self, result: Result<()>) {
        self.lock().end.get_or_insert(result);
        self.changed.notify_one();
    }

    /// The newest picture, or after a while without one the last picture once more, to check it.
    fn next(&self) -> Result<Option<Work<P>>> {
        let mut state = self.lock();
        loop {
            if let Some(result) = state.end.take() {
                return result.map(|()| None);
            }
            let now = mac_sys::now();
            let due = state.checked + CHECK_EVERY - now;
            // Then it has to become exact.
            let film_ends = state
                .film
                .is_some_and(|area| state.no_video || state.motion.ends(&area, now));
            // In how many seconds there is room.
            let room = match state.film {
                Some(_) => state.flow.next_picture(state.speed, now),
                None => state.flow.has_room(now).then_some(0.0),
            };
            if room.is_some_and(|wait| wait <= 0.0) {
                let newest = state.newest.take();
                let last = || Some((state.unchecked.take_if(|_| due <= 0.0 || film_ends)?, now));
                if let Some((picture, arrived)) = newest.or_else(last) {
                    let dirty = mem::replace(&mut state.dirty, Dirty::In(Vec::new()));
                    let check = due <= 0.0 || now < state.doubt;
                    if check || dirty == Dirty::Anywhere {
                        state.checked = now;
                    }
                    let speed = if state.no_video { 0 } else { state.speed };
                    return Ok(Some(Work {
                        now: Now { time: now, speed },
                        picture,
                        arrived,
                        piece: state.flow.piece(),
                        dirty,
                        check,
                    }));
                }
            }
            let room = room.filter(|wait| *wait > 0.0 && state.newest.is_some());
            let check = (state.unchecked.is_some() && due > 0.0).then(|| match state.film {
                Some(_) => due.min(REST_CHECK),
                None => due,
            });
            state = if let Some(due) = room.into_iter().chain(check).reduce(f64::min) {
                let due = Duration::from_secs_f64(due);
                let woken = self.changed.wait_timeout(state, due);
                woken.unwrap_or_else(PoisonError::into_inner).0
            } else {
                let woken = self.changed.wait(state);
                woken.unwrap_or_else(PoisonError::into_inner)
            };
        }
    }

    /// Sends pictures until [`Pipeline::end`].
    pub fn run(&self, size: Size, to_viewer: &UnboundedSender<FromAgent>) -> Result<()> {
        let mut sender = Sender::with_threads(size, mux::hurry)?;
        let mut film = Film::default();
        while let Some(work) = self.next()? {
            let Work {
                picture,
                arrived,
                piece,
                dirty,
                check,
                now,
            } = work;
            let started = mac_sys::now();
            let known = dirty != Dirty::Anywhere;
            let look = if check { &Dirty::Anywhere } else { &dirty };
            {
                let mut state = self.lock();
                film.direct(&now, &state.motion);
                if film.area() != state.film {
                    state.film = film.area();
                    sender.cover(state.film.as_ref());
                }
            }
            // Keys wait for whoever holds the state.
            film.follow(&now);
            let displayed = picture.displayed();
            // What is dirty counts for the check too.
            let sent = picture.read(|frame| {
                sender.suspect(&dirty);
                sender.update_in(frame, piece, look)
            })??;
            let left = sent.as_ref().is_some_and(|sent| sent.left > 0);
            let times = [displayed, arrived, started];
            {
                let mut state = self.lock();
                if check || !known {
                    let missed = sent.as_ref().map_or(&[][..], |sent| &sent.missed);
                    state.compared(if known { missed } else { &[] }, started);
                }
                if sent.is_none() {
                    // The viewer has all of it already.
                    state.motion.shown(arrived);
                }
            }
            // What is small goes first.
            if let Some(Sent { body, .. }) = sent {
                let sequence = self.count(body.len(), times);
                if !left {
                    self.lock().complete.push_back((sequence, arrived));
                }
                let body = body.into();
                let update = FromAgent::Update(Update { sequence, body });
                if to_viewer.send(update).is_err() {
                    // The session is over.
                    return Ok(());
                }
                if sequence.is_multiple_of(FINGERPRINT_EVERY) && enabled!(tracing::Level::DEBUG) {
                    debug!(sequence, fingerprint = sender.fingerprint());
                }
            }
            let changed = |area: &Rect| match &dirty {
                Dirty::Anywhere => true,
                Dirty::In(areas) => areas.iter().any(|it| it.is_near(area, 0)),
            };
            let next = picture.read(|frame| film.picture(frame, displayed, changed))??;
            if let Some((area, body)) = next {
                let sequence = self.count(body.len(), times);
                let edges = [area.x, area.y, area.width, area.height];
                let video = FromAgent::Video(Video {
                    sequence,
                    // A screen has at most 5120 pixels in each direction.
                    area: edges.map(|edge| edge as u16),
                    body: body.into(),
                });
                if to_viewer.send(video).is_err() {
                    return Ok(());
                }
            }
            let mut state = self.lock();
            if state.newest.is_some() {
                // Give it back to macOS.
                drop(picture);
            } else if left {
                // The rest comes from this one, unless there is a newer one by then.
                state.newest = Some((picture, arrived));
            } else if (known && !check) || state.film.is_some() {
                state.unchecked = Some(picture);
            }
        }
        Ok(())
    }

    /// Counts something of so many `bytes` that is about to be sent, and returns its number.
    fn count(&self, bytes: usize, times: [f64; 3]) -> u64 {
        let mut state = self.lock();
        let sequence = state.flow.send(bytes, mac_sys::now());
        state.report.sent(sequence, bytes, times);
        sequence
    }
}

#[cfg(test)]
mod tests {
    use std::{
        mem,
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        thread,
    };

    use engine::Receiver;
    use mac_sys::video::{Decoder, Encoder};
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

    use super::*;

    fn update(from: &mut UnboundedReceiver<FromAgent>) -> Update {
        match from.blocking_recv().unwrap() {
            FromAgent::Update(update) => update,
            other => panic!("{other:?}"),
        }
    }

    struct Plain {
        bytes: Vec<u8>,
        width: usize,
        height: usize,
        dirty: Dirty,
    }

    impl Plain {
        /// With a single color.
        fn new(color: u8) -> Self {
            Self {
                bytes: vec![color; 640 * 400 * 4],
                width: 640,
                height: 400,
                dirty: Dirty::Anywhere,
            }
        }
    }

    impl Picture for Plain {
        fn displayed(&self) -> f64 {
            mac_sys::now()
        }

        fn dirty(&self) -> Dirty {
            self.dirty.clone()
        }

        fn read<T>(&self, look: impl FnOnce(&Frame<'_>) -> T) -> Result<T> {
            let frame = Frame::new(&self.bytes, self.width * 4, self.width, self.height)
                .context("too short")?;
            Ok(look(&frame))
        }
    }

    #[test]
    fn skips_pictures_while_the_viewer_is_behind_and_then_shows_the_newest() {
        let size = Size::new(640, 400).unwrap();
        let pipeline = Arc::new(Pipeline::new(size, Report::new(0)));
        let (send, mut updates) = unbounded_channel();
        let worker = thread::spawn({
            let pipeline = pipeline.clone();
            move || pipeline.run(size, &send)
        });
        let mut viewer = Receiver::new(size).unwrap();

        // As if the connection were full.
        pipeline.lock().flow.send(1 << 40, mac_sys::now());
        for color in 1..=9 {
            pipeline.show(Plain::new(color));
        }
        assert!(updates.try_recv().is_err());
        pipeline.shown(0, 0);
        let update = update(&mut updates);
        assert_eq!(update.sequence, 1);
        viewer.apply(&update.body).unwrap();
        let expected = Plain::new(9);
        assert!(
            viewer.picture().from(&engine::Rect {
                x: 0,
                y: 0,
                width: 640,
                height: 400
            }) == expected.bytes
        );

        pipeline.end(Err(anyhow::anyhow!("no more pictures")));
        assert!(worker.join().unwrap().is_err());
    }

    /// Even if macOS does not say where a picture has changed, it is not wrong for long, and then macOS is not trusted for a while.
    #[test]
    fn a_change_that_was_not_announced_is_found() {
        let size = Size::new(640, 400).unwrap();
        let pipeline = Arc::new(Pipeline::new(size, Report::new(0)));
        let (send, mut updates) = unbounded_channel();
        let worker = thread::spawn({
            let pipeline = pipeline.clone();
            move || pipeline.run(size, &send)
        });
        let mut viewer = Receiver::new(size).unwrap();
        // A picture may come in pieces. Returns how long it took until all of it was there.
        let mut show = |picture: Plain| {
            let expected = picture.bytes.clone();
            let all = Rect {
                x: 0,
                y: 0,
                width: 640,
                height: 400,
            };
            let started = mac_sys::now();
            pipeline.show(picture);
            while viewer.picture().from(&all) != expected {
                let update = update(&mut updates);
                viewer.apply(&update.body).unwrap();
                pipeline.shown(update.sequence, 0);
            }
            mac_sys::now() - started
        };
        let silent = |color| Plain {
            dirty: Dirty::In(Vec::new()),
            ..Plain::new(color)
        };
        show(Plain::new(1));
        assert_eq!(pipeline.lock().doubt, 0.0);
        assert!(show(silent(2)) < 2.0 * CHECK_EVERY);
        assert!(pipeline.lock().doubt > mac_sys::now());
        assert!(pipeline.lock().missed.is_some());
        // At once for now.
        assert!(show(silent(3)) < CHECK_EVERY / 2.0);
        // It names the same place later, and we believe it again after a while.
        show(Plain {
            dirty: Dirty::In(vec![Rect {
                x: 0,
                y: 0,
                width: 640,
                height: 400,
            }]),
            ..Plain::new(4)
        });
        assert!(pipeline.lock().missed.is_none());
        pipeline.lock().doubt = 0.0;
        assert!(show(silent(5)) > CHECK_EVERY / 2.0);
        assert!(pipeline.lock().doubt > mac_sys::now());
        pipeline.end(Ok(()));
        worker.join().unwrap().unwrap();
    }

    /// Whether there should be a video depends on what the viewer shows, not on what was sent. It says no speed, so none begins.
    #[test]
    fn what_the_viewer_shows_counts() {
        let size = Size::new(640, 400).unwrap();
        let moves = Rect {
            x: 64,
            y: 64,
            width: 512,
            height: 256,
        };
        for answers in [true, false] {
            let pipeline = Arc::new(Pipeline::new(size, Report::new(0)));
            let (send, mut updates) = unbounded_channel();
            let worker = thread::spawn({
                let pipeline = pipeline.clone();
                move || pipeline.run(size, &send)
            });
            let viewer = thread::spawn({
                let pipeline = pipeline.clone();
                move || {
                    while let Some(FromAgent::Update(update)) = updates.blocking_recv() {
                        if answers {
                            pipeline.shown(update.sequence, 0);
                        }
                    }
                }
            });
            // A busy machine may show too few pictures for a video for a while, so there it takes more of them.
            let most = if answers { 25 } else { u8::MAX };
            let mut certain = false;
            for number in 0..most {
                pipeline.show(Plain {
                    dirty: Dirty::In(vec![moves]),
                    ..Plain::new(number)
                });
                thread::sleep(Duration::from_millis(30));
                let wanted = pipeline.lock().motion.starts(false, mac_sys::now());
                certain = wanted.is_some_and(|it| it.certain);
                if certain && !answers {
                    break;
                }
            }
            assert_eq!(certain, !answers);
            pipeline.end(Ok(()));
            worker.join().unwrap().unwrap();
            viewer.join().unwrap();
        }
    }

    #[test]
    fn a_big_picture_arrives_in_pieces_without_another_one() {
        let (width, height) = (1280, 800);
        let size = Size::new(width as u16, height as u16).unwrap();
        // Noise, which does not get any smaller.
        let mut state = 1_u32;
        let noise = std::iter::repeat_with(|| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 24) as u8
        });
        let picture = Plain {
            bytes: noise.take(width * height * 4).collect(),
            width,
            height,
            dirty: Dirty::Anywhere,
        };
        let expected = picture.bytes.clone();
        let pipeline = Arc::new(Pipeline::new(size, Report::new(0)));
        let (send, mut updates) = unbounded_channel();
        let worker = thread::spawn({
            let pipeline = pipeline.clone();
            move || pipeline.run(size, &send)
        });
        let mut viewer = Receiver::new(size).unwrap();
        pipeline.show(picture);
        let all = engine::Rect {
            x: 0,
            y: 0,
            width,
            height,
        };
        let mut pieces = 0;
        while viewer.picture().from(&all) != expected {
            let update = update(&mut updates);
            viewer.apply(&update.body).unwrap();
            pipeline.shown(update.sequence, 0);
            pieces += 1;
        }
        assert!(pieces > 2, "{pieces}");
        pipeline.end(Ok(()));
        worker.join().unwrap().unwrap();
    }

    /// What keeps changing too fast becomes a video, and is exact again once it stands still.
    #[test]
    fn a_video_begins_and_ends_exactly() {
        video(false);
    }

    /// Also if it cannot go on, while the picture keeps changing.
    #[test]
    fn a_video_that_fails_becomes_exact() {
        video(true);
    }

    fn video(fails: bool) {
        const VIDEO: Rect = Rect {
            x: 128,
            y: 64,
            width: 512,
            height: 512,
        };
        /// In bytes per second.
        const SPEED: u64 = 2_000_000;
        // Not every Mac that tests has the hardware.
        if let Err(e) = Encoder::new(VIDEO.width, VIDEO.height, 8_000_000) {
            eprintln!("skipped: {e:#}");
            return;
        }
        let (width, height) = (1280, 800);
        let size = Size::new(width as u16, height as u16).unwrap();
        let pipeline = Arc::new(Pipeline::new(size, Report::new(0)));
        let (send, mut updates) = unbounded_channel();
        let worker = thread::spawn({
            let pipeline = pipeline.clone();
            move || pipeline.run(size, &send)
        });
        let picture = |number: usize| {
            let mut bytes = vec![40; width * height * 4];
            for y in VIDEO.y..VIDEO.y + VIDEO.height {
                for x in VIDEO.x..VIDEO.x + VIDEO.width {
                    let mixed = (number * 7919 + y * width + x).wrapping_mul(0x9e37_79b9) >> 16;
                    let color = (x + y + number * 4) / 3 + mixed % 32;
                    bytes[(y * width + x) * 4..][..4].fill(color as u8);
                }
            }
            bytes
        };
        let mut viewer = Receiver::new(size).unwrap();
        let mut decoder = Decoder::default();
        // Which tiles show a video, as nothing has painted over them since.
        let mut painted = vec![false; width * height];
        let mut videos = 0;
        let mut take = |message, painted: &mut Vec<bool>| {
            let (bytes, areas, video, sequence) = match message {
                FromAgent::Update(update) => {
                    let areas = viewer.apply(&update.body).unwrap();
                    (update.body.len(), areas, false, update.sequence)
                }
                FromAgent::Video(video) => {
                    assert_eq!(video.area.map(usize::from), [128, 64, 512, 512]);
                    decoder.decode(&video.body, (512, 512)).unwrap();
                    videos += 1;
                    (video.body.len(), vec![VIDEO], true, video.sequence)
                }
                other => panic!("{other:?}"),
            };
            // The connection needs that long.
            thread::sleep(Duration::from_secs_f64(bytes as f64 / SPEED as f64));
            for area in areas {
                for y in area.y..area.y + area.height {
                    painted[y * width + area.x..][..area.width].fill(video);
                }
            }
            pipeline.shown(sequence, SPEED);
            let all = Rect {
                x: 0,
                y: 0,
                width,
                height,
            };
            (viewer.picture().from(&all).to_vec(), videos)
        };
        // Drawn before, since that takes long in a test.
        let pictures: Vec<Vec<u8>> = (0..8).map(picture).collect();
        let last = pictures[7].clone();
        let enough = Arc::new(AtomicBool::new(false));
        let screen = thread::spawn({
            let (pipeline, enough) = (pipeline.clone(), enough.clone());
            move || {
                let next = pictures.iter().enumerate().cycle();
                let mut dirty = Dirty::Anywhere;
                for (number, bytes) in next {
                    pipeline.show(Plain {
                        bytes: bytes.clone(),
                        width,
                        height,
                        dirty: mem::replace(&mut dirty, Dirty::In(vec![VIDEO])),
                    });
                    if number == 7 && enough.load(Ordering::Relaxed) {
                        break;
                    }
                    thread::sleep(Duration::from_millis(33));
                }
            }
        });
        let started = mac_sys::now();
        loop {
            let Some(message) = updates.blocking_recv() else {
                panic!("it ended: {:?}", worker.join().unwrap());
            };
            let (shown, videos) = take(message, &mut painted);
            if fails && videos == 6 {
                pipeline.no_video();
            }
            enough.store(videos > 5, Ordering::Relaxed);
            if videos > 5 && shown == last && !painted.contains(&true) {
                break;
            }
            assert!(
                mac_sys::now() - started < 30.0,
                "{videos} videos, not exact"
            );
        }
        screen.join().unwrap();
        assert!(pipeline.lock().film.is_none());
        pipeline.end(Ok(()));
        worker.join().unwrap().unwrap();
    }
}
