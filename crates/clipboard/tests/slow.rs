//! What waits while the main thread is busy, as when macOS asks the user something or an app that pastes hangs.

use std::{
    env, fs, process, thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use clipboard::{Clipboard, Connection};
use dispatch2::run_on_main;
use mac_sys::{app, clipboard::Clipboard as Board};
use proto::{Clipboard as Message, Contents};

/// Longer than anything here may wait.
const BUSY: Duration = Duration::from_secs(1);
/// More than anything here takes that does not wait, also on a busy Mac.
const AT_ONCE: Duration = Duration::from_millis(100);
/// How long a paste waits at most.
const PASTE_WAITS: Duration = Duration::from_millis(250);

fn main() -> Result<()> {
    thread::spawn(|| {
        let result = tokio::runtime::Runtime::new()
            .map_err(Into::into)
            .and_then(|runtime| runtime.block_on(test()));
        if let Err(e) = &result {
            eprintln!("FAILED: {e:#}");
        }
        process::exit(result.is_err().into());
    });
    app::run_in_background()
}

/// Holds up the main thread for `time`, from now on.
fn hold_up(time: Duration) {
    let (send, begun) = std::sync::mpsc::channel();
    thread::spawn(move || {
        run_on_main(|_| {
            let _ = send.send(());
            thread::sleep(time);
        });
    });
    begun.recv().unwrap();
}

/// Waits as a paste does, and then until everything is done: on a busy Mac that can take longer than a paste waits.
async fn done(connection: &Connection) -> Result<()> {
    let started = Instant::now();
    connection.settled().await;
    ensure!(
        connection.is_settled() || started.elapsed() >= PASTE_WAITS,
        "a paste would come too early"
    );
    while !connection.is_settled() {
        ensure!(started.elapsed() < 10 * BUSY, "it is never done");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    Ok(())
}

async fn test() -> Result<()> {
    let name = format!("porthole-test-{}-slow", process::id());
    let board = Board::named(&name);
    let clipboard = Clipboard::new(Board::named(&name), false);
    let (connection, mut messages, _bulk) = clipboard.connect();
    connection.open(false);
    done(&connection).await?;
    let offer = |number| Message::Offer {
        number,
        private: false,
        contents: Contents::TEXT,
    };

    // The other side has copied something. Keys come over the same connection, so taking it must not wait.
    let before = board.number()?;
    hold_up(Duration::from_millis(100));
    let started = Instant::now();
    connection.receive(offer(1));
    ensure!(
        started.elapsed() < AT_ONCE / 2,
        "the offer held up the keys"
    );
    ensure!(!connection.is_settled(), "it is there already");
    // A paste waits until it is there.
    done(&connection).await?;
    ensure!(board.number()? != before, "a paste would come too early");

    // But not for long.
    hold_up(BUSY);
    connection.receive(offer(2));
    let started = Instant::now();
    connection.settled().await;
    let waited = started.elapsed();
    ensure!(waited < BUSY / 2, "a paste waits for {waited:?}");
    // What was there when the connection closed is not done any more.
    connection.receive(offer(3));
    connection.close();
    run_on_main(|_| ());
    while !connection.is_settled() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let after = board.number()?;

    // The same for what is copied here, which was offered by the time that a paste goes on.
    connection.open(false);
    done(&connection).await?;
    ensure!(board.number()? == after, "it opened with something new");
    board.copy("mine", false)?;
    hold_up(Duration::from_millis(100));
    let started = Instant::now();
    connection.look();
    ensure!(started.elapsed() < AT_ONCE / 2, "looking held up the keys");
    done(&connection).await?;
    let offered = messages.try_recv().context("nothing was offered")?;
    ensure!(matches!(offered, Message::Offer { .. }), "{offered:?}");

    // Files that have left the window before their names were known.
    let file = env::temp_dir().join(&name);
    fs::write(&file, "")?;
    drop(connection.drag(vec![file.clone()]));
    ensure!(connection.drag(vec![file.clone()]).await, "not dragged");
    let dragged = messages.try_recv().context("no names")?;
    ensure!(matches!(dragged, Message::Drag { .. }), "{dragged:?}");
    ensure!(messages.try_recv().is_err(), "told twice");
    ensure!(
        !connection.drag(vec![file.join("gone")]).await,
        "no such file"
    );
    fs::remove_file(&file)?;
    println!("nothing waits but a paste");
    Ok(())
}
