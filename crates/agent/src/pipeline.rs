//! Turns pictures into updates, one at a time and only while there is room on the way to the viewer.

use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

use anyhow::{Context, Result};
use engine::{Flow, Frame, Sender};
use mac_sys::capture::Captured;
use proto::{Size, Update};
use tokio::sync::mpsc::UnboundedSender;
use tracing::{debug, enabled};

use crate::report::Report;

/// How often to log a fingerprint of the picture, which the viewer logs too.
pub const FINGERPRINT_EVERY: u64 = 100;

/// A picture that can be compared.
pub trait Picture {
    /// When it appeared on the screen.
    fn displayed(&self) -> f64;

    /// Lets `look` see it.
    fn read<T>(&self, look: impl FnOnce(&Frame<'_>) -> T) -> Result<T>;
}

impl Picture for Captured {
    fn displayed(&self) -> f64 {
        self.displayed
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
    flow: Flow,
    report: Report,
    end: Option<Result<()>>,
}

impl<P: Picture> Pipeline<P> {
    /// Without a picture.
    pub fn new(report: Report) -> Self {
        Self {
            state: Mutex::new(State {
                newest: None,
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
        state.newest = Some((picture, mac_sys::now()));
        self.changed.notify_one();
    }

    /// The viewer shows this update.
    pub fn shown(&self, sequence: u64) {
        let mut state = self.lock();
        state.flow.shown(sequence, mac_sys::now());
        let window = state.flow.window();
        state.report.shown(sequence, window);
        self.changed.notify_one();
    }

    /// Makes [`Pipeline::run`] return `result`.
    pub fn end(&self, result: Result<()>) {
        self.lock().end.get_or_insert(result);
        self.changed.notify_one();
    }

    /// The newest picture, when it arrived, and how much of it to send at once.
    fn next(&self) -> Result<Option<(P, f64, usize)>> {
        let mut state = self.lock();
        loop {
            if let Some(result) = state.end.take() {
                return result.map(|()| None);
            }
            if state.flow.has_room(mac_sys::now())
                && let Some((picture, arrived)) = state.newest.take()
            {
                return Ok(Some((picture, arrived, state.flow.piece())));
            }
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Sends updates until [`Pipeline::end`].
    pub fn run(&self, size: Size, updates: &UnboundedSender<Update>) -> Result<()> {
        let mut sender = Sender::new(size)?;
        while let Some((picture, arrived, piece)) = self.next()? {
            let started = mac_sys::now();
            let sent = picture.read(|frame| sender.update(frame, piece))??;
            let displayed = picture.displayed();
            let Some(sent) = sent else { continue };
            let mut state = self.lock();
            if sent.left > 0 && state.newest.is_none() {
                // The rest comes from this one, unless there is a newer one by then.
                state.newest = Some((picture, arrived));
            } else {
                // Give it back to macOS.
                drop(picture);
            }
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
    }

    impl Plain {
        /// With a single color.
        fn new(color: u8) -> Self {
            Self {
                bytes: vec![color; 640 * 400 * 4],
                width: 640,
                height: 400,
            }
        }
    }

    impl Picture for Plain {
        fn displayed(&self) -> f64 {
            mac_sys::now()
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
        pipeline.shown(0);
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
            pipeline.shown(update.sequence);
            pieces += 1;
        }
        assert!(pieces > 2, "{pieces}");
        pipeline.end(Ok(()));
        worker.join().unwrap().unwrap();
    }
}
