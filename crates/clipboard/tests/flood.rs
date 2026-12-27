//! The other side can ask faster than anything can be done. Then only what it asked for last waits.

mod watchdog;

use std::{
    process::{self, Command},
    thread,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use clipboard::{Clipboard, Connection};
use dispatch2::run_on_main;
use mac_sys::{app, clipboard::Clipboard as Board};
use proto::{Bulk, Clipboard as Message, Contents, Large};
use tokio::{
    sync::mpsc::{Receiver, UnboundedReceiver},
    time::{sleep, timeout},
};

const PATIENCE: Duration = Duration::from_secs(5);
/// So many threads may be new: one for each kind of work, and a few of tokio's and macOS's.
const FEW: usize = 15;
/// How often it asks for what takes a while.
const TIMES: u64 = 100;

/// macOS gives the clipboard to the main thread.
fn main() -> Result<()> {
    watchdog::part("all of it");
    let runtime = tokio::runtime::Runtime::new()?;
    thread::spawn(move || {
        let results = runtime.block_on(async {
            [
                pictures().await.context("pictures"),
                texts().await.context("texts"),
                // Last, because its threads could still be there.
                offers().await.context("offers"),
            ]
        });
        for result in &results {
            if let Err(e) = result {
                eprintln!("FAILED: {e:#}");
            }
        }
        let failed = results.iter().any(Result::is_err);
        if !failed {
            println!("test result: ok");
        }
        process::exit(failed.into());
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

type Side = (Connection, UnboundedReceiver<Message>, Receiver<Bulk>);

/// `on` makes the clipboard behave as on some macOS.
async fn open(name: &str, on: fn(Board) -> Board) -> Result<(Board, Side)> {
    let name = format!("porthole-test-{}-{name}", process::id());
    let clipboard = Clipboard::new(on(Board::named(&name)), true);
    let side = clipboard.connect();
    side.0.open(false);
    done(&side.0).await?;
    Ok((on(Board::named(&name)), side))
}

async fn done(connection: &Connection) -> Result<()> {
    let settled = async {
        while !connection.is_settled() {
            sleep(Duration::from_millis(1)).await;
        }
    };
    Ok(timeout(PATIENCE, settled).await?)
}

/// The number of what was copied last.
async fn offered(
    connection: &Connection,
    messages: &mut UnboundedReceiver<Message>,
) -> Result<u64> {
    connection.look();
    match timeout(PATIENCE, messages.recv()).await? {
        Some(Message::Offer { number, .. }) => Ok(number),
        other => anyhow::bail!("not an offer: {other:?}"),
    }
}

async fn offers() -> Result<()> {
    // Each is looked after for longer there.
    let (_board, (connection, _messages, _bulk)) = open("offers", Board::that_cannot_tell).await?;
    let before = threads()?;
    for number in 1..=TIMES {
        connection.receive(Message::Offer {
            number,
            private: false,
            contents: Contents::TEXT,
        });
        done(&connection).await?;
    }
    let after = threads()?;
    ensure!(after < before + FEW, "{before} threads, and then {after}");
    Ok(())
}

async fn pictures() -> Result<()> {
    let (board, (connection, mut messages, mut bulk)) = open("pictures", |it| it).await?;
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    // More than waits for the network.
    png.resize(1_000_000, 7);
    board.copy_image(&png)?;
    let number = offered(&connection, &mut messages).await?;
    let before = threads()?;
    for transfer in 1..=TIMES {
        connection.receive(Message::Get {
            transfer,
            number,
            what: Large::Image,
            credit: u64::MAX,
        });
        // Until it was read. Nobody takes it.
        sleep(Duration::from_millis(10)).await;
    }
    let after = threads()?;
    ensure!(after < before + FEW, "{before} threads, and then {after}");
    let mut arrived = 0;
    loop {
        match timeout(PATIENCE, bulk.recv()).await? {
            Some(Bulk::Piece { transfer, bytes }) if transfer == TIMES => arrived += bytes.len(),
            Some(Bulk::Done { transfer, whole }) if transfer == TIMES => {
                ensure!(whole && arrived == png.len(), "only {arrived} bytes");
                return Ok(());
            }
            Some(_) => {}
            None => anyhow::bail!("the last one did not come"),
        }
    }
}

async fn texts() -> Result<()> {
    const MANY: u64 = 10_000;
    let (board, (connection, mut messages, _bulk)) = open("texts", |it| it).await?;
    board.copy("the text", false)?;
    let number = offered(&connection, &mut messages).await?;
    let before = threads()?;
    // As when an app that pastes hangs.
    let (send, begun) = std::sync::mpsc::channel();
    let busy = thread::spawn(move || {
        run_on_main(|_| {
            let _ = send.send(());
            thread::sleep(Duration::from_secs(1));
        });
    });
    begun.recv()?;
    for _ in 0..MANY {
        connection.receive(Message::Fetch { number });
    }
    let after = threads()?;
    ensure!(after < before + FEW, "{before} threads, and then {after}");
    ensure!(!busy.is_finished(), "it was not busy");
    // The last one, and before it the one that was being read, if there was time to begin.
    let mut answers = 0;
    while let Ok(answer) = timeout(PATIENCE / 2, messages.recv()).await {
        match answer {
            Some(Message::Text { number: it, text }) => {
                ensure!(it == number && text.expose() == "the text", "another text");
                answers += 1;
            }
            other => anyhow::bail!("not a text: {other:?}"),
        }
    }
    ensure!((1..=2).contains(&answers), "{answers} were answered");
    Ok(())
}
