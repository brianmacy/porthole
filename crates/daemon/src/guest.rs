//! Remembers for a while that the viewer's user has logged in to macOS, so that a resized window or a short interruption
//! does not lock the screen.

use std::time::{Duration, Instant};

use mux::Identity;

/// Who connects: a device, and its user's login name on the tailnet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Who {
    pub device: Identity,
    pub user: String,
}

pub struct Guest {
    grace: Duration,
    who: Option<Who>,
    /// Counts connections.
    latest: u64,
    logged_in: bool,
    left: Option<Instant>,
}

impl Guest {
    pub fn new(grace: Duration) -> Self {
        Self {
            grace,
            who: None,
            latest: 0,
            logged_in: false,
            left: None,
        }
    }

    /// A new connection, which replaces the one before. Returns its number.
    pub fn arrive(&mut self, who: Who) -> u64 {
        let in_time = self
            .left
            .take()
            .is_none_or(|left| left.elapsed() < self.grace);
        // Another device has to log in itself, and so does another user.
        let same = self.who.as_ref() == Some(&who);
        self.who = Some(who);
        self.logged_in &= in_time && same;
        self.latest += 1;
        self.latest
    }

    /// Whether the desktop must stay hidden.
    pub fn is_guarded(&self) -> bool {
        !self.logged_in
    }

    pub fn log_in(&mut self, connection: u64) {
        self.logged_in |= connection == self.latest;
    }

    /// `for_good` if the user has closed the window.
    pub fn leave(&mut self, connection: u64, for_good: bool) {
        if connection == self.latest {
            self.logged_in &= !for_good;
            self.left = Some(Instant::now());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(digit: &str) -> Who {
        Who {
            device: Identity::try_from(digit.repeat(64)).unwrap(),
            user: "alice@example.com".to_owned(),
        }
    }

    #[test]
    fn another_device_has_to_log_in_itself() {
        let mut guest = Guest::new(Duration::from_secs(60));
        let first = guest.arrive(device("1"));
        guest.log_in(first);
        guest.leave(first, false);
        guest.arrive(device("2"));
        assert!(guest.is_guarded());
        let again = guest.arrive(device("1"));
        assert!(guest.is_guarded());
        guest.log_in(again);
        guest.leave(again, false);
        let user = "bob@example.com".to_owned();
        guest.arrive(Who {
            user,
            ..device("1")
        });
        assert!(guest.is_guarded());
    }

    #[test]
    fn a_short_interruption_changes_nothing() {
        let mut guest = Guest::new(Duration::from_secs(60));
        let first = guest.arrive(device("1"));
        assert!(guest.is_guarded());
        guest.log_in(first);
        guest.leave(first, false);
        let second = guest.arrive(device("1"));
        assert!(!guest.is_guarded());
        // The daemon notices the end of the first one late.
        guest.leave(first, true);
        assert!(!guest.is_guarded());
        guest.leave(second, true);
        guest.arrive(device("1"));
        assert!(guest.is_guarded());
    }

    #[test]
    fn a_long_interruption_hides_the_desktop() {
        let mut guest = Guest::new(Duration::ZERO);
        let first = guest.arrive(device("1"));
        guest.log_in(first);
        guest.leave(first, false);
        let second = guest.arrive(device("1"));
        assert!(guest.is_guarded());
        // An agent that was slow to tell.
        guest.log_in(first);
        assert!(guest.is_guarded());
        guest.log_in(second);
        assert!(!guest.is_guarded());
    }
}
