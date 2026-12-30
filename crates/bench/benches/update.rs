//! Prints what finding and compressing changes costs the host, without a connection. `cargo bench -p bench --bench update`.

use std::time::Instant;

use anyhow::{Result, ensure};
use bench::{Change, Screen, memory};
use engine::{Dirty, Receiver, Sender};
use mac_sys::usage;
use proto::Size;
use rd_agent::Picture;

/// A window on a 27-inch display, and a whole 5K display.
const SIZES: [(u16, u16); 2] = [(2560, 1440), (5120, 2880)];
/// What a piece has on a connection at home, about 400 Mbit/s, and one so large that everything fits.
const PIECES: [(&str, usize); 2] = [("in pieces", 512 << 10), ("at once", usize::MAX)];
const TIMES: usize = 20;

/// What happens before an update.
#[derive(Clone, Copy)]
enum Step {
    /// Nothing, but all of the picture is compared.
    Nothing,
    Change(Change),
    /// Every pixel is another one, as in a photo.
    Noise,
}

/// One picture.
struct Cost {
    seconds: f64,
    processor: f64,
    /// Of memory asked for, and compressed.
    megabytes: f64,
    sent: f64,
    pieces: usize,
}

fn show(name: &str, costs: &mut [Cost]) {
    costs.sort_by(|a, b| a.seconds.total_cmp(&b.seconds));
    let middle = &costs[costs.len() / 2];
    println!(
        "{name:34} {:7.2} ms, slowest {:7.2}, processor {:7.2} ms, memory {:6.2} MB, sent {:6.3} MB in {}",
        middle.seconds * 1000.0,
        costs[costs.len() - 1].seconds * 1000.0,
        middle.processor * 1000.0,
        middle.megabytes,
        middle.sent,
        middle.pieces,
    );
}

fn measure(size: Size, step: Step, piece: usize) -> Result<Vec<Cost>> {
    let mut screen = Screen::new(size);
    let (mut sender, mut receiver) = (Sender::new(size)?, Receiver::new(size)?);
    let mut costs = Vec::new();
    // The first picture is a whole one, and buffers grow.
    for _ in 0..=TIMES {
        match step {
            Step::Nothing => {}
            Step::Change(change) => {
                screen.change(change);
            }
            Step::Noise => screen.noise(),
        }
        let shot = screen.shot()?;
        let mut dirty = match step {
            Step::Nothing => Dirty::Anywhere,
            _ => shot.dirty(),
        };
        let mut bodies = Vec::new();
        let (used, (_, heap), began) = (usage::now()?, memory(), Instant::now());
        loop {
            let sent = shot.read(|now| sender.update_in(now, piece, &dirty))??;
            let Some(sent) = sent else { break };
            bodies.push(sent.body);
            if sent.left == 0 {
                break;
            }
            dirty = Dirty::In(Vec::new());
        }
        let seconds = began.elapsed().as_secs_f64();
        costs.push(Cost {
            seconds,
            processor: usage::now()?.since(used).processor,
            megabytes: (memory().1 - heap) as f64 / 1e6,
            sent: bodies.iter().map(Vec::len).sum::<usize>() as f64 / 1e6,
            pieces: bodies.len(),
        });
        for body in &bodies {
            receiver.apply(body)?;
        }
    }
    ensure!(
        receiver.picture().fingerprint() == sender.fingerprint(),
        "the viewer has another picture"
    );
    costs.remove(0);
    Ok(costs)
}

fn main() -> Result<()> {
    let steps = [
        ("comparing, nothing changed", Step::Nothing),
        ("a letter", Step::Change(Change::Letter)),
        ("scrolling", Step::Change(Change::Scroll)),
        ("another window", Step::Change(Change::Switch)),
        ("a photo", Step::Noise),
    ];
    for (width, height) in SIZES {
        println!("{width}x{height}");
        let size = Size::new(width, height)?;
        for (name, step) in steps {
            for (way, piece) in PIECES {
                show(
                    &format!("  {name}, {way}"),
                    &mut measure(size, step, piece)?,
                );
            }
        }
    }
    Ok(())
}
