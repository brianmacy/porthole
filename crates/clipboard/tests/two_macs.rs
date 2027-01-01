//! Each side is a program of its own, as macOS passes promised text from one program to another. They use clipboards that
//! no other program knows.

mod watchdog;

use std::{
    env, fs,
    io::{Read, Write},
    os::{
        fd::{AsFd, OwnedFd},
        unix::net::UnixStream,
    },
    path::{Path, PathBuf},
    process::{self, Child, Command, Stdio},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use clipboard::{Clipboard, Connection, KNOWN, Progress};
use mac_sys::{
    app,
    clipboard::{Clipboard as Board, pretend::use_old_way},
};
use proto::{
    Bulk, Clipboard as Message, Contents, HEADER, Large, Message as _, Secret, ToAgent, header,
};

use watchdog::part;

/// Options for a side.
const OPEN: &str = "open";
const SHARES_PRIVATE: &str = "shares private";
/// The user works in the window of the other side.
const IN_USE: &str = "in use";
/// Without the private functions of macOS, see [`use_old_way`].
const OLD_WAY: &str = "old way";

const PATIENCE: Duration = Duration::from_secs(5);
/// Long enough for something to happen that must not.
const QUIET: Duration = Duration::from_millis(500);

fn main() -> Result<()> {
    part("starting");
    let arguments: Vec<_> = env::args().collect();
    if let [_, role] = &arguments[..]
        && role == "drag"
    {
        part("dragging");
        return drag();
    }
    if let [_, role, name, options @ ..] = &arguments[..]
        && role == "side"
    {
        let has = |option| options.iter().any(|one| one == option);
        part("one of the two sides");
        use_old_way(has(OLD_WAY));
        return side(name.clone(), has(OPEN), has(SHARES_PRIVATE), has(IN_USE));
    }
    part("copied text can be pasted on the other mac");
    copied_text_can_be_pasted_on_the_other_mac()?;
    part("universal clipboard does not get in the way");
    universal_clipboard_does_not_get_in_the_way(&[OPEN])?;
    use_old_way(true);
    part("universal clipboard does not get in the way, the old way");
    universal_clipboard_does_not_get_in_the_way(&[OPEN, OLD_WAY])?;
    use_old_way(false);
    part("nothing is exchanged before the user has logged in");
    nothing_is_exchanged_before_the_user_has_logged_in()?;
    part("only the text on offer can be fetched");
    only_the_text_on_offer_can_be_fetched()?;
    part("passwords reach only the host");
    passwords_reach_only_the_host()?;
    part("passwords stay while the user is away");
    passwords_stay_while_the_user_is_away()?;
    part("pictures can be pasted on the other mac");
    pictures_can_be_pasted_on_the_other_mac()?;
    part("files can be pasted on the other mac");
    files_can_be_pasted_on_the_other_mac()?;
    part("large things are refused like text");
    large_things_are_refused_like_text()?;
    part("nobody gets more than they ask for");
    nobody_gets_more_than_they_ask_for()?;
    part("broken transfers give nothing");
    broken_transfers_give_nothing()?;
    part("dragged files arrive");
    dragged_files_arrive()?;
    println!("test result: ok");
    Ok(())
}

fn dragged_files_arrive() -> Result<()> {
    let status = Command::new(env::current_exe()?).arg("drag").status()?;
    ensure!(status.success(), "dragging ended with {status}");
    Ok(())
}

/// Both sides in a program of its own, because the clipboard needs the main thread.
fn drag() -> Result<()> {
    let runtime = tokio::runtime::Runtime::new()?;
    thread::spawn(move || {
        let result = runtime.block_on(async {
            drag_both_ways().await?;
            a_full_disk_is_told().await
        });
        if let Err(e) = &result {
            eprintln!("{e:#}");
        }
        process::exit(result.is_err().into());
    });
    app::run_in_background()
}

async fn drag_both_ways() -> Result<()> {
    let name = |side| format!("porthole-test-{}-{side}", process::id());
    let here = Clipboard::new(Board::named(&name("a")), true);
    let there = Clipboard::new(Board::named(&name("b")), false);
    let (a, mut from_a, mut bulk_a) = here.connect();
    let (b, mut from_b, mut bulk_b) = there.connect();
    let folder = env::temp_dir().join(name("drag"));
    fs::create_dir_all(folder.join("Folder"))?;
    let paths = vec![folder.join("one file"), folder.join("Folder")];
    fs::write(&paths[0], vec![7; 3_000_000])?;
    fs::write(paths[1].join("inside"), "more")?;

    // Nobody is logged in.
    a.drag(paths.clone()).await;
    ensure!(from_a.try_recv().is_err(), "dragged too early");
    a.open(false);
    b.open(false);
    a.settled().await;
    b.settled().await;
    a.drag(paths.clone()).await;
    let Some(Message::Drag { number, items }) = from_a.recv().await else {
        anyhow::bail!("no drag");
    };
    let names: Vec<_> = items.iter().map(|it| (it.name(), it.is_folder())).collect();
    ensure!(
        names == [("one file", false), ("Folder", true)],
        "{names:?}"
    );

    let pass_on = async {
        loop {
            tokio::select! {
                Some(message) = from_a.recv() => b.receive(message),
                Some(message) = from_b.recv() => a.receive(message),
                Some(bulk) = bulk_a.recv() => b.receive_bulk(bulk),
                Some(bulk) = bulk_b.recv() => a.receive_bulk(bulk),
            }
        }
    };
    let test = async {
        // Into the host.
        let dragged = b.receive_drag(number, &items)?;
        ensure!(fs::metadata(&dragged.paths()[0])?.len() == 0, "too early");
        ensure!(!a.is_dropping(), "nothing was dropped yet");
        let seen = async {
            while !a.is_dropping() {
                tokio::task::yield_now().await;
            }
        };
        let (whole, ()) = tokio::join!(b.fetch(&dragged), seen);
        ensure!(whole, "nothing arrived");
        while a.is_dropping() {
            tokio::task::yield_now().await;
        }
        same(&paths[0], &dragged.paths()[0])?;
        same(&paths[1], &dragged.paths()[1])?;
        // Something else is dragged by now.
        let old = b.receive_drag(number + 1, &items)?;
        ensure!(!b.fetch(&old).await, "something arrived");

        // Out of it, where an app asks for each file on a thread of its own.
        let place = folder.join("place");
        fs::create_dir(&place)?;
        let fetch = |file: usize| {
            let there = there.clone();
            let to = place.join(paths[file].file_name().unwrap_or_default());
            tokio::task::spawn_blocking(move || {
                there.fetch_dragged(number, 2, file, |from| Ok(fs::rename(from, to)?))
            })
        };
        let (one, two) = tokio::join!(fetch(0), fetch(1));
        one??;
        two??;
        same(&paths[0], &place.join("one file"))?;
        same(&paths[1], &place.join("Folder"))?;

        a.close();
        let late = b.receive_drag(number, &items)?;
        ensure!(!b.fetch(&late).await, "something arrived after the end");
        anyhow::Ok(())
    };
    let result = tokio::select! {
        result = test => result,
        () = pass_on => unreachable!(),
        () = tokio::time::sleep(PATIENCE) => Err(anyhow::anyhow!("it takes too long")),
    };
    fs::remove_dir_all(&folder)?;
    result
}

/// A file that is larger than any disk is dropped. The one here takes no room, because nothing was written to it.
async fn a_full_disk_is_told() -> Result<()> {
    let name = |side| format!("porthole-test-{}-{side}", process::id());
    let here = Clipboard::new(Board::named(&name("c")), true);
    let there = Clipboard::new(Board::named(&name("d")), false);
    let (a, mut from_a, mut bulk_a) = here.connect();
    let (b, mut from_b, _bulk_b) = there.connect();
    a.open(false);
    b.open(false);
    a.settled().await;
    b.settled().await;
    let path = env::temp_dir().join(name("huge"));
    fs::File::create(&path)?.set_len(1 << 50)?;
    a.drag(vec![path.clone()]).await;
    let Some(Message::Drag { number, items }) = from_a.recv().await else {
        anyhow::bail!("no drag");
    };
    let pass_on = async {
        loop {
            tokio::select! {
                Some(message) = from_a.recv() => b.receive(message),
                Some(message) = from_b.recv() => a.receive(message),
                Some(bulk) = bulk_a.recv() => b.receive_bulk(bulk),
            }
        }
    };
    let test = async {
        let dragged = b.receive_drag(number, &items)?;
        ensure!(!b.fetch(&dragged).await, "it arrived");
        let told = *there.progress().borrow();
        ensure!(told == Some(Progress::NoSpace), "the user hears {told:?}");
        // So does a user who works at the other Mac, and nothing takes it back.
        let mut progress = here.progress();
        let told = progress.wait_for(|it| *it == Some(Progress::NoSpaceThere));
        let told = tokio::time::timeout(PATIENCE / 2, told).await.is_ok();
        ensure!(told, "the other user hears {:?}", *here.progress().borrow());
        while a.is_dropping() {
            tokio::task::yield_now().await;
        }
        let told = *here.progress().borrow();
        ensure!(told == Some(Progress::NoSpaceThere), "and then {told:?}");
        anyhow::Ok(())
    };
    let result = tokio::select! {
        result = test => result,
        () = pass_on => unreachable!(),
        () = tokio::time::sleep(PATIENCE) => Err(anyhow::anyhow!("it takes too long")),
    };
    fs::remove_file(&path)?;
    result
}

/// One of the two programs, with its connection as standard input.
fn side(name: String, open: bool, shares_private: bool, in_use: bool) -> Result<()> {
    let stream = UnixStream::from(std::io::stdin().as_fd().try_clone_to_owned()?);
    let runtime = tokio::runtime::Runtime::new()?;
    let clipboard = Clipboard::new(Board::named(&name), shares_private);
    clipboard.in_use(in_use);
    thread::spawn(move || {
        let result = runtime.block_on(serve(stream, clipboard, open));
        // The other side is gone, which is how every test ends.
        process::exit(result.is_ok().into());
    });
    app::run_in_background()
}

async fn serve(stream: UnixStream, clipboard: Arc<Clipboard>, open: bool) -> Result<()> {
    stream.set_nonblocking(true)?;
    let (mut from, mut to) = tokio::net::UnixStream::from_std(stream)?.into_split();
    let (connection, mut messages, mut bulk) = clipboard.connect();
    if open {
        connection.open(false);
        connection.settled().await;
    }
    println!("ready");
    let outgoing = async {
        loop {
            let message = tokio::select! {
                Some(message) = messages.recv() => ToAgent::Clipboard(message),
                Some(bulk) = bulk.recv() => ToAgent::Bulk(bulk),
            };
            mux::write(&mut to, &message).await?;
        }
    };
    let incoming = async {
        loop {
            match mux::read(&mut from).await? {
                ToAgent::Clipboard(message) => connection.receive(message),
                ToAgent::Bulk(bulk) => connection.receive_bulk(bulk),
                other => anyhow::bail!("not for a clipboard: {other:?}"),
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
        connection.poll(true);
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
        let text = self.board.text(self.board.number()?, true)?;
        Ok(text.ok().map(|text| text.to_string()))
    }

    /// Waits until something new was copied here.
    fn changed(&self, before: i64) -> Result<()> {
        let started = Instant::now();
        while self.board.number()? == before {
            ensure!(started.elapsed() < PATIENCE, "nothing was copied");
            thread::sleep(Duration::from_millis(5));
        }
        // Emptying it counts too, so the promise may be a moment away.
        while self.board.contents(self.board.number()?)?.is_none() {
            ensure!(started.elapsed() < PATIENCE, "nothing is there");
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

/// Apple brings what was copied on the other Mac too, a moment after us.
fn universal_clipboard_does_not_get_in_the_way(options: &[&str]) -> Result<()> {
    let (a, b) = UnixStream::pair()?;
    let (a, b) = (Side::start("a", options, a)?, Side::start("b", options, b)?);
    // The old way waits before it asks what something is.
    let wait = match b.board.why_not() {
        None => {
            println!("Universal Clipboard, the quick way");
            QUIET
        }
        Some(why) => {
            println!("Universal Clipboard, the old way: {why:#}");
            KNOWN + Duration::from_secs(1)
        }
    };
    // Without an offer it stays where it is, and does not go back to where it may have come from.
    let copied = a.board.number()?;
    b.board.copy_from_elsewhere("from elsewhere")?;
    thread::sleep(wait);
    ensure!(a.board.number()? == copied, "it went back");
    ensure!(
        b.paste()?.as_deref() == Some("from elsewhere"),
        "it is gone"
    );

    let before = b.board.number()?;
    a.board.copy("one", false)?;
    b.changed(before)?;
    let copied = a.board.number()?;
    for _ in 0..2 {
        b.board.copy_from_elsewhere("from Apple")?;
        thread::sleep(wait);
        ensure!(b.paste()?.as_deref() == Some("one"), "Apple's was kept");
    }
    ensure!(a.board.number()? == copied, "it came back");

    // What the user copies themself stays, even if Apple brings something right after that.
    b.board.copy("mine", false)?;
    thread::sleep(wait);
    ensure!(a.paste()?.as_deref() == Some("mine"), "nothing was offered");
    b.board.copy_from_elsewhere("from Apple")?;
    thread::sleep(wait);
    ensure!(
        b.paste()?.as_deref() == Some("from Apple"),
        "it was replaced"
    );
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
    let text = Secret::default();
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
            contents: Contents::TEXT,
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
    let text = Secret::new("for everyone".to_owned());
    ensure!(receive(&mut peer)? == ToAgent::Clipboard(Message::Text { number, text }));
    side.board.copy("a password", true)?;
    thread::sleep(QUIET);
    send(&mut peer, Message::Fetch { number })?;
    ensure!(receive(&mut peer)? == nothing(number), "old text got out");
    Ok(())
}

fn passwords_reach_only_the_host() -> Result<()> {
    let (viewer, host) = UnixStream::pair()?;
    let viewer = Side::start("viewer", &[OPEN, SHARES_PRIVATE, IN_USE], viewer)?;
    let host = Side::start("host", &[OPEN], host)?;
    let before = host.board.number()?;
    viewer.board.copy("a password", true)?;
    host.changed(before)?;
    // The mark may come a moment after the text.
    thread::sleep(QUIET);
    let private = host
        .board
        .contents(host.board.number()?)?
        .is_some_and(|it| it.private);
    ensure!(private, "the mark got lost");
    ensure!(host.paste()?.as_deref() == Some("a password"));

    host.board.copy("another password", true)?;
    // It may be offered before its mark is there, but it never arrives.
    thread::sleep(QUIET);
    ensure!(viewer.paste()?.as_deref() != Some("another password"));
    Ok(())
}

fn passwords_stay_while_the_user_is_away() -> Result<()> {
    let (mut peer, side) = UnixStream::pair()?;
    let side = Side::start("away", &[OPEN, SHARES_PRIVATE], side)?;
    side.board.copy("a password", true)?;
    let number = offer(&mut peer)?;
    // It may be offered again once its mark is there.
    thread::sleep(QUIET);
    send(&mut peer, Message::Fetch { number })?;
    loop {
        match receive(&mut peer)? {
            ToAgent::Clipboard(Message::Offer { .. }) => {}
            got => {
                ensure!(got == nothing(number), "the password got out");
                break;
            }
        }
    }
    Ok(())
}

/// Not a picture, but nobody here looks closer than at its start.
fn picture(length: usize) -> Vec<u8> {
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.extend((0..length).map(|i| (i * 31 % 251) as u8));
    png
}

fn pictures_can_be_pasted_on_the_other_mac() -> Result<()> {
    let (a, b) = UnixStream::pair()?;
    let (a, b) = (Side::start("c", &[OPEN], a)?, Side::start("d", &[OPEN], b)?);
    for length in [100, 5_000_000] {
        for (from, to) in [(&a, &b), (&b, &a)] {
            let png = picture(length);
            let before = to.board.number()?;
            from.board.copy_image(&png)?;
            to.changed(before)?;
            let started = Instant::now();
            let found = to.board.image(to.board.number()?, false)?;
            ensure!(found.as_ref() == Ok(&png), "another picture arrived");
            println!("picture of {length} bytes in {:?}", started.elapsed());
        }
    }
    Ok(())
}

/// A folder that is gone after the test.
struct Folder(PathBuf);

impl Folder {
    fn new() -> Result<Self> {
        let folder = env::temp_dir().join(format!("porthole-test-{}", process::id()));
        fs::create_dir(&folder)?;
        Ok(Self(folder))
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn same(a: &Path, b: &Path) -> Result<()> {
    ensure!(a.file_name() == b.file_name(), "{a:?} became {b:?}");
    if !a.is_dir() {
        ensure!(fs::read(a)? == fs::read(b)?, "{a:?} has changed");
        return Ok(());
    }
    ensure!(fs::read_dir(a)?.count() == fs::read_dir(b)?.count());
    for inside in fs::read_dir(a)? {
        let inside = inside?.path();
        same(&inside, &b.join(inside.file_name().context("no name")?))?;
    }
    Ok(())
}

fn files_can_be_pasted_on_the_other_mac() -> Result<()> {
    let folder = Folder::new()?;
    let large = folder.0.join("large.bin");
    fs::write(&large, picture(100_000_000))?;
    // As macOS itself spells an ü in paths.
    let small = folder.0.join("u\u{308} 🎉 100%.txt");
    fs::write(&small, "small")?;
    let tree = folder.0.join("a folder");
    fs::create_dir_all(tree.join("in/side"))?;
    for number in 0..300 {
        fs::write(tree.join(format!("in/side/{number}")), picture(number))?;
    }
    let (a, b) = UnixStream::pair()?;
    let (a, b) = (Side::start("e", &[OPEN], a)?, Side::start("f", &[OPEN], b)?);
    let all = [small.clone(), tree, large.clone()];
    for (from, to, files) in [(&a, &b, &all[..1]), (&b, &a, &all), (&a, &b, &all[2..])] {
        let before = to.board.number()?;
        from.board.copy_files(files)?;
        to.changed(before)?;
        let offered = to
            .board
            .contents(to.board.number()?)?
            .map_or(0, |it| it.files);
        ensure!(offered == files.len(), "{offered} files were offered");
        let started = Instant::now();
        let found = to.board.files(to.board.number()?, true)?;
        let found = found.context("nothing arrived")?;
        println!("{} files in {:?}", found.len(), started.elapsed());
        ensure!(found.len() == files.len());
        for (file, found) in files.iter().zip(&found) {
            ensure!(file != found, "it was not even sent");
            same(file, found)?;
        }
        // Pasting again needs no other transfer.
        let started = Instant::now();
        ensure!(to.board.files(to.board.number()?, true)? == Ok(found));
        ensure!(started.elapsed() < Duration::from_millis(200));
    }
    // They were copied, but are gone.
    let before = b.board.number()?;
    a.board
        .copy_files(&[small.clone(), folder.0.join("gone")])?;
    b.changed(before)?;
    ensure!(b.board.files(b.board.number()?, true)?.is_err());
    Ok(())
}

fn get(peer: &mut UnixStream, number: u64, what: Large, credit: u64) -> Result<u64> {
    let transfer = credit.wrapping_mul(3);
    let get = Message::Get {
        transfer,
        number,
        what,
        credit,
    };
    send(peer, get)?;
    Ok(transfer)
}

fn refused(transfer: u64) -> ToAgent {
    let whole = false;
    ToAgent::Bulk(Bulk::Done { transfer, whole })
}

fn offer(from: &mut UnixStream) -> Result<u64> {
    match receive(from)? {
        ToAgent::Clipboard(Message::Offer { number, .. }) => Ok(number),
        other => anyhow::bail!("no offer, but {other:?}"),
    }
}

fn large_things_are_refused_like_text() -> Result<()> {
    let (mut peer, side) = UnixStream::pair()?;
    let side = Side::start("closed large", &[], side)?;
    side.board.copy_files(&[env::current_exe()?])?;
    let number = side.board.number()?.cast_unsigned();
    for what in [Large::Files, Large::Image] {
        let transfer = get(&mut peer, number, what, 1 << 20)?;
        ensure!(receive(&mut peer)? == refused(transfer), "it got out");
    }

    let (mut peer, side) = UnixStream::pair()?;
    let side = Side::start("offer large", &[OPEN], side)?;
    side.board.copy_image(&picture(10))?;
    let number = offer(&mut peer)?;
    // There are no files, only a picture.
    for (number, what) in [(number - 1, Large::Image), (number, Large::Files)] {
        let transfer = get(&mut peer, number, what, 1 << 20)?;
        ensure!(receive(&mut peer)? == refused(transfer), "it got out");
    }
    side.board.copy("something else", false)?;
    offer(&mut peer)?;
    let transfer = get(&mut peer, number, Large::Image, 1 << 20)?;
    ensure!(receive(&mut peer)? == refused(transfer), "it got out");
    Ok(())
}

fn nobody_gets_more_than_they_ask_for() -> Result<()> {
    let (mut peer, side) = UnixStream::pair()?;
    let side = Side::start("slow", &[OPEN], side)?;
    let png = picture(1_000_000);
    side.board.copy_image(&png)?;
    let number = offer(&mut peer)?;
    let transfer = get(&mut peer, number, Large::Image, 100_000)?;
    let mut arrived = Vec::new();
    let mut take = |peer: &mut UnixStream, until: usize| {
        while arrived.len() < until {
            match receive(peer)? {
                ToAgent::Bulk(Bulk::Piece { bytes, .. }) => arrived.extend(bytes),
                other => anyhow::bail!("not a piece: {other:?}"),
            }
        }
        ensure!(arrived[..] == png[..until], "other bytes arrived");
        Ok(())
    };
    take(&mut peer, 100_000)?;
    peer.set_read_timeout(Some(QUIET))?;
    ensure!(peer.read(&mut [0]).is_err(), "more than we asked for");
    // Asking for something that they may not have doesn't end it.
    let other = get(&mut peer, number + 1, Large::Image, 1)?;
    ensure!(receive(&mut peer)? == refused(other), "it got out");
    let credit = 300_000;
    send(&mut peer, Message::More { transfer, credit })?;
    take(&mut peer, 300_000)?;
    send(&mut peer, Message::Stop { transfer })?;
    ensure!(receive(&mut peer)? == refused(transfer), "it did not stop");
    // The next one works, also with more than there is.
    let transfer = get(&mut peer, number, Large::Image, u64::MAX)?;
    let mut length = 0;
    loop {
        match receive(&mut peer)? {
            ToAgent::Bulk(Bulk::Piece { bytes, .. }) => length += bytes.len(),
            ToAgent::Bulk(done) => {
                let whole = true;
                ensure!(done == Bulk::Done { transfer, whole });
                break;
            }
            other => anyhow::bail!("not a piece: {other:?}"),
        }
    }
    ensure!(length == png.len());
    Ok(())
}

/// What an app gets if the other side does `answer` when it pastes a file.
fn paste_from(
    name: &str,
    answer: impl FnOnce(&mut UnixStream, u64) -> Result<()> + Send + 'static,
) -> Result<()> {
    let (mut peer, side) = UnixStream::pair()?;
    let side = Side::start(name, &[OPEN], side)?;
    let before = side.board.number()?;
    let contents = Contents {
        files: 2,
        ..Contents::default()
    };
    let offer = Message::Offer {
        number: 7,
        private: false,
        contents,
    };
    send(&mut peer, offer)?;
    side.changed(before)?;
    let peer = thread::spawn(move || -> Result<UnixStream> {
        let ToAgent::Clipboard(Message::Get {
            transfer,
            number: 7,
            what: Large::Files,
            ..
        }) = receive(&mut peer)?
        else {
            anyhow::bail!("nobody pastes");
        };
        answer(&mut peer, transfer)?;
        Ok(peer)
    });
    let started = Instant::now();
    let found = side.board.files(side.board.number()?, true)?;
    ensure!(found.is_err(), "{name}: {found:?} arrived");
    ensure!(started.elapsed() < PATIENCE, "{name}: that took too long");
    peer.join().expect("the other side works")?;
    let prefix = format!("porthole-paste-{}-", side.child.id());
    for entry in fs::read_dir(env::temp_dir())? {
        let left = entry?.file_name();
        let left = left.to_string_lossy();
        ensure!(!left.starts_with(&prefix), "{name}: {left} is left");
    }
    Ok(())
}

fn broken_transfers_give_nothing() -> Result<()> {
    let piece = |transfer, bytes: &[u8]| {
        let bytes = bytes.to_vec();
        ToAgent::Bulk(Bulk::Piece {
            transfer,
            bytes: bytes.into(),
        })
        .encode()
    };
    let done = |transfer, whole| ToAgent::Bulk(Bulk::Done { transfer, whole }).encode();
    paste_from("refused", move |peer, transfer| {
        Ok(peer.write_all(&done(transfer, false))?)
    })?;
    paste_from("ends early", move |peer, transfer| {
        peer.write_all(&piece(transfer, &[1, 0]))?;
        Ok(peer.write_all(&done(transfer, true))?)
    })?;
    paste_from("evil", move |peer, transfer| {
        let mut evil = vec![1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 1];
        evil.extend([0; 10]);
        evil.extend([1, 0, 0, 0, 0, 0, 0, 0, 7, 0]);
        evil.extend(b"../evilx");
        peer.write_all(&piece(transfer, &evil))?;
        Ok(peer.write_all(&done(transfer, true))?)
    })?;
    paste_from("too much", move |peer, transfer| {
        // A file that never ends.
        let mut start = vec![1, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1];
        start.extend([0; 10]);
        start.extend([0, 0, 0, 0, 1, 0, 0, 0, 1, 0, b'a']);
        let mut more = Vec::new();
        for _ in 0..200 {
            more.extend(piece(transfer, &[0; Bulk::MAX_PIECE]));
        }
        peer.write_all(&piece(transfer, &start))?;
        // Or it would wait for the rest, if it was quick enough to ask for all of that.
        more.extend(done(transfer, false));
        Ok(peer.write_all(&more)?)
    })?;
    Ok(())
}
