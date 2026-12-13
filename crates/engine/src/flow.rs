//! Decides when there is room to send, so nothing ever queues up.

use std::collections::VecDeque;

/// Room for many small changes on a slow connection, before its real window is known.
const MIN_WINDOW: usize = 64 * 1024;

/// Counts what is on the way to the viewer.
#[derive(Debug)]
pub struct Flow {
    next: u64,
    window: usize,
    on_the_way: VecDeque<(u64, usize)>,
}

impl Default for Flow {
    fn default() -> Self {
        Self {
            next: 0,
            window: MIN_WINDOW,
            on_the_way: VecDeque::new(),
        }
    }
}

impl Flow {
    /// A single update may be larger than the window, but then it goes alone.
    pub fn has_room(&self) -> bool {
        self.on_the_way
            .iter()
            .map(|(_, bytes)| bytes)
            .sum::<usize>()
            < self.window
    }

    /// Counts an update and returns its sequence number.
    pub fn send(&mut self, bytes: usize) -> u64 {
        let sequence = self.next;
        self.next += 1;
        self.on_the_way.push_back((sequence, bytes));
        sequence
    }

    /// The viewer shows everything up to `sequence`.
    pub fn shown(&mut self, sequence: u64, window: usize) {
        self.window = window.max(MIN_WINDOW);
        while self
            .on_the_way
            .pop_front_if(|(s, _)| *s <= sequence)
            .is_some()
        {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_for_the_viewer_when_the_window_is_full() {
        let mut flow = Flow::default();
        assert_eq!(flow.send(MIN_WINDOW - 1), 0);
        assert!(flow.has_room());
        assert_eq!(flow.send(1), 1);
        assert!(!flow.has_room());
        flow.shown(0, 0);
        assert!(flow.has_room());
        assert_eq!(flow.send(2 * MIN_WINDOW), 2);
        flow.shown(1, 2 * MIN_WINDOW + 1);
        assert!(flow.has_room());
        flow.shown(2, 0);
        assert!(flow.has_room());
    }
}
