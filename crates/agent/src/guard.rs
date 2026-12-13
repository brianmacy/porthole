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

/// Locks if necessary and captures the lock screen alone. `None` at the login page, which has nothing to hide.
pub fn capture<H>(display: u32, handler: impl Fn() -> H) -> Result<Option<Capture>>
where
    H: Fn(Event) + Send + Sync + 'static,
{
    if session::state()? == State::LoginPage {
        return Ok(None);
    }
    let started = Instant::now();
    session::lock()?;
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

/// Waits until the user has logged in.
pub async fn unlocked() -> Result<()> {
    while session::state()? != State::Unlocked {
        sleep(POLL).await;
    }
    info!("unlocked");
    Ok(())
}

/// When to lock, if nobody comes back before.
pub type Deadline = Option<tokio::time::Instant>;

/// Locks whenever a deadline passes. Returns when nobody can set one any more.
pub async fn lock_when_left(mut deadlines: watch::Receiver<Deadline>, seat: Seat) {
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
        if let Err(e) = lock(&seat).await {
            error!("could not lock: {e:#}");
            sleep(RETRY).await;
            continue;
        }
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
    spawn_blocking(session::lock)
        .await
        .map_err(|e| anyhow!(e))??;
    info!("locked");
    Ok(())
}
