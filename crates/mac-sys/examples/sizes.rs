//! Creates virtual displays, changes their size, and fails if one was too large for a moment:
//! `cargo run -p mac-sys --example sizes`. It may fail the first time on a Mac, which then remembers the right kind of size.

use std::{
    process, thread,
    time::{Duration, Instant},
};

use anyhow::{Result, ensure};
use mac_sys::{
    app,
    display::{self, Virtual},
};
use objc2_core_graphics::CGDisplayBounds;

const MAX: (usize, usize) = (5120, 2880);
const HERTZ: f64 = 120.0;
/// In pixels, with 2x2 for every point.
const SIZES: [(usize, usize); 4] = [(2172, 1646), (3114, 1772), (2560, 1600), (2756, 1794)];
const PAUSE: Duration = Duration::from_millis(500);

fn main() -> Result<()> {
    app::run(
        |_| {},
        || {
            thread::spawn(|| {
                let result = check();
                if let Err(e) = &result {
                    eprintln!("{e:#}");
                }
                process::exit(result.is_err().into());
            });
        },
    )
}

fn check() -> Result<()> {
    let before = display::active()?;
    let changes = thread::spawn(|| -> Result<()> {
        // Each display begins with another size than the last one had.
        for _ in 0..2 {
            let display = Virtual::create("Porthole test", MAX, HERTZ)?;
            for (width, height) in SIZES {
                display.resize(width, height)?;
                thread::sleep(PAUSE);
            }
            drop(display);
            thread::sleep(PAUSE);
        }
        Ok(())
    });
    let started = Instant::now();
    let mut seen = vec![];
    while !changes.is_finished() {
        for id in display::active()? {
            let size = CGDisplayBounds(id).size;
            let size = (size.width as usize, size.height as usize);
            if !before.contains(&id) && seen.last() != Some(&size) {
                println!("{:.3} s: {size:?} points", started.elapsed().as_secs_f64());
                seen.push(size);
            }
        }
        thread::sleep(Duration::from_millis(1));
    }
    changes.join().expect("a panic was already reported")?;
    let largest = SIZES.map(|(width, _)| width / 2).into_iter().max();
    ensure!(!seen.is_empty(), "macOS showed no new display");
    ensure!(
        seen.iter().all(|(width, _)| Some(*width) <= largest),
        "a display was too large for a moment"
    );
    Ok(())
}
