//! Whether this login session is locked, and locking it. See ADR 0002.

use std::{
    ffi::{CStr, c_void},
    mem, thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use objc2::runtime::AnyObject;
use objc2_core_foundation::CFDictionary;
use objc2_core_graphics as cg;
use objc2_foundation::{NSDictionary, NSNumber, NSString};
use tracing::warn;

use crate::input;

/// The slowest of 100 locks in spike S8 took 1.3 s.
const LOCKED_WITHIN: Duration = Duration::from_secs(2);
/// How often to press the shortcut, if macOS does not lock directly.
const SHORTCUTS: u32 = 3;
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

/// Locks the screen unless it is locked already or shows the login page. `ours` says whether the screen still belongs to this
/// session, so that nobody else's is locked.
pub fn lock(ours: impl Fn() -> Result<bool>) -> Result<()> {
    lock_by((state, ours), (directly, shortcut, let_go), LOCKED_WITHIN)
}

/// Locks directly, and with the shortcut if that doesn't work. After each attempt it lets go of the keys, and hears whether that was
/// the shortcut.
fn lock_by(
    (state, ours): (impl Fn() -> Result<State>, impl Fn() -> Result<bool>),
    (directly, shortcut, let_go): (
        impl Fn() -> bool,
        impl Fn() -> Result<Vec<&'static str>>,
        impl Fn(bool) -> Result<()>,
    ),
    within: Duration,
) -> Result<()> {
    let mut held = Vec::new();
    for attempt in 0..=SHORTCUTS {
        if state()? != State::Unlocked {
            return Ok(());
        }
        ensure!(ours()?, "the screen went to another user");
        if attempt > 0 {
            held = shortcut()?;
        } else if !directly() {
            warn!("macOS does not lock the screen directly");
            continue;
        }
        let started = Instant::now();
        while state()? == State::Unlocked && started.elapsed() < within {
            thread::sleep(POLL);
        }
        let_go(attempt > 0)?;
    }
    if state()? != State::Unlocked {
        return Ok(());
    }
    ensure!(
        !held.is_empty(),
        "macOS did not lock the screen, though it takes no modifier key for held"
    );
    bail!(
        "macOS did not lock the screen. It takes these keys for held: {}",
        held.join(", ")
    )
}

/// Asks macOS to lock, without any key. Whether it could be asked.
fn directly() -> bool {
    // It returns 0 when it worked, but only the state of the session counts.
    lock_function().map(|lock| lock()).is_some()
}

/// Apple does not document this function. Looking for it at run time keeps us running if a new macOS removes it.
fn lock_function() -> Option<extern "C" fn() -> i32> {
    const FRAMEWORK: &CStr = c"/System/Library/PrivateFrameworks/login.framework/login";
    const NAME: &CStr = c"SACLockScreenImmediate";
    // SAFETY: both names end with a zero. The framework is never closed, so what is found in it stays.
    let found = unsafe {
        let framework = libc::dlopen(FRAMEWORK.as_ptr(), libc::RTLD_LAZY);
        if framework.is_null() {
            return None;
        }
        libc::dlsym(framework, NAME.as_ptr())
    };
    // SAFETY: a null pointer is `None`, and otherwise the function takes nothing and returns an int.
    unsafe { mem::transmute::<*mut c_void, Option<extern "C" fn() -> i32>>(found) }
}

/// Presses the standard shortcut, and returns the modifiers that macOS still took for held before that.
fn shortcut() -> Result<Vec<&'static str>> {
    // Or macOS would ask the user for it, and ignore the keys.
    ensure!(
        input::is_allowed(),
        "macOS did not lock the screen, and this program is not allowed under Accessibility"
    );
    // With anything else held, it would be another shortcut.
    let held = input::let_go()?;
    for down in [true, false] {
        input::key(KEY_Q, down, false, COMMAND_AND_CONTROL)?;
    }
    Ok(held)
}

/// Or macOS treats what the shortcut held, or an earlier session, as held, and no password can be typed.
fn let_go(after_shortcut: bool) -> Result<()> {
    if after_shortcut {
        for code in [KEY_COMMAND, KEY_CONTROL] {
            input::key(code, false, false, 0)?;
        }
    }
    input::let_go().map(drop)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use objc2_core_foundation::{CFBoolean, CFString, CFType};

    use super::*;

    /// What is done until the `works`th attempt locks the screen, and the result. Nothing is really locked.
    fn attempts(is_there: bool, works: usize, ours: bool) -> (Vec<&'static str>, Result<()>) {
        let done = RefCell::new(Vec::new());
        let state = || {
            let tried = done.borrow().iter().filter(|it| **it != "let go").count();
            Ok(if tried >= works {
                State::Locked
            } else {
                State::Unlocked
            })
        };
        let directly = || {
            if is_there {
                done.borrow_mut().push("directly");
            }
            is_there
        };
        let shortcut = || {
            done.borrow_mut().push("shortcut");
            Ok(vec!["Fn"])
        };
        let let_go = |after_shortcut| {
            assert_eq!(after_shortcut, done.borrow().last() == Some(&"shortcut"));
            done.borrow_mut().push("let go");
            Ok(())
        };
        let ways = (directly, shortcut, let_go);
        let result = lock_by((state, || Ok(ours)), ways, Duration::ZERO);
        (done.into_inner(), result)
    }

    #[test]
    fn the_shortcut_is_only_for_when_macos_does_not_lock_directly() {
        let (done, result) = attempts(true, 1, true);
        assert_eq!(done, ["directly", "let go"]);
        result.unwrap();
        let (done, result) = attempts(true, 2, true);
        assert_eq!(done, ["directly", "let go", "shortcut", "let go"]);
        result.unwrap();
        let (done, result) = attempts(false, 1, true);
        assert_eq!(done, ["shortcut", "let go"]);
        result.unwrap();
        // Locked already.
        let (done, result) = attempts(true, 0, true);
        assert!(done.is_empty());
        result.unwrap();
    }

    #[test]
    fn a_screen_that_stays_unlocked_is_an_error_that_names_the_keys() {
        let (done, result) = attempts(true, usize::MAX, true);
        assert_eq!(done.iter().filter(|it| **it == "shortcut").count(), 3);
        assert!(result.unwrap_err().to_string().ends_with("held: Fn"));
    }

    #[test]
    fn nobody_elses_screen_is_locked() {
        let (done, result) = attempts(true, 1, false);
        assert!(done.is_empty());
        result.unwrap_err();
    }

    /// Only looks for it: calling it would lock this Mac.
    #[test]
    fn macos_can_lock_directly() {
        assert!(lock_function().is_some());
    }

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
