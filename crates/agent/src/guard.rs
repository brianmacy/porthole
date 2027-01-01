//! Keeps the desktop away from a viewer whose user has not logged in to macOS, and locks it when they leave.
//! See ADR 0002.

use std::{
    thread,
    time::{Duration, Instant},
};

use anyhow::{Result, anyhow};
use mac_sys::{
    capture::{Capture, Content, Event},
    session::{self, State},
};
use tokio::{
    sync::watch,
    task::spawn_blocking,
    time::{sleep, sleep_until},
};
use tracing::{error, info};

use crate::seat::Seat;

/// macOS lists the lock screen's windows only a moment after locking.
const LISTED_WITHIN: Duration = Duration::from_secs(3);
const POLL: Duration = Duration::from_millis(50);
const RETRY: Duration = Duration::from_secs(1);
/// Each wait is twice as long as the one before, up to this. Every attempt types a shortcut into the desktop.
const SLOWEST_RETRY: Duration = Duration::from_secs(30);
/// In a row, before the screen counts as unlocked.
const ANSWERS: u32 = 2;

/// Locks if necessary and captures the lock screen alone. `None` at the login page, which has nothing to hide.
pub fn capture<H>(display: u32, seat: &Seat, handler: impl Fn() -> H) -> Result<Option<Capture>>
where
    H: Fn(Event) + Send + Sync + 'static,
{
    if session::state()? == State::LoginPage {
        return Ok(None);
    }
    let started = Instant::now();
    session::lock(|| seat.is_ours())?;
    let locked = started.elapsed();
    loop {
        match Capture::start(display, Content::LockScreen, handler()) {
            Ok(capture) => {
                info!(?locked, ready = ?started.elapsed(), "showing only the lock screen");
                return Ok(Some(capture));
            }
            Err(e) if started.elapsed() > locked + LISTED_WITHIN => return Err(e),
            Err(_) => thread::sleep(POLL),
        }
    }
}

/// Waits until the user has logged in. One answer of macOS is not enough to show the desktop.
pub async fn unlocked() -> Result<()> {
    let mut answers = 0;
    while answers < ANSWERS {
        sleep(POLL).await;
        answers = match session::state()? {
            State::Unlocked => answers + 1,
            _ => 0,
        };
    }
    info!("unlocked");
    Ok(())
}

/// Whether a new session has to start at the lock screen, although the daemon says that its user has logged in. This side has
/// the only clock for that: the screen may have been locked just before the viewer was back.
pub async fn is_locked(seat: &Seat) -> Result<bool> {
    let _finished = seat.locking.lock().await;
    is_locked_by(session::state).await
}

/// One answer of macOS is not enough to say that it is not locked, as in [`unlocked`].
async fn is_locked_by(mut state: impl FnMut() -> Result<State>) -> Result<bool> {
    for answer in 0..ANSWERS {
        if answer > 0 {
            sleep(POLL).await;
        }
        if matches!(state()?, State::Locked | State::Unclear) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// When to lock, if nobody comes back before.
pub type Deadline = Option<tokio::time::Instant>;

/// Locks whenever a deadline passes. Returns when nobody can set one any more.
pub async fn lock_when_left(mut deadlines: watch::Receiver<Deadline>, seat: Seat) {
    let mut retry = RETRY;
    loop {
        let deadline = *deadlines.borrow_and_update();
        let passed = async {
            match deadline {
                Some(deadline) => sleep_until(deadline).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            changed = deadlines.changed() => match changed {
                Ok(()) => continue,
                Err(_) => return,
            },
            () = passed => {}
        }
        let locking = seat.locking.lock().await;
        // A viewer may have come back at the same moment.
        if *deadlines.borrow() != deadline {
            continue;
        }
        let locked = lock(&seat).await;
        drop(locking);
        if let Err(e) = locked {
            error!("could not lock: {e:#}");
            tokio::select! {
                () = sleep(retry) => retry = SLOWEST_RETRY.min(2 * retry),
                changed = deadlines.changed() => match changed {
                    Ok(()) => retry = RETRY,
                    Err(_) => return,
                },
            }
            continue;
        }
        retry = RETRY;
        if deadlines.changed().await.is_err() {
            return;
        }
    }
}

/// Locks this session, unless the screen already went to another one.
pub async fn lock(seat: &Seat) -> Result<()> {
    if !seat.is_ours()? {
        return Ok(());
    }
    let ours = {
        let seat = seat.clone();
        move || seat.is_ours()
    };
    spawn_blocking(move || session::lock(ours))
        .await
        .map_err(|e| anyhow!(e))??;
    info!("locked");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn answers(states: &[State]) -> bool {
        let mut states = states.iter();
        is_locked_by(|| Ok(*states.next().unwrap())).await.unwrap()
    }

    #[tokio::test]
    async fn one_answer_is_not_enough_to_count_as_unlocked() {
        assert!(answers(&[State::Locked]).await);
        assert!(answers(&[State::Unlocked, State::Locked]).await);
        assert!(answers(&[State::Unclear]).await);
        assert!(answers(&[State::Unlocked, State::Unclear]).await);
        assert!(!answers(&[State::Unlocked, State::Unlocked]).await);
        assert!(!answers(&[State::LoginPage, State::LoginPage]).await);
        assert!(is_locked_by(|| anyhow::bail!("looked")).await.is_err());
    }
}
