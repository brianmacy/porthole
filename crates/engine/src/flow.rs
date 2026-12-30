//! Decides when there is room to send, so nothing ever queues up.

use std::collections::VecDeque;

/// Room for many small changes on a slow connection, before its speed is known.
const MIN_WINDOW: usize = 64 * 1024;
/// Forget what the connection could do this many seconds ago.
const MEMORY: f64 = 10.0;
/// How much more than exactly fills the connection may be on the way. Less would leave it idle at times.
const FILL: f64 = 1.25;
/// Big changes are sent in pieces that take the connection about this long.
const PIECE: f64 = 0.05;
const MAX_PIECE: usize = 1024 * 1024;
/// An answer that is so many seconds late means that the connection has got slower. A lost datagram costs less on most connections.
const LATE: f64 = 0.05;

/// Counts what is on the way to the viewer, and measures how much fits without waiting in a queue: the highest speed
/// times the shortest delay. The network's own limit is no help, because it grows until something gets lost.
///
/// Only an update that travels alone shows the real delay, so without a pause one is sent alone from time to time.
/// All times are in seconds on the same clock.
#[derive(Debug, Default)]
pub struct Flow {
    next: u64,
    on_the_way: VecDeque<Sent>,
    /// Bytes that the viewer has shown.
    arrived: usize,
    /// When the last update was sent alone.
    alone: f64,
    /// Of updates that were sent alone.
    delays: VecDeque<Measured>,
    /// In bytes per second.
    speeds: VecDeque<Measured>,
    /// How long the way there and back takes besides the bytes, in seconds. Only if the viewer says its speed.
    ways: VecDeque<Measured>,
    /// When the last answer came.
    answered: f64,
    /// Bytes that were ever sent.
    sent: usize,
    /// The last update that the viewer has shown.
    last: Last,
}

/// Where to begin to count for the speed. If nothing was on the way, it is the moment of sending.
#[derive(Clone, Copy, Debug, Default)]
struct Last {
    shown: f64,
    at: f64,
    /// [`Flow::sent`] before it.
    sent: usize,
}

#[derive(Debug)]
struct Sent {
    sequence: u64,
    bytes: usize,
    at: f64,
    /// [`Flow::arrived`] at that time.
    arrived: usize,
    /// [`Flow::sent`] at that time, without this one.
    sent: usize,
    /// [`Flow::last`] at that time.
    last: Last,
    alone: bool,
}

#[derive(Debug)]
struct Measured {
    at: f64,
    value: f64,
}

impl Flow {
    /// In bytes per second, or 0 as long as it is not known.
    fn speed(&self) -> f64 {
        self.speeds.iter().map(|m| m.value).fold(0.0, f64::max)
    }

    /// About how many bytes a single update should have at most, so that the viewer sees something soon.
    pub fn piece(&self) -> usize {
        ((self.speed() * PIECE) as usize).clamp(MIN_WINDOW, MAX_PIECE)
    }

    /// How many bytes may be on the way.
    pub fn window(&self) -> usize {
        let speed = self.speed();
        let delay = self.delays.iter().map(|m| m.value).reduce(f64::min);
        ((speed * delay.unwrap_or(0.0) * FILL) as usize).max(MIN_WINDOW)
    }

    /// A single update may be larger than the window, but then it goes alone.
    pub fn has_room(&self, now: f64) -> bool {
        if self.on_the_way.is_empty() {
            return true;
        }
        let bytes: usize = self.on_the_way.iter().map(|sent| sent.bytes).sum();
        now - self.alone < MEMORY && bytes < self.window()
    }

    /// In how many seconds the next picture of a video may go, or `None` if the viewer has to answer first. `speed` is what the viewer
    /// measures now, in bytes per second.
    ///
    /// Not [`Flow::window`]: it remembers for long what the connection could do before, and during a video nothing small shows the real
    /// delay. One picture is also often larger than what fits on the way, and its answer only comes after all of it. By then the next one
    /// is late. So this reckons when each has left, and the next one goes right after the last, unless an answer is late.
    pub fn next_picture(&self, speed: u64, now: f64) -> Option<f64> {
        let Some(oldest) = self.on_the_way.front() else {
            return Some(0.0);
        };
        if speed == 0 {
            return None;
        }
        let way = self.way();
        let left =
            |before: f64, sent: &Sent| before.max(sent.at) + sent.bytes as f64 / speed as f64;
        let before = self.answered - way;
        if now > left(before, oldest) + way + LATE {
            return None;
        }
        let last = self.on_the_way.iter().fold(before, left);
        Some((last - now).max(0.0))
    }

