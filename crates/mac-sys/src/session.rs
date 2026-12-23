//! Whether this login session is locked, and locking it. See ADR 0002.

use std::{
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use objc2::runtime::AnyObject;
use objc2_core_foundation::CFDictionary;
use objc2_core_graphics as cg;
use objc2_foundation::{NSDictionary, NSNumber, NSString};

use crate::input;

/// The slowest of 100 locks in spike S8 took 1.3 s.
const LOCKED_WITHIN: Duration = Duration::from_secs(2);
const ATTEMPTS: u32 = 3;
const POLL: Duration = Duration::from_millis(10);

const KEY_Q: u16 = 12;
const KEY_COMMAND: u16 = 55;
const KEY_CONTROL: u16 = 59;
const COMMAND_AND_CONTROL: u64 = 1 << 20 | 1 << 18;

/// What the screen of this session shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Nobody is logged in here.
    LoginPage,
    /// The lock screen. It may still be fading in, with the desktop behind it.
    Locked,
    /// Somebody's desktop.
    Unlocked,
}

/// The state of the session that this program runs in.
pub fn state() -> Result<State> {
    // Only the agents of the login page run as root.
    if rustix::process::geteuid().is_root() {
        return Ok(State::LoginPage);
    }
    let session =
        cg::CGSessionCopyCurrentDictionary().context("macOS does not know our session")?;
    Ok(if is_locked(&session) {
        State::Locked
    } else {
        State::Unlocked
    })
}

fn is_locked(session: &CFDictionary) -> bool {
    // SAFETY: CFDictionary and NSDictionary are toll-free bridged, and Apple documents string keys for this one.
    let session: &NSDictionary<NSString, AnyObject> =
        unsafe { &*std::ptr::from_ref(session).cast() };
    // Undocumented, as the other one, and only there while the screen is locked. A description of the session that lacks what is
    // always there says nothing, and then it counts as locked.
    if session
        .objectForKey(&NSString::from_str("kCGSSessionOnConsoleKey"))
        .is_none()
    {
        return true;
    }
    // Not there means unlocked. Anything there but a number says nothing, and counts as locked.
    session
        .objectForKey(&NSString::from_str("CGSSessionScreenIsLocked"))
        .is_some_and(|value| value.downcast_ref::<NSNumber>().is_none_or(|n| n.as_bool()))
}

/// Locks the screen unless it is locked already or shows the login page.
pub fn lock() -> Result<()> {
    for _ in 0..ATTEMPTS {
        if state()? != State::Unlocked {
            return Ok(());
        }
        // The standard shortcut.
        for down in [true, false] {
            input::key(KEY_Q, down, false, COMMAND_AND_CONTROL)?;
        }
        let started = Instant::now();
        while state()? == State::Unlocked && started.elapsed() < LOCKED_WITHIN {
            thread::sleep(POLL);
        }
        // Or macOS treats both as held, and no password can be typed.
        for code in [KEY_COMMAND, KEY_CONTROL] {
            input::key(code, false, false, 0)?;
        }
    }
    if state()? == State::Unlocked {
        bail!("macOS did not lock the screen");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use objc2_core_foundation::{CFBoolean, CFString, CFType};

    use super::*;

    #[test]
    fn a_session_without_a_description_counts_as_locked() {
        let empty = CFDictionary::<CFString, CFType>::empty();
        assert!(is_locked(empty.as_opaque()));
    }

    #[test]
    fn only_a_clear_answer_counts_as_unlocked() {
        let on_console = CFString::from_static_str("kCGSSessionOnConsoleKey");
        let locked = CFString::from_static_str("CGSSessionScreenIsLocked");
        let yes = CFBoolean::new(true);
        let session = |value: Option<&CFType>| {
            let mut keys = vec![&*on_console];
            let mut values: Vec<&CFType> = vec![yes.as_ref()];
            if let Some(value) = value {
                keys.push(&locked);
                values.push(value);
            }
            CFDictionary::<CFString, CFType>::from_slices(&keys, &values)
        };
        assert!(!is_locked(session(None).as_opaque()));
        assert!(!is_locked(
            session(Some(CFBoolean::new(false).as_ref())).as_opaque()
        ));
        assert!(is_locked(
            session(Some(CFBoolean::new(true).as_ref())).as_opaque()
        ));
        let nonsense = CFString::from_static_str("yes");
        assert!(is_locked(session(Some(nonsense.as_ref())).as_opaque()));
    }
}
