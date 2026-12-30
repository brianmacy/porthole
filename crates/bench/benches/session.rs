//! Prints how fast a session is and what it costs. `cargo bench -p bench`, best with nothing else running.

use std::{
    env, io,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use anyhow::Result;
use bench::{Change, Cost, Drag, Road, Session, Setup, Way};
use tracing_subscriber::EnvFilter;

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

/// The same, but much worse, as at the edge of a wireless network: 2% loss.
const LOSSY: Road = Road {
    loses_every: 50,
    ..AWAY
};

/// A slow uplink: 10 Mbit/s, 20 ms there and back.
const SLOW: Road = Road {
    speed: 10e6 / 8.0,
    delay: Duration::from_millis(10),
    loses_every: 0,
};
/// Fast, but far away: 200 Mbit/s, 100 ms there and back.
const FAR: Road = Road {
    speed: 200e6 / 8.0,
    delay: Duration::from_millis(50),
    loses_every: 0,
};
/// In the same home: 400 Mbit/s, 4 ms there and back.
const HOME: Road = Road {
    speed: 400e6 / 8.0,
    delay: Duration::from_millis(2),
    loses_every: 0,
};
/// More than arrives during a measurement.
const ENDLESS: u64 = 4 << 30;

/// Median, 95th percentile and maximum, in milliseconds, or that there is nothing to measure.
fn summary(seconds: Vec<f64>) -> String {
    with_percentile(95, seconds)
}

/// The same with the 99th percentile.
fn tail(seconds: Vec<f64>) -> String {
    with_percentile(99, seconds)
}

fn with_percentile(high: usize, mut seconds: Vec<f64>) -> String {
    if seconds.is_empty() {
        return format!("{:>7} {:>7} {:>7}", "-", "-", "-");
    }
    seconds.sort_unstable_by(f64::total_cmp);
    let at = |percent: usize| {
        let index = (seconds.len() * percent / 100).min(seconds.len() - 1);
        seconds[index] * 1000.0
    };
    format!("{:7.2} {:7.2} {:7.2}", at(50), at(high), at(100))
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
    for (count, way) in [Way::ToHost, Way::ToViewer].into_iter().enumerate() {
        const MEGABYTES: usize = 1000;
        let started = Instant::now();
        let ((), used) = session.cost(|session| {
            session.send_file(way, MEGABYTES as u64 * 1_000_000)?;
            session.files(count + 1)
        })?;
        let speed = MEGABYTES as f64 / started.elapsed().as_secs_f64();
        println!("a file, {way:?}: {speed:.0} MB/s");
        cost("  a megabyte", used, MEGABYTES);
    }
    Ok(())
}

/// Presses keys while something else is on its way.
fn away(road: Road, what: &str, busy: impl FnOnce(&Session) -> Result<()>) -> Result<()> {
    let session = Session::start(Setup {
        road: Some(road),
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

/// Other programs that take all the processor time they get, as a build does. They end with this.
struct Others(Vec<Child>);

impl Others {
    /// Two for each core.
    fn start() -> Result<Self> {
        let mut others = Self(Vec::new());
        for _ in 0..2 * thread::available_parallelism()?.get() {
            let mut other = Command::new("/usr/bin/yes");
            others.0.push(other.stdout(Stdio::null()).spawn()?);
        }
        Ok(others)
    }
}

impl Drop for Others {
    fn drop(&mut self) {
        for other in &mut self.0 {
            if let Err(e) = other.kill().and_then(|()| other.wait()) {
                eprintln!("{} may still run: {e}", other.id());
            }
        }
    }
}

fn on_a_busy_mac() -> Result<()> {
    let session = Session::start(HERE)?;
    keys(&session, 50)?;
    let _others = Others::start()?;
    thread::sleep(Duration::from_millis(500));
    let (arrived, shown) = keys(&session, 200)?;
    delay("key press to the host's app", arrived);
    delay("key press to the changed pixel", shown);
    let scrolled = session.changes(Change::Scroll, 180, 60.0)?;
    delay("scrolling at 60 Hz, to its display", scrolled);
    Ok(())
}

fn text_before(road: Road) -> Result<()> {
    away(road, "nothing else", |_| Ok(()))?;
    away(road, "4 MB of text before it", |session| {
        session.paste(4 << 20)
    })
}

/// Pastes one text after the other, with nothing else on its way.
fn texts(road: Road, what: &str) -> Result<()> {
    let session = Session::start(Setup {
        road: Some(road),
        ..HERE
    })?;
    thread::sleep(Duration::from_millis(300));
    let mut times = Vec::new();
    for count in 1..=6 {
        let started = Instant::now();
        session.paste(4 << 20)?;
        session.pasted(count)?;
        times.push(started.elapsed().as_secs_f64());
    }
    delay(&format!("4 MB of text to the host, {what}"), times);
    Ok(())
}

fn from_away() -> Result<()> {
    text_before(AWAY)?;
    away(AWAY, "copying a file to the host", |session| {
        session.send_file(Way::ToHost, ENDLESS)
    })?;
    let session = Session::start(Setup {
        road: Some(AWAY),
        ..HERE
    })?;
    let mut delays = Vec::new();
    thread::scope(|scope| {
        let video = scope.spawn(|| session.changes(Change::Video, 120, 30.0));
        thread::sleep(Duration::from_millis(1000));
        for _ in 0..25 {
            delays.push(session.pointer()?);
            thread::sleep(Duration::from_millis(100));
        }
        let shown = video.join().expect("the video thread")?;
        let (first, later) = shown.split_at(30);
        delay("video from away, its first second", first.to_vec());
        delay("video from away, later", later.to_vec());
        anyhow::Ok(())
    })?;
    delay("a new mouse pointer during a video", delays);
    Ok(())
}

/// Keys while a file is on its way, and how fast files are.
fn files() -> Result<()> {
    let start = |road| {
        let road = Some(road);
        Session::start(Setup { road, ..HERE })
    };
    println!("  10 Mbit/s, 20 ms there and back");
    for (what, way) in [
        ("nothing else", None),
        ("a file to the host", Some(Way::ToHost)),
        ("a file from the host", Some(Way::ToViewer)),
    ] {
        let session = start(SLOW)?;
        if let Some(way) = way {
            session.send_file(way, ENDLESS)?;
            // It has found its speed by then.
            thread::sleep(Duration::from_secs(3));
        }
        let files = || way.map_or(0, |way| session.arrived(way));
        let before = files();
        let started = Instant::now();
        let (mut arrived, mut shown) = (Vec::new(), Vec::new());
        for _ in 0..200 {
            let (there, back) = session.key()?;
            arrived.push(there);
            shown.push(back);
            thread::sleep(Duration::from_millis(20));
        }
        let speed = (files() - before) as f64 / started.elapsed().as_secs_f64();
        delay(&format!("key press to the app, {what}"), arrived);
        delay("  to the changed pixel", shown);
        println!("  meanwhile {:.2} MB/s of files", speed / 1e6);
    }
    for (what, road, bytes) in [
        ("10 Mbit/s, 20 ms", SLOW, 5_000_000),
        ("200 Mbit/s, 100 ms", FAR, 100_000_000),
    ] {
        for way in [Way::ToHost, Way::ToViewer] {
            let session = start(road)?;
            let started = Instant::now();
            session.send_file(way, bytes)?;
            session.files(1)?;
            let speed = bytes as f64 / started.elapsed().as_secs_f64() / 1e6;
            println!("a file, {what}, {way:?}: {speed:.2} MB/s");
        }
    }
    println!("  50 Mbit/s, 20 ms there and back, a video of 1280x720 at 30 Hz");
    for (what, way) in [
        ("nothing else", None),
        ("a file from the host", Some(Way::ToViewer)),
    ] {
        let session = start(Road {
            loses_every: 0,
            ..AWAY
        })?;
        if let Some(way) = way {
            session.send_file(way, ENDLESS)?;
            thread::sleep(Duration::from_secs(1));
        }
        let files = || way.map_or(0, |way| session.arrived(way));
        let before = files();
        let started = Instant::now();
        let shown = session.changes(Change::Video, 150, 30.0)?;
        let speed = (files() - before) as f64 / started.elapsed().as_secs_f64();
        delay(&format!("video, to its display, {what}"), shown);
        println!("  meanwhile {:.2} MB/s of files", speed / 1e6);
    }
    Ok(())
}

/// Pictures from away, with and without losses.
fn losses() -> Result<()> {
    println!("{:46} {:>7} {:>7} {:>7}", "", "p50", "p99", "worst");
    for loses_every in [0, 1000, 100] {
        for delay in [20, 50, 100] {
            let session = Session::start(Setup {
                road: Some(Road {
                    speed: AWAY.speed,
                    delay: Duration::from_millis(delay / 2),
                    loses_every,
                }),
                ..HERE
            })?;
            let share = 100.0 / loses_every.max(1) as f64 * f64::from(loses_every > 0);
            let what = format!("{share}% loss, {delay} ms");
            // It has found its speed by then.
            session.changes(Change::Scroll, 120, 60.0)?;
            let scrolled = session.changes(Change::Scroll, 600, 60.0)?;
            println!("{:46} {} ms", format!("scrolling, {what}"), tail(scrolled));
            // Faster than anybody can, it would become a video.
            let switch = |_| {
                thread::sleep(Duration::from_millis(350));
                session.change(Change::Switch)
            };
            let switched: Result<_> = (0..20).map(switch).collect();
            println!("{:46} {} ms", "  switching windows", tail(switched?));
            // It takes a moment to begin.
            session.changes(Change::Video, 30, 30.0)?;
            let video = session.changes(Change::Video, 150, 30.0)?;
            println!(
                "{:46} {} ms",
                "  a video, after its first second",
                tail(video)
            );
        }
    }
    Ok(())
}

/// A connection that gets slower while it is used, as when a Mac leaves its network for a phone's.
fn slower() -> Result<()> {
    let session = Session::start(Setup {
        road: Some(Road {
            loses_every: 0,
            ..AWAY
        }),
        ..HERE
    })?;
    let scroll = |what: &str, count| {
        let shown = session.changes(Change::Scroll, count, 60.0)?;
        delay(&format!("scrolling, {what}"), shown);
        anyhow::Ok(())
    };
    scroll("50 Mbit/s", 300)?;
    session.set_speed(SLOW.speed)?;
    scroll("just after a change to 10 Mbit/s", 120)?;
    scroll("later", 300)?;
    session.send_file(Way::ToViewer, ENDLESS)?;
    thread::sleep(Duration::from_secs(3));
    let (arrived, shown) = keys(&session, 200)?;
    delay("key press to the app, a file from the host", arrived);
    delay("  to the changed pixel", shown);
    session.set_speed(AWAY.speed)?;
    scroll("with the file, just after a change to 50 Mbit/s", 120)?;
    scroll("later", 300)
}

/// `--drawn` drags one that the benchmark draws, so the screen may be off. Otherwise macOS does it.
fn window(size: (u16, u16)) -> Result<Drag> {
    if env::args().any(|it| it == "--drawn") {
        Ok(Drag::drawn(size))
    } else {
        Drag::start(size)
    }
}

/// A window that is dragged over a detailed background, by a real macOS.
fn dragged() -> Result<()> {
    drags(
        10.0,
        &[60.0, 120.0],
        &[
            ("this Mac", None),
            ("400 Mbit/s, 4 ms", Some(HOME)),
            ("50 Mbit/s, 20 ms, 0.2% loss", Some(AWAY)),
        ],
    )
}

/// Each drag lasts so many `seconds`, with so many steps per second.
fn drags(seconds: f64, speeds: &[f64], roads: &[(&str, Option<Road>)]) -> Result<()> {
    const SIZE: (u16, u16) = (2560, 1600);
    let mut drag = window(SIZE)?;
    for (what, road) in roads {
        let setup = Setup {
            size: SIZE,
            paints: true,
            road: *road,
        };
        let session = Session::watch(setup, &drag)?;
        // It finds its speed.
        session.drag(&mut drag, 2.0, 60.0)?;
        session.rests(&drag)?;
        for &hertz in speeds {
            let (went, used) = session.cost(|session| session.drag(&mut drag, seconds, hertz))?;
            println!(
                "{:46} {:.0} pictures/s of {:.0}, {:.0}% of a core",
                format!("dragging at {hertz} Hz, {what}"),
                went.shown,
                went.captured,
                used.usage.processor / seconds * 100.0
            );
            delay("  from the host's screen to the viewer", went.delays);
            delay("  from one picture to the next", went.gaps);
            let (after, different) = session.rests(&drag)?;
            println!(
                "{:46} {:7.0} ms later, {different} bytes differ",
                "  the last picture at rest",
                after * 1000.0
            );
        }
    }
    Ok(())
}

/// How a drag begins from away. A pause before each makes the host forget the one before.
fn drags_begin() -> Result<()> {
    const SIZE: (u16, u16) = (2560, 1600);
    const TIMES: usize = 8;
    let mut drag = window(SIZE)?;
    let setup = Setup {
        size: SIZE,
        paints: true,
        road: Some(AWAY),
    };
    let session = Session::watch(setup, &drag)?;
    // It finds its speed.
    session.drag(&mut drag, 2.0, 60.0)?;
    let mut all = [const { (0.0, Vec::new()) }; 2];
    for _ in 0..TIMES {
        let (after, different) = session.rests(&drag)?;
        println!("at rest after {after:.2} s, {different} bytes differ");
        thread::sleep(Duration::from_millis(2500));
        let went = session.drag_begins(&mut drag, 2.5, 60.0)?;
        for ((shown, delays), went) in all.iter_mut().zip(went) {
            *shown += went.shown / TIMES as f64;
            delays.extend(went.delays);
        }
    }
    for (when, (shown, delays)) in ["the first second", "then"].iter().zip(all) {
        println!("{when:46} {shown:.1} pictures/s");
        delay("  from the host's screen to the viewer", delays);
    }
    let (_, different) = session.rests(&drag)?;
    println!("at rest {different} bytes differ");
    Ok(())
}

/// So many `times`, each for so many `seconds`.
fn dragged_on_another_road(times: usize, seconds: f64) -> Result<()> {
    const SIZE: (u16, u16) = (2560, 1600);
    let mut drag = window(SIZE)?;
    let session = Session::watch(
        Setup {
            size: SIZE,
            paints: true,
            road: Some(AWAY),
        },
        &drag,
    )?;
    session.drag(&mut drag, 2.0, 60.0)?;
    for _ in 0..times {
        session.set_speed(AWAY.speed)?;
        let went = session.drag_on_another_road(&mut drag, seconds, 60.0, SLOW.speed)?;
        for (when, went) in ["before", "the first second after", "later"]
            .iter()
            .zip(went)
        {
            println!(
                "{when:46} {:.0} pictures/s of {:.0}",
                went.shown, went.captured
            );
            delay("  from the host's screen to the viewer", went.delays);
            delay("  from one picture to the next", went.gaps);
        }
        let (_, different) = session.rests(&drag)?;
        println!("at rest {different} bytes differ");
    }
    Ok(())
}

type Part = (&'static str, &'static str, fn() -> Result<()>);

/// What the host learns from the viewer, for the bit rate of video.
fn speed() -> Result<()> {
    let session = Session::start(Setup {
        road: Some(AWAY),
        ..HERE
    })?;
    for speed in [AWAY.speed, SLOW.speed, AWAY.speed] {
        session.set_speed(speed)?;
        for seconds in [1, 2] {
            let shown = session.changes(Change::Video, 30, 30.0)?;
            println!(
                "{:3.0} Mbit/s, after {seconds} s: {:5.1} Mbit/s",
                speed * 8e-6,
                session.speed() as f64 * 8e-6
            );
            delay("  video, to its display", shown);
        }
    }
    Ok(())
}

/// `cargo bench -p bench -- busy` measures only that part.
const PARTS: [Part; 14] = [
    ("here", "On this Mac", at_full_speed),
    (
        "busy",
        "The same, with two other programs for each core",
        on_a_busy_mac,
    ),
    (
        "away",
        "From away: 50 Mbit/s, 20 ms there and back, 0.2% loss",
        from_away,
    ),
    ("lossy", "The same, with 2% loss", || text_before(LOSSY)),
    ("texts", "How long text takes from away", || {
        texts(AWAY, "0.2% loss")?;
        texts(LOSSY, "2% loss")
    }),
    ("files", "Files between the Macs", files),
    ("losses", "Pictures from away: 50 Mbit/s", losses),
    ("speed", "The speed that the host hears of", speed),
    (
        "slower",
        "A connection that changes: 20 ms there and back",
        slower,
    ),
    (
        "drag",
        "A real window that is dragged on a virtual display",
        dragged,
    ),
    (
        "slower-drag",
        "The same, on a connection that slows down from 50 to 10 Mbit/s halfway",
        || dragged_on_another_road(1, 12.0),
    ),
    ("slower-drags", "The same, ten times", || {
        dragged_on_another_road(10, 8.0)
    }),
    (
        "drag-begins",
        "How a drag begins from away: 50 Mbit/s, 20 ms, 0.2% loss",
        drags_begin,
    ),
    ("short-drag", "The same, but only one short drag", || {
        drags(3.0, &[60.0], &[("this Mac", None)])
    }),
];

fn main() -> Result<()> {
    // `RUST_LOG=rd_agent=info` shows what the agent logs.
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env())
        .with_writer(io::stderr)
        .init();
    // Cargo adds `--bench`.
    let wanted: Vec<_> = env::args()
        .skip(1)
        .filter(|it| !it.starts_with('-'))
        .collect();
    println!("{:46} {:>7} {:>7} {:>7}", "", "p50", "p95", "worst");
    let mut parts = PARTS.into_iter();
    let result = parts.try_for_each(|(name, what, measure)| {
        if wanted.is_empty() || wanted.iter().any(|it| it == name) {
            println!("{what}");
            measure()?;
        }
        Ok(())
    });
    // An encoder that is still being made finishes first.
    thread::sleep(Duration::from_secs(1));
    result
}
