//! The other side can ask again and again for what it may not have. That must not cost a thread or a line in the log each time.

mod watchdog;

use std::{
    io::{self, Write},
    process::{self, Command},
    sync::{Arc, Mutex, PoisonError},
    thread,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use clipboard::Clipboard;
use mac_sys::{app, clipboard::Clipboard as Board};
use proto::{Bulk, Clipboard as Message, Large};
use tokio::time::timeout;

const TIMES: u64 = 10_000;
const PATIENCE: Duration = Duration::from_secs(5);

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl Log {
    /// The lines about refusals.
    fn refusals(&self) -> Vec<String> {
        let log = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let log = String::from_utf8_lossy(&log);
        let lines = log.lines().filter(|it| it.contains("gave nothing"));
        lines.map(ToOwned::to_owned).collect()
    }
}

impl Write for Log {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let mut log = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        log.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// macOS gives the clipboard to the main thread.
fn main() -> Result<()> {
    watchdog::part("all of it");
    let log = Log::default();
    mux::start_logging_to("warn", {
        let log = log.clone();
        move || log.clone()
    })?;
    let runtime = tokio::runtime::Runtime::new()?;
    thread::spawn(move || {
        let result = runtime.block_on(ask(&log));
        match &result {
            Ok(()) => println!("test result: ok"),
            Err(e) => eprintln!("{e:#}"),
        }
        process::exit(result.is_err().into());
    });
    app::run_in_background()
}

/// How many threads this program has.
fn threads() -> Result<usize> {
    let mut ps = Command::new("/bin/ps");
    let list = ps.args(["-M", "-p", &process::id().to_string()]).output()?;
    // One line for each, below a title.
    Ok(String::from_utf8(list.stdout)?.lines().count() - 1)
}

async fn ask(log: &Log) -> Result<()> {
    let name = format!("porthole-test-{}-refused", process::id());
    let clipboard = Clipboard::new(Board::named(&name), true);
    // Never opened, as at the lock screen.
    let (connection, mut messages, mut bulk) = clipboard.connect();
    let before = threads()?;
    for transfer in 1..=TIMES {
        let get = Message::Get {
            transfer,
            number: 1,
            what: Large::Image,
            credit: 1,
        };
        connection.receive(get);
        connection.settled().await;
    }
    let after = threads()?;
    // The one that waits for the other side, and a few of tokio's.
    ensure!(after < before + 10, "{before} threads, and then {after}");
    let lines = log.refusals();
    ensure!(lines.len() == 1, "{} lines", lines.len());

    // Whoever still waits is told, and the newest is the only one that anybody does wait for.
    loop {
        let done = timeout(PATIENCE, bulk.recv()).await;
        match done.context("the last one was not answered")? {
            Some(Bulk::Done { transfer, whole }) => {
                ensure!(!whole, "something was given");
                if transfer == TIMES {
                    break;
                }
            }
            other => anyhow::bail!("{other:?}"),
        }
    }

    // The same for text.
    for number in 1..=TIMES {
        connection.receive(Message::Fetch { number });
        connection.settled().await;
    }
    loop {
        let answer = timeout(PATIENCE, messages.recv()).await;
        match answer.context("the last one was not answered")? {
            Some(Message::Text { number, text }) => {
                ensure!(text.expose().is_empty(), "some text was given");
                if number == TIMES {
                    break;
                }
            }
            other => anyhow::bail!("{other:?}"),
        }
    }
    let lines = log.refusals();
    ensure!(lines.len() == 1, "{} lines", lines.len());
    Ok(())
}
