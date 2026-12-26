//! Keeps others from filling the disk with our log.

use std::{
    mem,
    time::{Duration, Instant},
};

const EVERY: Duration = Duration::from_secs(60);

/// Counts refusals, so that whoever is refused again and again causes one line in the log each minute, and not one each time.
#[derive(Debug, Default)]
pub struct Refusals {
    said: Option<Instant>,
    unsaid: u32,
}

impl Refusals {
    /// One more. Returns how many there were since the last line, if it is time for another.
    pub fn count(&mut self) -> Option<u32> {
        self.unsaid = self.unsaid.saturating_add(1);
        if self.said.is_some_and(|at| at.elapsed() < EVERY) {
            return None;
        }
        self.said = Some(Instant::now());
        Some(mem::take(&mut self.unsaid))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn many_are_one_line() {
        let mut refusals = Refusals::default();
        assert_eq!(refusals.count(), Some(1));
        assert_eq!(refusals.count(), None);
        assert_eq!(refusals.count(), None);
        refusals.said = Instant::now().checked_sub(EVERY);
        assert_eq!(refusals.count(), Some(3));
    }
}
