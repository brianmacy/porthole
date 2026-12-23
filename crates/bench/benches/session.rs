//! Prints how fast a session is and what it costs. `cargo bench -p bench`, best with nothing else running.

use std::{thread, time::Duration};

use anyhow::Result;
use bench::{Change, Cost, Road, Session, Setup};

/// What a window on a 27-inch display has.
const SIZE: (u16, u16) = (2560, 1440);
const HERE: Setup = Setup {
    size: SIZE,
    paints: true,
    road: None,
};
/// A connection from away: 50 Mbit/s, 20 ms there and back, and a little loss.
const AWAY: Road = Road {
    speed: 50e6 / 8.0,
    delay: Duration::from_millis(10),
    loses_every: 500,
};

/// Median, 95th percentile and maximum, in milliseconds.
fn summary(mut seconds: Vec<f64>) -> String {
    seconds.sort_unstable_by(f64::total_cmp);
    let at = |percent: usize| {
        let index = (seconds.len() * percent / 100).min(seconds.len() - 1);
        seconds[index] * 1000.0
    };
    format!("{:7.2} {:7.2} {:7.2}", at(50), at(95), at(100))
}

fn delay(what: &str, seconds: Vec<f64>) {
    println!("{what:46} {} ms", summary(seconds));
}

fn cost(what: &str, cost: Cost, count: usize) {
    let each = |all: f64| all / count as f64;
    println!(
        "{what:46} {:.2} ms CPU, {:.1} calls, {:.1} Mach calls, {:.1} switches, {:.1} blocks, {:.1} KB of memory each",
        each(cost.usage.processor * 1000.0),
        each(cost.usage.calls.into()),
        each(cost.usage.mach_calls.into()),
        each(cost.usage.switches.into()),
        each(cost.blocks as f64),
        each(cost.bytes as f64 / 1000.0),
    );
}

/// Presses `count` keys, one after the other.
fn keys(session: &Session, count: usize) -> Result<(Vec<f64>, Vec<f64>)> {
    let mut delays = (Vec::new(), Vec::new());
    for _ in 0..count {
        let (arrived, shown) = session.key()?;
        delays.0.push(arrived);
        delays.1.push(shown);
        thread::sleep(Duration::from_millis(5));
    }
    Ok(delays)
}

fn at_full_speed() -> Result<()> {
    let session = Session::start(HERE)?;
    keys(&session, 50)?;
    let ((arrived, shown), used) = session.cost(|session| keys(session, 300))?;
    delay("key press to the host's app", arrived);
    delay("key press to the changed pixel", shown);
    cost("  a key", used, 300);
    for (name, change, count) in [
        ("scrolling at 60 Hz", Change::Scroll, 180),
        ("video of 1280x720 at 30 Hz", Change::Video, 60),
    ] {
        let hertz = if change == Change::Video { 30.0 } else { 60.0 };
        let (delays, used) = session.cost(|session| session.changes(change, count, hertz))?;
        delay(&format!("{name}, to its display"), delays);
        cost("  a picture", used, count);
    }
    let switch = |session: &Session| (0..30).map(|_| session.change(Change::Switch)).collect();
    let (delays, used) = session.cost::<Vec<f64>>(switch)?;
    delay("switching windows, to its display", delays);
    cost("  a switch", used, 30);
    Ok(())
}

/// Presses keys while something else is on its way.
fn away(what: &str, busy: impl FnOnce(&Session) -> Result<()>) -> Result<()> {
    let session = Session::start(Setup {
        road: Some(AWAY),
        ..HERE
    })?;
    thread::sleep(Duration::from_millis(300));
    busy(&session)?;
    let mut delays = Vec::new();
    for _ in 0..100 {
        delays.push(session.key()?.0);
    }
    delay(&format!("key press to the app, {what}"), delays);
    Ok(())
}

fn main() -> Result<()> {
    // What `cargo test --benches` passes: only see whether it works.
    println!("{:46} {:>7} {:>7} {:>7}", "", "p50", "p95", "worst");
    at_full_speed()?;
    println!("From away: 50 Mbit/s, 20 ms there and back, 0.2% loss");
    away("nothing else", |_| Ok(()))?;
    away("4 MB of text before it", |session| session.paste(4 << 20))?;
    let mut copying = None;
    away("copying files to the host", |session| {
        copying = Some(session.copy_files());
        Ok(())
    })?;
    drop(copying);
    let session = Session::start(Setup {
        road: Some(AWAY),
        ..HERE
    })?;
    let mut delays = Vec::new();
    thread::scope(|scope| {
        let video = scope.spawn(|| session.changes(Change::Video, 90, 30.0));
        thread::sleep(Duration::from_millis(500));
        for _ in 0..20 {
            delays.push(session.pointer()?);
            thread::sleep(Duration::from_millis(100));
        }
        let shown = video.join().expect("the video thread")?;
        delay("video from away, to its display", shown);
        anyhow::Ok(())
    })?;
    delay("a new mouse pointer during a video", delays);
    Ok(())
}
