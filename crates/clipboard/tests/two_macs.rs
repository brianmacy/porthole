//! Each side is a program of its own, as macOS passes promised text from one program to another. They use clipboards that
//! no other program knows.

use std::{
    env,
    io::{Read, Write},
    os::{
        fd::{AsFd, OwnedFd},
        unix::net::UnixStream,
    },
    process::{self, Child, Command, Stdio},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use clipboard::{Clipboard, Connection};
use mac_sys::{app, clipboard::Clipboard as Board};
use proto::{Clipboard as Message, HEADER, Message as _, ToAgent, header};

/// Options for a side.
const OPEN: &str = "open";
const SHARES_PRIVATE: &str = "shares private";

const PATIENCE: Duration = Duration::from_secs(5);
/// Long enough for something to happen that must not.
const QUIET: Duration = Duration::from_millis(500);

fn main() -> Result<()> {
    let arguments: Vec<_> = env::args().collect();
    if let [_, role, name, options @ ..] = &arguments[..]
        && role == "side"
    {
        let has = |option| options.iter().any(|one| one == option);
        return side(name.clone(), has(OPEN), has(SHARES_PRIVATE));
    }
    copied_text_can_be_pasted_on_the_other_mac()?;
    nothing_is_exchanged_before_the_user_has_logged_in()?;
    only_the_text_on_offer_can_be_fetched()?;
    passwords_reach_only_the_host()?;
    println!("test result: ok");
    Ok(())
}

/// One of the two programs, with its connection as standard input.
fn side(name: String, open: bool, shares_private: bool) -> Result<()> {
    let stream = UnixStream::from(std::io::stdin().as_fd().try_clone_to_owned()?);
    let runtime = tokio::runtime::Runtime::new()?;
    thread::spawn(move || {
        let result = runtime.block_on(serve(
            stream,
            Clipboard::new(Board::named(&name), shares_private),
            open,
        ));
        // The other side is gone, which is how every test ends.
        process::exit(result.is_ok().into());
    });
    app::run_in_background(|| None)
}

async fn serve(stream: UnixStream, clipboard: Arc<Clipboard>, open: bool) -> Result<()> {
    stream.set_nonblocking(true)?;
    let (mut from, mut to) = tokio::net::UnixStream::from_std(stream)?.into_split();
    let (connection, mut messages) = clipboard.connect();
    if open {
        connection.open(false).await;
    }
    println!("ready");
    let outgoing = async {
        while let Some(message) = messages.recv().await {
            mux::write(&mut to, &ToAgent::Clipboard(message)).await?;
        }
        Ok(())
    };
    let incoming = async {
        loop {
            if let ToAgent::Clipboard(message) = mux::read(&mut from).await? {
                connection.receive(message).await;
            }
        }
    };
    tokio::select! {
        result = outgoing => result,
        result = incoming => result,
        result = watch(&connection) => result,
    }
}

async fn watch(connection: &Connection) -> Result<()> {
    loop {
        connection.look().await;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

struct Side {
    board: Board,
    child: Child,
}

impl Side {
    fn start(name: &str, options: &[&str], connection: UnixStream) -> Result<Self> {
        let name = format!("porthole-test-{}-{name}", process::id());
        let board = Board::named(&name);
        let mut child = Command::new(env::current_exe()?)
            .args(["side", &name])
            .args(options)
            .stdin(OwnedFd::from(connection))
            .stdout(Stdio::piped())
            .spawn()?;
        let mut ready = [0; 6];
        let output = child.stdout.as_mut().context("no output")?;
        output.read_exact(&mut ready)?;
        Ok(Self { board, child })
    }

    fn paste(&self) -> Result<Option<String>> {
        self.board.text(self.board.number()?, true)
    }

    /// Waits until something new was copied here.
    fn changed(&self, before: i64) -> Result<()> {
        let started = Instant::now();
        while self.board.number()? == before {
            ensure!(started.elapsed() < PATIENCE, "nothing was copied");
            thread::sleep(Duration::from_millis(5));
        }
        // Emptying it counts too, so the promise may be a moment away.
        while self.board.privacy()?.is_none() {
            ensure!(started.elapsed() < PATIENCE, "no text was copied");
        }
        Ok(())
    }
}

impl Drop for Side {
    fn drop(&mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
    }
}

fn copied_text_can_be_pasted_on_the_other_mac() -> Result<()> {
    let (a, b) = UnixStream::pair()?;
    let (a, b) = (Side::start("a", &[OPEN], a)?, Side::start("b", &[OPEN], b)?);
    let long = "ü".repeat(Message::MAX_TEXT / 2);
    for text in ["one", "line\nline\t🎉", &long] {
        for (from, to) in [(&a, &b), (&b, &a)] {
            let before = to.board.number()?;
            from.board.copy(text, false)?;
            to.changed(before)?;
            let started = Instant::now();
            ensure!(to.paste()?.as_deref() == Some(text), "other text arrived");
            println!("{} bytes in {:?}", text.len(), started.elapsed());
            // It is not offered back.
            let number = from.board.number()?;
            thread::sleep(QUIET);
            ensure!(from.board.number()? == number, "the text came back");
        }
    }
    let before = b.board.number()?;
    a.board.copy(&format!("{long}ü"), false)?;
    b.changed(before)?;
    ensure!(b.paste()?.is_none(), "too much text arrived");
    Ok(())
}

fn send(to: &mut UnixStream, message: Message) -> Result<()> {
    Ok(to.write_all(&ToAgent::Clipboard(message).encode())?)
}

fn receive(from: &mut UnixStream) -> Result<ToAgent> {
    from.set_read_timeout(Some(PATIENCE))?;
    let mut start = [0; HEADER];
    from.read_exact(&mut start)?;
    let (kind, length) = header::<ToAgent>(start)?;
    let mut contents = vec![0; length];
    from.read_exact(&mut contents)?;
    Ok(ToAgent::decode(kind, contents)?)
}

fn nothing(number: u64) -> ToAgent {
    let text = String::new();
    ToAgent::Clipboard(Message::Text { number, text })
}

fn nothing_is_exchanged_before_the_user_has_logged_in() -> Result<()> {
    let (mut peer, side) = UnixStream::pair()?;
    let side = Side::start("closed", &[], side)?;
    side.board.copy("secret", false)?;
    let before = side.board.number()?;
    send(
        &mut peer,
        Message::Offer {
            number: 1,
            private: false,
        },
    )?;
    let number = before.cast_unsigned();
    send(&mut peer, Message::Fetch { number })?;
    // Also shows that there was no offer.
    ensure!(receive(&mut peer)? == nothing(number), "the text got out");
    ensure!(side.board.number()? == before, "the clipboard was changed");
    Ok(())
}

fn only_the_text_on_offer_can_be_fetched() -> Result<()> {
    let (mut peer, side) = UnixStream::pair()?;
    let side = Side::start("offer", &[OPEN], side)?;
    side.board.copy("for everyone", false)?;
    let ToAgent::Clipboard(Message::Offer { number, .. }) = receive(&mut peer)? else {
        anyhow::bail!("no offer");
    };
    send(&mut peer, Message::Fetch { number: number - 1 })?;
    ensure!(receive(&mut peer)? == nothing(number - 1));
    send(&mut peer, Message::Fetch { number })?;
    let text = "for everyone".to_owned();
    ensure!(receive(&mut peer)? == ToAgent::Clipboard(Message::Text { number, text }));
    side.board.copy("a password", true)?;
    thread::sleep(QUIET);
    send(&mut peer, Message::Fetch { number })?;
    ensure!(receive(&mut peer)? == nothing(number), "old text got out");
    Ok(())
}

fn passwords_reach_only_the_host() -> Result<()> {
    let (viewer, host) = UnixStream::pair()?;
    let viewer = Side::start("viewer", &[OPEN, SHARES_PRIVATE], viewer)?;
    let host = Side::start("host", &[OPEN], host)?;
    let before = host.board.number()?;
    viewer.board.copy("a password", true)?;
    host.changed(before)?;
    // The mark may come a moment after the text.
    thread::sleep(QUIET);
    ensure!(host.board.privacy()? == Some(true), "the mark got lost");
    ensure!(host.paste()?.as_deref() == Some("a password"));

    host.board.copy("another password", true)?;
    // It may be offered before its mark is there, but it never arrives.
    thread::sleep(QUIET);
    ensure!(viewer.paste()?.as_deref() != Some("another password"));
    Ok(())
}
