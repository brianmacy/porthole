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
    /// The macOS user that the viewer's user has logged in as. Only that user's desktop is shown without the lock screen.
    logged_in: Option<u32>,
    left: Option<Instant>,
}

impl Guest {
    pub fn new(grace: Duration) -> Self {
        Self {
            grace,
            who: None,
            latest: 0,
            logged_in: None,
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
        if !(in_time && same) {
            self.logged_in = None;
        }
        self.latest += 1;
        self.latest
    }

    /// Whether the desktop of `on_screen`, the macOS user whose agent shows it, must stay hidden.
    pub fn is_guarded(&self, on_screen: u32) -> bool {
        self.logged_in != Some(on_screen)
    }

    /// The viewer's user has logged in as the macOS user `user`.
    pub fn log_in(&mut self, connection: u64, user: u32) {
        if connection == self.latest {
            self.logged_in = Some(user);
        }
    }

    /// A session of this connection starts at the login page: whoever logs in next has to be the viewer's user, which the
    /// daemon checks then.
    pub fn log_out(&mut self, connection: u64) {
        if connection == self.latest {
            self.logged_in = None;
        }
    }

    /// `for_good` if the user has closed the window.
    pub fn leave(&mut self, connection: u64, for_good: bool) {
        if connection == self.latest {
            if for_good {
                self.logged_in = None;
            }
            self.left = Some(Instant::now());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// macOS users.
    const ALICE: u32 = 501;
    const BOB: u32 = 502;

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
        guest.log_in(first, ALICE);
        guest.leave(first, false);
        guest.arrive(device("2"));
        assert!(guest.is_guarded(ALICE));
        let again = guest.arrive(device("1"));
        assert!(guest.is_guarded(ALICE));
        guest.log_in(again, ALICE);
        guest.leave(again, false);
        let user = "bob@example.com".to_owned();
        guest.arrive(Who {
            user,
            ..device("1")
        });
        assert!(guest.is_guarded(ALICE));
    }

    #[test]
    fn a_short_interruption_changes_nothing() {
        let mut guest = Guest::new(Duration::from_secs(60));
        let first = guest.arrive(device("1"));
        assert!(guest.is_guarded(ALICE));
        guest.log_in(first, ALICE);
        guest.leave(first, false);
        let second = guest.arrive(device("1"));
        assert!(!guest.is_guarded(ALICE));
        // The daemon notices the end of the first one late.
        guest.leave(first, true);
        assert!(!guest.is_guarded(ALICE));
        guest.leave(second, true);
        guest.arrive(device("1"));
        assert!(guest.is_guarded(ALICE));
    }

    #[test]
    fn a_long_interruption_hides_the_desktop() {
        let mut guest = Guest::new(Duration::ZERO);
        let first = guest.arrive(device("1"));
        guest.log_in(first, ALICE);
        guest.leave(first, false);
        let second = guest.arrive(device("1"));
        assert!(guest.is_guarded(ALICE));
        // An agent that was slow to tell.
        guest.log_in(first, ALICE);
        assert!(guest.is_guarded(ALICE));
        guest.log_in(second, ALICE);
        assert!(!guest.is_guarded(ALICE));
    }

    /// The review of 2026-12-21, issue 29: after a logout or a switch of users, only a new login counts.
    #[test]
    fn only_the_macos_user_logged_in_as_counts() {
        let mut guest = Guest::new(Duration::from_secs(60));
        let first = guest.arrive(device("1"));
        guest.log_in(first, ALICE);
        assert!(!guest.is_guarded(ALICE));
        // Bob is on the screen now, after a switch of users.
        assert!(guest.is_guarded(BOB));
        assert!(guest.is_guarded(0));
        // Alice has logged out, and the device waits at the login page.
        guest.leave(first, false);
        let second = guest.arrive(device("1"));
        guest.log_out(second);
        assert!(guest.is_guarded(ALICE));
        // A late answer for an old connection changes nothing.
        guest.log_in(first, ALICE);
        assert!(guest.is_guarded(ALICE));
        guest.log_in(second, BOB);
        assert!(!guest.is_guarded(BOB));
        assert!(guest.is_guarded(ALICE));
    }
}
