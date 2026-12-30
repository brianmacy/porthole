//! A real window that is dragged on a virtual display, which macOS captures as in the product.

use std::{
    io::{BufRead, BufReader, Lines, Write},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::{Arc, Mutex, PoisonError},
};

use anyhow::{Context, Result, ensure};

const PIXEL: usize = 4;
/// The window's size and its marks, as `crates/mac-sys/examples/drag.rs` draws them.
const WINDOW: (usize, usize) = (1600, 1000);
const MARK: usize = 8;
const MARKS: usize = 4;
const PATTERN: u32 = 0b1011_0010_0111_1000;
/// A picture that is so many steps late is not looked for.
const LATEST: usize = 240;

/// Where the window's upper left corner was after each step, in pixels.
#[derive(Clone, Default)]
pub(crate) struct Path(Arc<Mutex<Vec<(usize, usize)>>>);

impl Path {
    /// How many steps it has made until now.
    pub(crate) fn len(&self) -> usize {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).len()
    }

    /// After how many steps the window looks like this. Counts from 1, and is `None` if it is nowhere whole.
    pub(crate) fn find(&self, bytes: &[u8], stride: usize) -> Option<usize> {
        let steps = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let latest = steps.iter().enumerate().rev().take(LATEST);
        // Its lower right corner may come later.
        let newest = |x: usize, y: usize| {
            let mut latest = latest.clone();
            let found = latest.find(|(_, at)| is_marked(bytes, stride, (at.0 + x, at.1 + y)));
            found.map(|(step, _)| step + 1)
        };
        let wide = MARK * MARKS;
        let last = newest(WINDOW.0 - wide, WINDOW.1 - wide)?;
        Some(newest(0, 0)?.min(last))
    }
}

/// Whether the pattern begins at this pixel.
fn is_marked(bytes: &[u8], stride: usize, (x, y): (usize, usize)) -> bool {
    (0..MARKS * MARKS).all(|bit| {
        // In the middle of the square, where HEVC has not mixed it with its neighbors.
        let (x, y) = (
            x + bit % MARKS * MARK + MARK / 2,
            y + bit / MARKS * MARK + MARK / 2,
        );
        let color = bytes
            .get(y * stride + x * PIXEL..)
            .and_then(|it| it.first_chunk::<3>())
            .map(|color| color.map(|it| it > 127));
        let one = PATTERN >> bit & 1 == 1;
        color == Some([!one, one, !one])
    })
}

/// The program that drags the window. It ends with this.
pub struct Drag {
    program: Child,
    orders: Option<ChildStdin>,
    answers: Lines<BufReader<ChildStdout>>,
    /// Of its virtual display.
    pub(crate) display: u32,
    pub(crate) path: Path,
    /// When the last drag was over.
    pub(crate) ended: f64,
}

impl Drag {
    /// Shows the window on a virtual display of this size.
    pub fn start(size: (u16, u16)) -> Result<Self> {
        let mut program = Command::new(env!("CARGO"))
            .args(["run", "--quiet", "--release", "--locked"])
            .args(["-p", "mac-sys", "--example", "drag", "--"])
            .args([size.0.to_string(), size.1.to_string()])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let orders = program.stdin.take();
        let answers = program.stdout.take().context("no output")?;
        let mut answers = BufReader::new(answers).lines();
        let display = answers.next().context("there is no virtual display")??;
        Ok(Self {
            program,
            orders,
            answers,
            display: display.parse()?,
            path: Path::default(),
            ended: 0.0,
        })
    }

    /// Drags the window for so many `seconds` with `hertz` steps per second.
    /// `each` hears of each step.
    pub(crate) fn drag(&mut self, seconds: f64, hertz: f64, each: impl Fn(usize)) -> Result<()> {
        let mut orders = self.orders.as_ref().context("it has ended")?;
        writeln!(orders, "{seconds} {hertz}")?;
        for (step, line) in (&mut self.answers).enumerate() {
            let line = line?;
            if line.is_empty() {
                self.ended = mac_sys::now();
                return Ok(());
            }
            let (x, y) = line.split_once(' ').context("two numbers")?;
            let at = (x.parse()?, y.parse()?);
            each(step);
            let mut steps = self.path.0.lock().unwrap_or_else(PoisonError::into_inner);
            steps.push(at);
        }
        ensure!(false, "the window is gone");
        Ok(())
    }
}

impl Drop for Drag {
    fn drop(&mut self) {
        // It ends when there is nothing more to read.
        self.orders = None;
        if let Err(e) = self.program.wait() {
            eprintln!("the window may still be there: {e}");
        }
    }
}
