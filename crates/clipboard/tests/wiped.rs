//! Text that goes from one clipboard to another is wiped from our memory on both Macs: it may be a password.

mod watchdog;

use std::{process, thread, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use clipboard::Clipboard;
use mac_sys::{app, clipboard::Clipboard as Board, heap::Watched};
use proto::{Clipboard as Message, Contents, Secret};
use tokio::{sync::mpsc::UnboundedReceiver, task::spawn_blocking, time::timeout};

const NEEDLE: &str = "correct horse battery staple";
const PATIENCE: Duration = Duration::from_secs(5);

#[global_allocator]
static HEAP: Watched = Watched::new(NEEDLE.as_bytes());

/// macOS gives the clipboard to the main thread.
fn main() -> Result<()> {
    watchdog::part("all of it");
    let runtime = tokio::runtime::Runtime::new()?;
    thread::spawn(move || {
        let result = runtime.block_on(copy_and_paste());
        match &result {
            Ok(()) => println!("test result: ok"),
            Err(e) => eprintln!("{e:#}"),
        }
        process::exit(result.is_err().into());
    });
    app::run_in_background()
}

async fn next(messages: &mut UnboundedReceiver<Message>) -> Result<Message> {
    let message = timeout(PATIENCE, messages.recv()).await?;
    message.context("no more messages")
}

async fn copy_and_paste() -> Result<()> {
    // The heap does notice.
    drop(NEEDLE.to_owned());
    ensure!(HEAP.found(), "the test does not work");

    // One that no other program knows.
    let name = format!("porthole-test-{}-wiped", process::id());
    let clipboard = Clipboard::new(Board::named(&name), true);
    clipboard.in_use(true);
    let (connection, mut messages, _bulk) = clipboard.connect();
    connection.open(false);
    connection.settled().await;

    // From here to the other Mac.
    let board = Board::named(&name);
    board.copy(NEEDLE, true)?;
    connection.look();
    connection.settled().await;
    let Message::Offer { number, .. } = next(&mut messages).await? else {
        bail!("no offer");
    };
    connection.receive(Message::Fetch { number });
    connection.settled().await;
    let Message::Text { text, .. } = next(&mut messages).await? else {
        bail!("no text");
    };
    ensure!(text.expose() == NEEDLE, "other text");
    ensure!(!HEAP.found(), "left behind while it was copied");
    drop(text);
    ensure!(!HEAP.found(), "left behind after it was copied");

    // From there to an app on this Mac.
    let offer = Message::Offer {
        number: 7,
        private: true,
        contents: Contents::TEXT,
    };
    let before = board.number()?;
    connection.receive(offer);
    connection.settled().await;
    let promised = async {
        while board.number()? == before || board.contents(board.number()?)?.is_none() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        anyhow::Ok(())
    };
    timeout(PATIENCE, promised).await??;
    let app = spawn_blocking(move || board.text(board.number()?, true));
    let Message::Fetch { number } = next(&mut messages).await? else {
        bail!("nobody asked for it");
    };
    let text = Secret::new(NEEDLE.to_owned());
    connection.receive(Message::Text { number, text });
    connection.settled().await;
    let pasted = app.await??.context("nothing was pasted")?;
    ensure!(*pasted == NEEDLE, "other text was pasted");
    drop(pasted);
    ensure!(!HEAP.found(), "left behind while it was pasted");
    Ok(())
}