    /// How many seconds the way there and back takes, or 0 as long as that is not known. Too short rather than too long, or a queue would
    /// count as a longer way.
    pub fn way(&self) -> f64 {
        let ways = self.ways.iter().map(|m| m.value);
        ways.reduce(f64::min).unwrap_or(0.0)
    }

    /// Counts an update and returns its sequence number.
    pub fn send(&mut self, bytes: usize, now: f64) -> u64 {
        let sequence = self.next;
        self.next += 1;
        let alone = self.on_the_way.is_empty();
        if alone {
            self.alone = now;
            self.last = Last {
                shown: now,
                at: now,
                sent: self.sent,
            };
        }
        self.on_the_way.push_back(Sent {
            sequence,
            bytes,
            at: now,
            arrived: self.arrived,
            sent: self.sent,
            last: self.last,
            alone,
        });
        self.sent += bytes;
        sequence
    }

    /// The viewer shows everything up to `sequence`, and measures this `speed` in bytes per second, or 0 if it does not say.
    pub fn shown(&mut self, sequence: u64, speed: u64, now: f64) {
        while let Some(sent) = self.on_the_way.pop_front_if(|s| s.sequence <= sequence) {
            self.arrived += sent.bytes;
            let delay = now - sent.at;
            if delay <= 0.0 {
                continue;
            }
            if sent.alone {
                remember(&mut self.delays, now, delay);
            }
            // If it had to wait for the one before, it says nothing new.
            if speed > 0 && sent.at >= self.answered - self.way() {
                let way = (delay - sent.bytes as f64 / speed as f64).max(0.0);
                remember(&mut self.ways, now, way);
            }
            self.answered = now;
            self.last = Last {
                shown: now,
                at: sent.at,
                sent: sent.sent,
            };
            // Not over its own delay: some of these bytes were on the way before it.
            let mut speed = (self.arrived - sent.arrived) as f64 / (now - sent.last.shown);
            // After a lost datagram many answers come at once. But nothing arrives faster than it was sent.
            if sent.at > sent.last.at {
                let left = (sent.sent - sent.last.sent) as f64 / (sent.at - sent.last.at);
                speed = speed.min(left);
            }
            remember(&mut self.speeds, now, speed);
        }
    }
}

/// Adds the newest value, and forgets those that are too old.
fn remember(values: &mut VecDeque<Measured>, at: f64, value: f64) {
    while values.pop_front_if(|m| at - m.at > MEMORY).is_some() {}
    values.push_back(Measured { at, value });
}

/// Measures at the viewer how fast pictures arrive: from the first byte of each to its last, so the way there does not count.
#[derive(Debug, Default)]
pub struct Arrivals {
    /// Bytes, and seconds.
    pictures: VecDeque<(usize, f64)>,
}

impl Arrivals {
    /// Smaller ones arrive in too few datagrams to say anything.
    const SMALLEST: usize = 16 * 1024;
    /// The middle one of so many counts. A picture that waited behind a lost datagram seems far too slow or too fast.
    const LAST: usize = 5;

    /// A picture of so many `bytes` `took` so many seconds.
    ///
    /// If one was held up, those behind it are read at once. They count together with it until they have made up for it, or a few of them
    /// would make the connection seem many times faster than it is.
    pub fn add(&mut self, bytes: usize, took: f64) {
        if bytes < Self::SMALLEST {
            return;
        }
        let usual = self.usual();
        if let Some(last) = self.pictures.back_mut()
            && speed(*last) < usual
            && speed((bytes, took)) > usual
        {
            last.0 += bytes;
            last.1 += took;
            return;
        }
        if self.pictures.len() == Self::LAST {
            self.pictures.pop_front();
        }
        self.pictures.push_back((bytes, took));
    }

    /// In bytes per second, or 0 as long as it is not known.
    pub fn speed(&self) -> u64 {
        self.usual() as u64
    }

    fn usual(&self) -> f64 {
        let mut speeds: Vec<_> = self.pictures.iter().copied().map(speed).collect();
        speeds.sort_unstable_by(f64::total_cmp);
        speeds.get(speeds.len() / 2).copied().unwrap_or(0.0)
    }
}

