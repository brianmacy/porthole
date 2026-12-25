//! Ends a test that hangs. The clipboard can stop the main thread and everything that waits for it, so this is a thread of its own
//! that needs neither that nor tokio.

use std::{
    process,
    sync::{Mutex, PoisonError},
    thread,
    time::{Duration, Instant},
};

/// For each part. The longest one takes about 15 s.
const LIMIT: Duration = Duration::from_secs(60);

static PART: Mutex<Option<(&str, Instant)>> = Mutex::new(None);

/// The test is in this part from now on. The first call starts the watchdog.
pub fn part(name: &'static str) {
    let now = Some((name, Instant::now()));
    let before = std::mem::replace(&mut *lock(), now);
    if before.is_none() {
        thread::spawn(watch);
    }
}

fn watch() {
    loop {
        thread::sleep(Duration::from_millis(500));
        if let Some((name, since)) = *lock()
            && since.elapsed() > LIMIT
        {
            eprintln!("Error: hangs for {LIMIT:?} in: {name}");
            // Unlike an ordinary end this runs nothing that could hang as well.
            process::abort();
        }
    }
}

fn lock() -> std::sync::MutexGuard<'static, Option<(&'static str, Instant)>> {
    PART.lock().unwrap_or_else(PoisonError::into_inner)
}
