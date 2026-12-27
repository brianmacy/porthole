//! Measures speed and delay of a session.

use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

use tracing::info;

/// Logs a summary now and then.
pub struct Report {
    every: Duration,
    since: Instant,
    captured: usize,
    bytes: Vec<f64>,
    /// From the screen to us, until we began to compare, and for comparing and compressing.
    capture: Vec<f64>,
    waited: Vec<f64>,
    compare: Vec<f64>,
    /// From the screen until the viewer's confirmation arrived.
    total: Vec<f64>,
    on_the_way: VecDeque<(u64, f64)>,
}

impl Report {
    /// Logs every so many `seconds`, or never if that is 0.
    pub fn new(seconds: u64) -> Self {
        Self {
            every: Duration::from_secs(seconds),
            since: Instant::now(),
            captured: 0,
            bytes: Vec::new(),
            capture: Vec::new(),
            waited: Vec::new(),
            compare: Vec::new(),
            total: Vec::new(),
            on_the_way: VecDeque::new(),
        }
    }

    fn is_off(&self) -> bool {
        self.every.is_zero()
    }

    /// Counts a picture.
    pub fn captured(&mut self) {
        self.captured += 1;
    }

    /// `times` are when the picture was displayed, when it arrived, and when we began to compare.
    pub fn sent(&mut self, sequence: u64, bytes: usize, times: [f64; 3]) {
        if self.is_off() {
            return;
        }
        let [displayed, arrived, started] = times;
        self.bytes.push(bytes as f64 / 1000.0);
        self.capture.push((arrived - displayed) * 1000.0);
        self.waited.push((started - arrived) * 1000.0);
        self.compare.push((mac_sys::now() - started) * 1000.0);
        self.on_the_way.push_back((sequence, displayed));
    }

    /// The viewer has confirmed this one. `window` is how much may be on the way, and `speed` how many bytes
    /// per second arrive.
    pub fn shown(&mut self, sequence: u64, window: usize, speed: u64) {
        while let Some((_, displayed)) = self.on_the_way.pop_front_if(|(s, _)| *s <= sequence) {
            self.total.push((mac_sys::now() - displayed) * 1000.0);
        }
        if self.is_off() || self.since.elapsed() < self.every {
            return;
        }
        let sent = self.bytes.len();
        info!(
            seconds = self.since.elapsed().as_secs_f32(),
            captured = self.captured,
            sent,
            window_kb = window / 1000,
            speed_kb = speed / 1000,
            "p50/p95/worst: {} KB, capture {} ms, waiting {} ms, compare {} ms, until confirmed {} ms",
            summary(&mut self.bytes),
            summary(&mut self.capture),
            summary(&mut self.waited),
            summary(&mut self.compare),
            summary(&mut self.total),
        );
        self.captured = 0;
        self.since = Instant::now();
    }
}

/// Median, 95th percentile and maximum. Leaves `values` empty.
fn summary(values: &mut Vec<f64>) -> String {
    values.sort_unstable_by(f64::total_cmp);
    let at = |percent: usize| {
        let index = (values.len() * percent / 100).min(values.len().saturating_sub(1));
        values.get(index).copied().unwrap_or_default()
    };
    let text = format!("{:.1}/{:.1}/{:.1}", at(50), at(95), at(100));
    values.clear();
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summarizes_and_starts_over() {
        let mut values: Vec<f64> = (0..100).rev().map(f64::from).collect();
        assert_eq!(summary(&mut values), "50.0/95.0/99.0");
        assert_eq!(summary(&mut values), "0.0/0.0/0.0");
    }
}
