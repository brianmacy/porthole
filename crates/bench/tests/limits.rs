//! What a session may cost, counted in things that hardly depend on the Mac: kernel calls and memory. Memory is almost the
//! same each time. A busy Mac needs up to a third more calls, so their limits leave room for that. The limits of memory
//! are so close that one more copy of each update breaks them. Raise a limit only on purpose. How fast it is depends on the Mac: `cargo bench -p bench` measures that.

use std::{thread, time::Duration};

use anyhow::{Result, ensure};
use bench::{Change, Session, Setup};

/// For one key or one picture, viewer, daemon and agent together.
struct Limit {
    /// Ordinary calls of the kernel.
    calls: f64,
    /// Kilobytes of memory asked for, which every copy needs.
    kilobytes: f64,
}

fn check(
    session: &Session,
    what: &str,
    count: usize,
    limit: Limit,
    step: impl Fn() -> Result<()>,
) -> Result<()> {
    // Buffers grow at first.
    step()?;
    let ((), cost) = session.cost(|_| {
        for _ in 0..count {
            step()?;
            // Or what is still on its way counts for the next one.
            thread::sleep(Duration::from_millis(2));
        }
        Ok(())
    })?;
    let calls = f64::from(cost.usage.calls) / count as f64;
    let kilobytes = cost.bytes as f64 / 1000.0 / count as f64;
    println!(
        "{what}: {calls:.1} calls of {}, {kilobytes:.1} KB of {}",
        limit.calls, limit.kilobytes
    );
    ensure!(calls <= limit.calls, "{what} takes too many kernel calls");
    ensure!(kilobytes <= limit.kilobytes, "{what} takes too much memory");
    Ok(())
}

fn main() -> Result<()> {
    let session = Session::start(Setup {
        size: (1280, 800),
        // Not every Mac that tests has a screen.
        paints: false,
        road: None,
    })?;
    let key = || session.key().map(drop);
    let change = |change| session.change(change).map(drop);
    let limit = |calls, kilobytes| Limit { calls, kilobytes };
    check(&session, "a key", 100, limit(200.0, 60.0), key)?;
    let scroll = || change(Change::Scroll);
    check(&session, "scrolling", 40, limit(800.0, 640.0), scroll)?;
    let switch = || change(Change::Switch);
    check(
        &session,
        "switching windows",
        20,
        limit(800.0, 670.0),
        switch,
    )?;
    // The clipboard may take 250 ms, but only a paste waits for it. The best of a few, since the Mac may be busy.
    let mut best = f64::INFINITY;
    for _ in 0..5 {
        best = best.min(session.key_after_copy()?);
    }
    println!("a key right after a copy: {:.0} ms", best * 1000.0);
    ensure!(best < 0.1, "a key waits for the clipboard");
    Ok(())
}
