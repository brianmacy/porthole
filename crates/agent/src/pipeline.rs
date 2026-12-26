//! Turns pictures into updates, one at a time and only while there is room on the way to the viewer.

use std::{
    mem,
    sync::{Condvar, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use anyhow::{Context, Result};
use engine::{Dirty, Flow, Frame, Rect, Sender};
use mac_sys::capture::{Area, Captured};
use proto::{Size, Update};
use tokio::sync::mpsc::UnboundedSender;
use tracing::{debug, enabled, info, warn};

use crate::report::Report;

/// How often to log a fingerprint of the picture, which the viewer logs too.
pub const FINGERPRINT_EVERY: u64 = 100;
/// macOS says where a picture has changed. So often, in seconds, the whole picture is compared nevertheless, also once more after
/// the last change, so that nothing stays wrong for longer if macOS has left something out.
const CHECK_EVERY: f64 = 1.0;
/// Once macOS has left something out, every whole picture is compared until this long, in seconds, after the last such time.
const DOUBT: f64 = 5.0;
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
}

impl<P: Picture> Pipeline<P> {
    /// Without a picture.
    pub fn new(report: Report) -> Self {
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
        state.dirty.add(dirty);
        state.newest = Some((picture, now));
        // Give it back to macOS.
        state.unchecked = None;
        self.changed.notify_one();
    }

    /// The viewer shows this update. Pictures reach it with `speed` bytes per second, or 0 if that is not known.
    pub fn shown(&self, sequence: u64, speed: u64) {
        let mut state = self.lock();
        state.flow.shown(sequence, mac_sys::now());
        let window = state.flow.window();
        state.report.shown(sequence, window, speed);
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
            if state.flow.has_room(now) {
                let newest = state.newest.take();
                let last = || Some((state.unchecked.take_if(|_| due <= 0.0)?, now));
                if let Some((picture, arrived)) = newest.or_else(last) {
                    let dirty = mem::replace(&mut state.dirty, Dirty::In(Vec::new()));
                    let check = due <= 0.0 || now < state.doubt;
                    if check || dirty == Dirty::Anywhere {
                        state.checked = now;
                    }
                    return Ok(Some(Work {
                        picture,
                        arrived,
                        piece: state.flow.piece(),
                        dirty,
                        check,
                    }));
                }
            }
            state = if state.unchecked.is_some() && due > 0.0 {
                let due = Duration::from_secs_f64(due);
                let woken = self.changed.wait_timeout(state, due);
                woken.unwrap_or_else(PoisonError::into_inner).0
            } else {
                let woken = self.changed.wait(state);
                woken.unwrap_or_else(PoisonError::into_inner)
            };
        }
    }

    /// Sends updates until [`Pipeline::end`].
    pub fn run(&self, size: Size, updates: &UnboundedSender<Update>) -> Result<()> {
        let mut sender = Sender::new(size)?;
        while let Some(work) = self.next()? {
            let Work {
                picture,
                arrived,
                piece,
                dirty,
                check,
            } = work;
            let started = mac_sys::now();
            let known = dirty != Dirty::Anywhere;
            let look = if check { &Dirty::Anywhere } else { &dirty };
            // What is dirty counts for the check too.
            let sent = picture.read(|frame| {
                sender.suspect(&dirty);
                sender.update_in(frame, piece, look)
            })??;
            let displayed = picture.displayed();
            let mut state = self.lock();
            if check || !known {
                let missed = sent.as_ref().map_or(&[][..], |sent| &sent.missed);
                state.compared(if known { missed } else { &[] }, started);
            }
            if state.newest.is_some() {
                // Give it back to macOS.
                drop(picture);
            } else if sent.as_ref().is_some_and(|sent| sent.left > 0) {
                // The rest comes from this one, unless there is a newer one by then.
                state.newest = Some((picture, arrived));
            } else if known && !check {
                state.unchecked = Some(picture);
            }
            let Some(sent) = sent else { continue };
            let sequence = state.flow.send(sent.body.len(), mac_sys::now());
            state
                .report
                .sent(sequence, sent.body.len(), [displayed, arrived, started]);
            drop(state);
            let body = sent.body.into();
            if updates.send(Update { sequence, body }).is_err() {
                // The session is over.
                return Ok(());
            }
            if sequence.is_multiple_of(FINGERPRINT_EVERY) && enabled!(tracing::Level::DEBUG) {
                debug!(sequence, fingerprint = sender.fingerprint());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::{sync::Arc, thread};

    use engine::Receiver;
    use tokio::sync::mpsc::unbounded_channel;

    use super::*;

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
        let pipeline = Arc::new(Pipeline::new(Report::new(0)));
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
        let update = updates.blocking_recv().unwrap();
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
        let pipeline = Arc::new(Pipeline::new(Report::new(0)));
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
                let update = updates.blocking_recv().unwrap();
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
        let pipeline = Arc::new(Pipeline::new(Report::new(0)));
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
            let update = updates.blocking_recv().unwrap();
            viewer.apply(&update.body).unwrap();
            pipeline.shown(update.sequence, 0);
            pieces += 1;
        }
        assert!(pieces > 2, "{pieces}");
        pipeline.end(Ok(()));
        worker.join().unwrap().unwrap();
    }
}