fn speed((bytes, seconds): (usize, f64)) -> f64 {
    bytes as f64 / seconds
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_for_the_viewer_when_the_window_is_full() {
        let mut flow = Flow::default();
        assert_eq!(flow.send(MIN_WINDOW - 1, 0.0), 0);
        assert!(flow.has_room(0.0));
        assert_eq!(flow.send(1, 0.0), 1);
        assert!(!flow.has_room(0.0));
        flow.shown(1, 0, 1.0);
        assert!(flow.has_room(1.0));
        // Alone, whatever its size.
        flow.send(100 * MIN_WINDOW, 1.0);
        assert!(!flow.has_room(1.0));
    }

    #[test]
    fn a_video_does_not_wait_for_each_answer() {
        let mut flow = Flow::default();
        // A picture takes a second, and the way half of one.
        let (picture, speed) = (1000, 1000);
        flow.send(picture, 0.0);
        flow.shown(0, speed, 1.5);
        assert_eq!(flow.next_picture(speed, 2.0), Some(0.0));
        flow.send(picture, 2.0);
        let wait = flow.next_picture(speed, 2.1).unwrap();
        assert!((wait - 0.9).abs() < 0.001, "{wait}");
        assert_eq!(flow.next_picture(speed, 3.0), Some(0.0));
        flow.send(picture, 3.0);
        // If the answer is late, the connection is slower than that.
        assert_eq!(flow.next_picture(speed, 3.6), None);
        flow.shown(1, speed, 3.7);
        assert!(flow.next_picture(speed, 3.7).is_some());
    }

    /// A video at 30 Hz over a connection that changes, whose first byte and answer together take `delay`. Returns the worst delay in
    /// the last of three seconds at each speed, and which share of the pictures went then.
    fn video(speeds: &[f64], delay: f64) -> Vec<(f64, f64)> {
        let mut flow = Flow::default();
        // When the viewer shows each picture, and how fast it came.
        let mut arrivals: VecDeque<(u64, f64, f64, f64)> = VecDeque::new();
        let (mut free_at, mut waiting, mut known) = (0.0_f64, None, speeds[0] as u64);
        let mut seen = vec![(0.0_f64, 0.0); speeds.len()];
        for step in 0..speeds.len() * 3000 {
            let now = step as f64 / 1000.0;
            let speed = speeds[step / 3000];
            while let Some((sequence, drawn, at, came)) = arrivals.pop_front_if(|it| it.2 <= now) {
                known = came as u64;
                flow.shown(sequence, known, now);
                let (worst, share) = &mut seen[step / 3000];
                if step % 3000 >= 2000 {
                    *worst = worst.max(at - drawn);
                    *share += 1.0 / 30.0;
                }
            }
            if step % 33 == 0 {
                waiting = Some(now);
            }
            if flow
                .next_picture(known, now)
                .is_some_and(|wait| wait <= 0.0)
                && let Some(drawn) = waiting.take()
            {
                let bytes = (known as f64 * 0.8 / 30.0) as usize;
                free_at = free_at.max(now) + bytes as f64 / speed;
                arrivals.push_back((flow.send(bytes, now), drawn, free_at + delay, speed));
            }
        }
        seen
    }

    #[test]
    fn a_video_stays_quick_on_a_connection_that_changes() {
        for delay in [0.02, 0.1] {
            for (worst, share) in video(&[6e6, 1.25e6, 6e6], delay) {
                assert!(worst < delay + 0.08, "{worst:.3} s at {delay}");
                assert!(share > 0.9, "only {share:.2} of the pictures at {delay}");
            }
        }
    }

    /// Measured while a connection went from 50 to 10 Mbit/s. Datagrams got lost, and what waited behind them was then read at once.
    #[test]
    fn pictures_that_waited_do_not_make_the_connection_seem_faster() {
        let mut arrivals = Arrivals::default();
        for _ in 0..5 {
            arrivals.add(199_000, 0.0324);
        }
        let slower = [479.2, 11.7, 14.5, 372.7, 131.8, 1.7, 265.8];
        for (picture, took) in slower.into_iter().enumerate() {
            arrivals.add(205_000, took / 1000.0);
            let speed = arrivals.speed() as f64;
            assert!(speed < 6.25e6, "{speed} after picture {picture}");
            if picture >= 4 {
                assert!(speed < 1.25e6 * 2.6, "{speed} after picture {picture}");
            }
        }
        // It notices soon that the connection is fast again.
        for _ in 0..4 {
            arrivals.add(205_000, 0.0328);
        }
        assert!(arrivals.speed() > 6_000_000);
    }

    #[test]
    fn lost_datagrams_do_not_change_the_speed_of_arrivals() {
        let mut arrivals = Arrivals::default();
        assert_eq!(arrivals.speed(), 0);
        arrivals.add(100, 1.0);
        assert_eq!(arrivals.speed(), 0);
        // Two in five had to wait, one for a datagram of its own and one for an earlier picture's.
        for took in [0.025, 0.2, 0.025, 0.000_01, 0.025] {
            arrivals.add(150_000, took);
            assert_eq!(arrivals.speed(), 6_000_000);
        }
        // The connection has got slower.
        for _ in 0..3 {
            arrivals.add(150_000, 0.1);
        }
        assert_eq!(arrivals.speed(), 1_500_000);
    }

    /// Scrolls for `seconds` through a connection that does `speed` bytes per second and takes `delay` seconds for
    /// the first byte and the answer together. Returns the worst delay after the first second, and the bytes per second.
    fn scroll(speed: f64, delay: f64, update: usize, seconds: f64) -> (f64, f64) {
        let mut flow = Flow::default();
        // When the viewer shows each update.
        let mut arrivals = VecDeque::new();
        let (mut free_at, mut worst, mut total) = (0.0_f64, 0.0_f64, 0);
        for step in 0..(seconds * 10_000.0) as u32 {
            let now = f64::from(step) / 10_000.0;
            while let Some((sequence, sent, _)) = arrivals.pop_front_if(|(_, _, at)| *at <= now) {
                flow.shown(sequence, 0, now);
                total += update;
                if now > 1.0 {
                    worst = worst.max(now - sent);
                }
            }
            // A new picture 60 times per second.
            if step % 167 == 0 && flow.has_room(now) {
                let sequence = flow.send(update, now);
                free_at = free_at.max(now) + update as f64 / speed;
                arrivals.push_back((sequence, now, free_at + delay));
            }
        }
        (worst, total as f64 / seconds)
    }

    #[test]
    fn scrolling_fills_the_connection_without_a_queue() {
        // Each needs more than the connection can do: local network, good WAN, slow WAN.
        for (speed, delay, update) in [
            (20e6, 0.008, 400_000),
            (5e6, 0.03, 100_000),
            (2e6, 0.08, 60_000),
        ] {
            let (worst, reached) = scroll(speed, delay, update, 60.0);
            let alone = delay + update as f64 / speed;
            assert!(worst < alone * 3.0, "{worst} s instead of {alone} s");
            assert!(reached > speed * 0.6, "{reached} of {speed} bytes/s");
        }
    }
    /// Sends one change of `bytes` through the same kind of connection. Returns the longest time in which the viewer
    /// shows nothing new, and how long it takes altogether.
    fn refresh(speed: f64, delay: f64, mut bytes: usize) -> (f64, f64) {
        let mut flow = Flow::default();
        let mut arrivals = VecDeque::new();
        let (mut free_at, mut last, mut longest) = (0.0_f64, 0.0, 0.0_f64);
        for step in 0.. {
            let now = f64::from(step) / 10_000.0;
            while let Some((sequence, _)) = arrivals.pop_front_if(|(_, at)| *at <= now) {
                flow.shown(sequence, 0, now);
                longest = longest.max(now - last);
                last = now;
            }
            if bytes == 0 && arrivals.is_empty() {
                break;
            }
            if bytes > 0 && flow.has_room(now) {
                let piece = flow.piece().min(bytes);
                bytes -= piece;
                free_at = free_at.max(now) + piece as f64 / speed;
                arrivals.push_back((flow.send(piece, now), free_at + delay));
            }
        }
        (longest, last)
    }

    /// During a video a picture leaves while others are still on the way, and some are small. All that comes after a lost datagram is shown
    /// at once, when that has come again.
    #[test]
    fn a_video_does_not_make_the_connection_seem_faster() {
        for (speed, delay) in [(50e6, 0.004), (6.25e6, 0.02), (1.25e6, 0.02)] {
            let mut flow = Flow::default();
            let mut arrivals = VecDeque::new();
            let (mut free_at, mut shown_at) = (0.0_f64, 0.0_f64);
            for picture in 0..600 {
                let now = free_at;
                while let Some((sequence, at)) = arrivals.pop_front_if(|(_, at)| *at <= now) {
                    flow.shown(sequence, 0, at);
                }
                let share = if picture % 4 == 3 { 0.05 } else { 1.0 };
                let bytes = (speed / 60.0 * share) as usize;
                free_at += bytes as f64 / speed;
                let again = if picture % 10 == 5 { delay * 1.5 } else { 0.0 };
                shown_at = shown_at.max(free_at + delay + again);
                arrivals.push_back((flow.send(bytes, now), shown_at));
                if picture > 60 {
                    let seems = flow.speed() / speed;
                    assert!((0.8..1.2).contains(&seems), "{seems:.2} times {speed}");
                }
            }
        }
    }

    #[test]
    fn a_big_change_shows_up_bit_by_bit() {
        let bytes = 4_100_000;
        for (speed, delay) in [(20e6, 0.008), (5e6, 0.03), (2e6, 0.08), (700e3, 0.02)] {
            let (longest, total) = refresh(speed, delay, bytes);
            assert!(longest < 0.15, "{longest} s at {speed} bytes/s");
            let at_once = bytes as f64 / speed + delay;
            assert!(total < at_once * 1.5, "{total} s instead of {at_once} s");
        }
    }
}
