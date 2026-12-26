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
}

#[derive(Debug)]
struct Sent {
    sequence: u64,
    bytes: usize,
    at: f64,
    /// [`Flow::arrived`] at that time.
    arrived: usize,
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

    /// Counts an update and returns its sequence number.
    pub fn send(&mut self, bytes: usize, now: f64) -> u64 {
        let sequence = self.next;
        self.next += 1;
        let alone = self.on_the_way.is_empty();
        if alone {
            self.alone = now;
        }
        self.on_the_way.push_back(Sent {
            sequence,
            bytes,
            at: now,
            arrived: self.arrived,
            alone,
        });
        sequence
    }

    /// The viewer shows everything up to `sequence`.
    pub fn shown(&mut self, sequence: u64, now: f64) {
        while let Some(sent) = self.on_the_way.pop_front_if(|s| s.sequence <= sequence) {
            self.arrived += sent.bytes;
            let delay = now - sent.at;
            if delay <= 0.0 {
                continue;
            }
            if sent.alone {
                remember(&mut self.delays, now, delay);
            }
            let speed = (self.arrived - sent.arrived) as f64 / delay;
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
    /// In bytes per second.
    speeds: VecDeque<f64>,
}

impl Arrivals {
    /// Smaller ones arrive in too few datagrams to say anything.
    const SMALLEST: usize = 16 * 1024;
    /// The middle one of so many counts. A picture that waited behind a lost datagram seems far too slow or too fast.
    const LAST: usize = 5;

    /// A picture of so many `bytes` `took` so many seconds.
    pub fn add(&mut self, bytes: usize, took: f64) {
        if bytes < Self::SMALLEST {
            return;
        }
        if self.speeds.len() == Self::LAST {
            self.speeds.pop_front();
        }
        self.speeds.push_back(bytes as f64 / took);
    }

    /// In bytes per second, or 0 as long as it is not known.
    pub fn speed(&self) -> u64 {
        let mut speeds: Vec<_> = self.speeds.iter().copied().collect();
        speeds.sort_unstable_by(f64::total_cmp);
        speeds
            .get(speeds.len() / 2)
            .map_or(0, |speed| *speed as u64)
    }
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
        flow.shown(1, 1.0);
        assert!(flow.has_room(1.0));
        // Alone, whatever its size.
        flow.send(100 * MIN_WINDOW, 1.0);
        assert!(!flow.has_room(1.0));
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
                flow.shown(sequence, now);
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
                flow.shown(sequence, now);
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
