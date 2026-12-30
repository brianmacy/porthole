//! A window that is dragged: a real one on a virtual display, which macOS captures as in the product, or a drawn one.

use std::{
    io::{BufRead, BufReader, Lines, Write},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};

use crate::window::{MARK, MARKS, PATTERN, PIXEL, SPEED, TOP, WINDOW, place};

/// A picture that is so many steps late is not looked for.
const LATEST: usize = 240;

/// Where the window's upper left corner was after each step, in pixels.
#[derive(Clone, Default)]
pub(crate) struct Path(Arc<Mutex<Vec<(usize, usize)>>>);

impl Path {
    fn steps(&self) -> MutexGuard<'_, Vec<(usize, usize)>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// How many steps it has made until now.
    pub(crate) fn len(&self) -> usize {
        self.steps().len()
    }

    /// After how many steps the window looks like this. Counts from 1, and is `None` if it is nowhere whole.
    pub(crate) fn find(&self, bytes: &[u8], stride: usize) -> Option<usize> {
        let steps = self.steps();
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

/// The program that drags the real window. It ends with this.
struct Program {
    child: Child,
    orders: Option<ChildStdin>,
    answers: Lines<BufReader<ChildStdout>>,
    /// Of its virtual display.
    display: u32,
}

enum Window {
    Real(Program),
    /// On a screen of this size, after so many pixels.
    Drawn((usize, usize), f64),
}

/// A window that can be dragged.
pub struct Drag {
    window: Window,
    pub(crate) path: Path,
    /// When the last drag was over.
    pub(crate) ended: f64,
}

impl Drag {
    /// Shows a real window on a virtual display of this size. macOS makes one only while its screen is on and unlocked.
    pub fn start(size: (u16, u16)) -> Result<Self> {
        let mut child = Command::new(env!("CARGO"))
            .args(["run", "--quiet", "--release", "--locked"])
            .args(["-p", "mac-sys", "--example", "drag", "--"])
            .args([size.0.to_string(), size.1.to_string()])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let orders = child.stdin.take();
        let answers = child.stdout.take().context("no output")?;
        let mut answers = BufReader::new(answers).lines();
        let display = answers.next().context("there is no virtual display")??;
        Ok(Self::new(Window::Real(Program {
            child,
            orders,
            answers,
            display: display.parse()?,
        })))
    }

    /// The same window, drawn by the benchmark. macOS has no part in it, so the screen may be off.
    pub fn drawn((width, height): (u16, u16)) -> Self {
        Self::new(Window::Drawn((width.into(), height.into()), 0.0))
    }

    fn new(window: Window) -> Self {
        Self {
            window,
            path: Path::default(),
            ended: 0.0,
        }
    }

    /// The virtual display, if there is one.
    pub(crate) fn display(&self) -> Option<u32> {
        match &self.window {
            Window::Real(program) => Some(program.display),
            Window::Drawn(..) => None,
        }
    }

    /// Where the window is, and after how many steps.
    pub(crate) fn place(&self) -> ((usize, usize), usize) {
        let steps = self.path.steps();
        (steps.last().copied().unwrap_or((0, TOP)), steps.len())
    }

    /// Drags the window for so many `seconds` with `hertz` steps per second.
    /// `each` hears of each step, and `draw` has to draw it if macOS does not.
    pub(crate) fn drag(
        &mut self,
        seconds: f64,
        hertz: f64,
        each: impl Fn(usize),
        draw: impl Fn((usize, usize), usize) -> Result<()>,
    ) -> Result<()> {
        match &mut self.window {
            Window::Real(program) => {
                let mut orders = program.orders.as_ref().context("it has ended")?;
                writeln!(orders, "{seconds} {hertz}")?;
                for step in 0.. {
                    let line = program.answers.next().context("the window is gone")??;
                    if line.is_empty() {
                        break;
                    }
                    let (x, y) = line.split_once(' ').context("two numbers")?;
                    let at = (x.parse()?, y.parse()?);
                    each(step);
                    self.path.steps().push(at);
                }
            }
            Window::Drawn(size, driven) => {
                let started = Instant::now();
                let room = (size.0 - WINDOW.0, size.1 - WINDOW.1 - TOP);
                for step in 0..(seconds * hertz) as usize {
                    *driven += SPEED / hertz;
                    let at = place(*driven, room);
                    each(step);
                    self.path.steps().push(at);
                    draw(at, self.path.len())?;
                    let next = started + Duration::from_secs_f64((step + 1) as f64 / hertz);
                    thread::sleep(next.saturating_duration_since(Instant::now()));
                }
            }
        }
        self.ended = mac_sys::now();
        Ok(())
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        // It ends when there is nothing more to read.
        self.orders = None;
        if let Err(e) = self.child.wait() {
            eprintln!("the window may still be there: {e}");
        }
    }
}
