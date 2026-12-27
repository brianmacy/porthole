//! Every macOS call. The only crate with unsafe code, behind functions that are safe to call.

pub mod animations;
pub mod app;
pub mod capture;
pub mod clipboard;
pub mod cursor;
pub mod dates;
pub mod devices;
pub mod display;
pub mod drag;
pub mod heap;
pub mod input;
pub mod keyboard;
pub mod login_item;
pub mod password;
pub mod porthole;
pub mod power;
pub mod preferences;
pub mod root_only;
pub mod session;
pub mod settings;
pub mod signature;
pub mod status_item;
pub mod threads;
pub mod usage;
pub mod video;
pub mod window;

use std::{sync::mpsc, time::Duration};

use anyhow::{Context, Result, anyhow};
use block2::RcBlock;
use objc2_foundation::NSError;
use objc2_quartz_core::CACurrentMediaTime;

/// How long macOS may take to answer.
const REPLY_TIMEOUT: Duration = Duration::from_secs(10);

/// Seconds on the clock that frame times use.
pub fn now() -> f64 {
    CACurrentMediaTime()
}

fn failure(error: &NSError) -> anyhow::Error {
    anyhow!(
        "{} ({} {})",
        error.localizedDescription(),
        error.domain(),
        error.code()
    )
}

fn raw_failure(error: *mut NSError) -> anyhow::Error {
    // SAFETY: completion handlers receive nil or a valid NSError that lives for the call.
    unsafe { error.as_ref() }.map_or_else(|| anyhow!("no reason given"), failure)
}

/// Waits for a call that reports only success or failure.
fn wait_for(
    what: &'static str,
    begin: impl FnOnce(&block2::DynBlock<dyn Fn(*mut NSError)>),
) -> Result<()> {
    let (send, reply) = mpsc::channel();
    let done = RcBlock::new(move |error: *mut NSError| {
        let result = if error.is_null() {
            Ok(())
        } else {
            Err(raw_failure(error))
        };
        // The receiver is gone only after a timeout, which is already reported.
        let _ = send.send(result);
    });
    begin(&done);
    reply
        .recv_timeout(REPLY_TIMEOUT)
        .with_context(|| format!("{what}: no answer"))?
        .context(what)
}
