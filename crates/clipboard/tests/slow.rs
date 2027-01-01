//! What waits while the main thread is busy, as when macOS asks the user something or an app that pastes hangs.

use std::{
    env, fs, process, thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use clipboard::{Clipboard, Connection, KNOWN};
use dispatch2::run_on_main;
use mac_sys::{app, clipboard::Clipboard as Board};
use proto::{Clipboard as Message, Contents, Secret};
use tokio::time::timeout;

/// Longer than anything here may wait.
const BUSY: Duration = Duration::from_secs(1);
/// More than anything here takes that does not wait, also on a busy Mac.
const AT_ONCE: Duration = Duration::from_millis(100);
const PATIENCE: Duration = Duration::from_secs(5);
/// More than anybody copies.
const OFFERS: u64 = 10_000;

fn main() -> Result<()> {
    thread::spawn(|| {
        let result = tokio::runtime::Runtime::new()
            .map_err(Into::into)
            .and_then(|runtime| {
                runtime.block_on(async {
                    test(|it| it).await.context("on this macOS")?;
                    test(Board::that_cannot_tell).await.context("on macOS 26")?;
                    closed_while_it_opens()
                        .await
                        .context("closed while it opens")
                })
            });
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

/// `on` makes a clipboard behave as on some macOS.
async fn test(on: fn(Board) -> Board) -> Result<()> {
    let name = format!("porthole-test-{}-slow", process::id());
    let board = on(Board::named(&name));
    let clipboard = Clipboard::new(on(Board::named(&name)), false);
    let (connection, mut messages, _bulk) = clipboard.connect();
    connection.open(false);
    connection.settled().await;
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
    connection.settled().await;
    ensure!(board.number()? != before, "a paste would come too early");

    // But not for long.
    hold_up(BUSY);
    connection.receive(offer(2));
    let started = Instant::now();
    connection.settled().await;
    let waited = started.elapsed();
    ensure!(waited < BUSY / 2, "a paste waits for {waited:?}");
    // Nor is what had begun to wait for macOS when the connection closed: it could never be pasted.
    run_on_main(|_| ());
    while !connection.is_settled() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let before = board.number()?;
    hold_up(BUSY / 2);
    connection.receive(offer(3));
    tokio::time::sleep(AT_ONCE).await;
    connection.close();
    run_on_main(|_| ());
    while !connection.is_settled() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    ensure!(board.number()? == before, "an offer came after the end");
    connection.open(false);
    connection.settled().await;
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
    connection.settled().await;
    ensure!(board.number()? == after, "it opened with something new");
    board.copy("mine", false)?;
    hold_up(Duration::from_millis(100));
    let started = Instant::now();
    connection.look();
    ensure!(started.elapsed() < AT_ONCE / 2, "looking held up the keys");
    connection.settled().await;
    if !board.can_tell() {
        // As on macOS 26: so soon after an offer it may be from Universal Clipboard, and nobody asks before macOS knows.
        ensure!(messages.try_recv().is_err(), "offered too early");
        tokio::time::sleep(KNOWN).await;
        connection.look();
        connection.settled().await;
    }
    let offered = messages
        .try_recv()
        .context("a paste would come too early")?;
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

    // Offers that come faster than they can be taken. Only the last one matters.
    let before = board.number()?;
    connection.receive(offer(4));
    while !connection.is_settled() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let one = board.number()? - before;
    hold_up(BUSY);
    let started = Instant::now();
    for number in 1..=OFFERS {
        connection.receive(offer(number));
    }
    ensure!(
        started.elapsed() < BUSY / 2,
        "the offers held up the keys for {:?}",
        started.elapsed()
    );
    while !connection.is_settled() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let taken = (board.number()? - before) / one - 1;
    // The first one was being taken already.
    ensure!(taken <= 2, "{taken} of {OFFERS} offers were taken");
    let paste = thread::spawn(move || {
        let number = board.number()?;
        anyhow::Ok(board.text(number, false)??)
    });
    let asked = timeout(PATIENCE, messages.recv()).await?;
    ensure!(
        matches!(asked, Some(Message::Fetch { number: OFFERS })),
        "{asked:?}"
    );
    connection.receive(Message::Text {
        number: OFFERS,
        text: Secret::new("the last".to_owned()),
    });
    let pasted = paste.join().expect("pasting has crashed")?;
    ensure!(*pasted == "the last", "something else was pasted");
    println!("nothing waits but a paste");
    Ok(())
}

/// Nobody opens it again after that, so it has to stay closed. On macOS 26, where even its number comes from the main thread.
async fn closed_while_it_opens() -> Result<()> {
    let name = format!("porthole-test-{}-closed", process::id());
    let board = Board::named(&name).that_cannot_tell();
    let clipboard = Clipboard::new(Board::named(&name).that_cannot_tell(), false);
    let (connection, mut messages, _bulk) = clipboard.connect();
    board.copy("mine", false)?;
    hold_up(BUSY);
    connection.open(true);
    // By then it waits for the main thread.
    tokio::time::sleep(BUSY / 4).await;
    ensure!(!connection.is_settled(), "it did not wait");
    connection.close();
    let done = async |connection: &Connection| {
        while !connection.is_settled() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    done(&connection).await;
    connection.poll(true);
    done(&connection).await;
    let told = messages.try_recv();
    ensure!(told.is_err(), "the other side was told: {told:?}");
    // It would have been, if it were open.
    connection.open(true);
    connection.look();
    done(&connection).await;
    let told = messages.try_recv();
    ensure!(matches!(told, Ok(Message::Offer { .. })), "{told:?}");
    Ok(())
}
