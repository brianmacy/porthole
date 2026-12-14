//! What was copied on one Mac can be pasted on the other. Host and viewer run the same code. Copying only tells the other
//! side what there is, which then promises it to its own apps. It travels when one of them asks for it: text at once, and
//! pictures and files piece by piece, beside everything else.

mod files;
mod transfer;

use std::{
    env, fs,
    io::{BufWriter, Read, Write},
    path::PathBuf,
    process,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use mac_sys::clipboard::{Clipboard as Board, Contents as Found, Found as Pasted, Wanted, wait};
use proto::{Bulk, Clipboard as Message, Contents, Large};
use rustix::process::{Pid, test_kill_process};
use tokio::{
    sync::{
        mpsc::{Receiver, Sender, UnboundedReceiver, UnboundedSender, channel, unbounded_channel},
        watch,
    },
    task::spawn_blocking,
    time::timeout,
};
use tracing::{debug, info, warn};

use crate::{
    files::Packed,
    transfer::{Credit, Incoming, Outgoing, Pieces, WINDOW},
};

/// How often to look for something new. macOS does not tell.
pub const POLL: Duration = Duration::from_millis(250);

/// The app that pastes hangs while it waits for the text.
const PATIENCE: Duration = Duration::from_secs(5);
/// The main thread can be busy for long, when macOS asks the user whether we may read the clipboard. They need their mouse
/// to answer, so nothing may wait for that.
const SOON: Duration = Duration::from_millis(250);
/// Universal Clipboard brings what was copied on the other Mac a second time, usually 1 to 3 s after us. Within this time
/// something from another device is taken for that.
const TWICE: Duration = Duration::from_secs(15);
/// macOS knows only then what Universal Clipboard has brought. Asking sooner holds up the main thread.
const KNOWN: Duration = Duration::from_secs(2);
/// An app that pastes a picture or files waits for this long, a little less than macOS allows. After that they go on
/// arriving, and can be pasted once they are there.
const HOLD: Duration = Board::PATIENCE.saturating_sub(Duration::from_secs(5));
/// Files are asked for one after the other. If one was not there, the others are not either.
const TOGETHER: Duration = Duration::from_secs(1);
/// How long files stay after something else was copied. The app that has pasted them may still be reading.
const KEEP: Duration = Duration::from_secs(600);
/// Largest picture in bytes.
const MAX_IMAGE: u64 = 256 << 20;
/// How a PNG file starts.
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";
/// Pieces that wait for the network.
const WAITING: usize = 4;
/// What the folders for arriving files are called, before the number of the program and one of their own.
const FOLDER: &str = "porthole-paste-";

/// Never the same twice in a program.
fn unique() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// How to look at the clipboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Look {
    /// For what the user wants to paste on the other side now.
    Now,
    /// The same, but never holds up the main thread for long.
    Gently,
    /// Only keeps what the other side has offered from being replaced by the same from Universal Clipboard.
    Keep,
}

/// How a picture or files are doing, for the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Progress {
    /// On their way.
    Moving {
        /// How many bytes have been.
        done: u64,
        /// How many there are.
        total: u64,
    },
    /// The app that pasted has given up, but pasting again works at once.
    Ready,
    /// Something went wrong.
    Failed,
}

/// This Mac's clipboard. It outlives connections, because a promise does too.
pub struct Clipboard {
    board: Board,
    /// Whether the other side may have text that a password manager has marked as private.
    shares_private: bool,
    /// Held while the clipboard is looked at or changed, but never on the main thread.
    turn: Mutex<()>,
    /// Never held while waiting for the main thread.
    state: Mutex<State>,
    progress: watch::Sender<Option<Progress>>,
}

#[derive(Default)]
struct State {
    /// The other side, while there is one.
    peer: Option<Peer>,
    /// Whether the other side may know about our clipboard and change it.
    open: bool,
    /// The clipboard's number when we last found something or were opened, and what there was, or `None` if it does not
    /// matter. It may still be marked as private later.
    seen: Option<(i64, Option<Found>)>,
    /// Its number after our own last change.
    own: Option<i64>,
    /// What we have promised last.
    promised: Option<Promised>,
    /// The number it has now.
    now: Option<Now>,
    /// The only contents that the other side may have.
    offered: Option<i64>,
    /// We are reading our clipboard for the other side.
    busy: bool,
    /// An app waits for this text.
    waiting: Option<(u64, mpsc::Sender<String>)>,
    /// What we send.
    sending: Option<(u64, Arc<Credit>)>,
    /// What arrives or has arrived last.
    download: Option<Download>,
    /// The files from before that, which may still be in use.
    before: Option<Arc<Got>>,
}

#[derive(Clone, Copy)]
struct Now {
    number: i64,
    since: Instant,
    /// Universal Clipboard has brought it. After a minute or two it is gone, and what was there before is back, with its
    /// number. The next one may get this number again.
    elsewhere: bool,
}

/// What the other side has offered.
#[derive(Clone, Copy)]
struct Promised {
    /// Never the same twice.
    promise: u64,
    /// The other side's.
    number: u64,
    private: bool,
    contents: Contents,
    since: Instant,
}

#[derive(Clone)]
struct Peer {
    messages: UnboundedSender<Message>,
    bulk: Sender<Bulk>,
}

/// A picture or files that an app has asked for.
struct Download {
    transfer: u64,
    /// The promise that it belongs to.
    promise: u64,
    what: Large,
    /// `None` when nothing may arrive any more.
    pieces: Option<Pieces>,
    /// How many apps wait for it.
    waiting: usize,
    /// When an app last did not get it.
    refused: Option<Instant>,
    /// When it ended, and with what, if it was whole.
    ended: Option<(Instant, Option<Arc<Got>>)>,
}

enum Got {
    Image(Vec<u8>),
    Files(
        Vec<PathBuf>,
        #[expect(dead_code, reason = "removes the files")] Folder,
    ),
}

/// For arriving files. It is gone once nobody needs it.
struct Folder(PathBuf);

impl Folder {
    fn new(transfer: u64) -> Result<Self> {
        let path = env::temp_dir().join(format!("{FOLDER}{}-{transfer}", process::id()));
        // Only for this user, like what may be in there.
        files::make_folder(&path, 0o700)?;
        Ok(Self(path))
    }

    /// Removes the folders of programs that do not run any more.
    fn clean() -> Result<()> {
        for entry in fs::read_dir(env::temp_dir())? {
            let entry = entry?;
            let name = entry.file_name();
            let program = name
                .to_str()
                .and_then(|name| name.strip_prefix(FOLDER)?.split_once('-')?.0.parse().ok())
                .and_then(Pid::from_raw);
            if let Some(program) = program
                && test_kill_process(program).is_err()
            {
                let path = entry.path();
                fs::remove_dir_all(&path).with_context(|| path.display().to_string())?;
            }
        }
        Ok(())
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        if let Err(e) = fs::remove_dir_all(&self.0) {
            warn!("could not remove {}: {e}", self.0.display());
        }
    }
}

impl State {
    /// Sends something to the other side, if it is there.
    fn tell(&self, message: Message) {
        if let Some(peer) = &self.peer {
            // Nobody listens only when the connection has just ended.
            let _ = peer.messages.send(message);
        }
    }

    /// Lets nothing more arrive or leave.
    fn stop(&mut self) {
        if let Some((_, credit)) = self.sending.take() {
            credit.stop();
        }
        if let Some(download) = &mut self.download {
            // Its thread then ends too.
            download.pieces = None;
        }
    }

    /// The download for a promise.
    fn download(&mut self, promise: u64, what: Large) -> Option<&mut Download> {
        let download = self.download.as_mut();
        download.filter(|it| it.promise == promise && it.what == what)
    }

    /// Forgets what nobody can paste any more, after something else was copied here.
    fn tidy(&mut self) {
        let Some(download) = &self.download else {
            return;
        };
        match &download.ended {
            None if download.waiting == 0 => {
                self.tell(Message::Stop {
                    transfer: download.transfer,
                });
                self.download = None;
            }
            Some((when, _)) if when.elapsed() > KEEP => {
                self.download = None;
                self.before = None;
            }
            _ => {}
        }
    }
}

/// The clipboard during one connection.
pub struct Connection(Arc<Clipboard>);

impl Clipboard {
    /// Starts closed. The other side can have contents from password managers only if this one `shares_private`.
    pub fn new(board: Board, shares_private: bool) -> Arc<Self> {
        if let Err(e) = Folder::clean() {
            warn!("could not remove old files: {e:#}");
        }
        Arc::new(Self {
            board,
            shares_private,
            turn: Mutex::default(),
            state: Mutex::default(),
            progress: watch::Sender::new(None),
        })
    }

    /// How the last picture or files are doing. `None` if there is nothing to tell.
    pub fn progress(&self) -> watch::Receiver<Option<Progress>> {
        self.progress.subscribe()
    }

    /// A new connection, closed at first, and what to send on it. The one before must have ended.
    pub fn connect(self: &Arc<Self>) -> (Connection, UnboundedReceiver<Message>, Receiver<Bulk>) {
        let (send, messages) = unbounded_channel();
        let (send_bulk, bulk) = channel(WAITING);
        let mut state = self.state();
        state.peer = Some(Peer {
            messages: send,
            bulk: send_bulk,
        });
        state.open = false;
        (Connection(self.clone()), messages, bulk)
    }

    fn state(&self) -> MutexGuard<'_, State> {
        // Every change is complete before anything can panic.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn turn(&self) -> MutexGuard<'_, ()> {
        self.turn.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn look(self: &Arc<Self>, how: Look) -> Result<()> {
        let _turn = self.turn();
        if !self.state().open {
            return Ok(());
        }
        let number = self.board.number()?;
        let twice = {
            let mut state = self.state();
            let now = state.now.filter(|now| now.number == number);
            let Now {
                since, elsewhere, ..
            } = now.unwrap_or(Now {
                number,
                since: Instant::now(),
                elsewhere: false,
            });
            state.now = Some(Now {
                number,
                since,
                elsewhere,
            });
            if state.own == Some(number) || elsewhere {
                return Ok(());
            }
            let twice = state
                .promised
                .filter(|it| since.duration_since(it.since) < TWICE);
            let wait = match how {
                Look::Now => false,
                Look::Gently => twice.is_some() && since.elapsed() < KNOWN,
                Look::Keep => twice.is_none(),
            };
            if wait {
                return Ok(());
            }
            if let Some((seen, found)) = state.seen
                && seen == number
                // Marks come late only for text.
                && found.is_none_or(|found| found.private || found.files > 0)
            {
                return Ok(());
            }
            twice
        };
        // Looks again next time if there is nothing, because it may still be on its way.
        let Some(found) = self.board.contents()? else {
            return Ok(());
        };
        if found.elsewhere {
            if let Some(promised) = twice {
                debug!("Universal Clipboard has brought it too");
                return self.fulfil(promised);
            }
            // Not offered. It may be the other side's own, which would then replace itself and be gone.
            if let Some(now) = &mut self.state().now {
                now.elsewhere = true;
            }
            return Ok(());
        }
        let mut state = self.state();
        // The user has copied something themself.
        state.promised = None;
        if how == Look::Keep {
            // It is offered once they come back.
            return Ok(());
        }
        state.tidy();
        // Offered again if the mark came late, so that the other side marks it too.
        if state.seen == Some((number, Some(found))) {
            return Ok(());
        }
        state.seen = Some((number, Some(found)));
        state.offered = None;
        let files = u16::try_from(found.files).unwrap_or(u16::MAX);
        if files > Contents::MAX_FILES {
            warn!("too many files to paste on the other Mac: {}", found.files);
            return Ok(());
        }
        let private = found.private;
        if self.shares_private || !private {
            state.offered = Some(number);
            state.tell(Message::Offer {
                number: number.cast_unsigned(),
                private,
                contents: Contents {
                    text: found.text,
                    image: found.image,
                    files,
                },
            });
        }
        Ok(())
    }

    fn promise(self: &Arc<Self>, number: u64, private: bool, contents: Contents) -> Result<()> {
        let _turn = self.turn();
        self.fulfil(Promised {
            promise: unique(),
            number,
            private,
            contents,
            since: Instant::now(),
        })
    }

    /// Promises it to the apps on this Mac, for the first time or once more.
    fn fulfil(self: &Arc<Self>, promised: Promised) -> Result<()> {
        let Promised {
            promise,
            number,
            private,
            contents,
            ..
        } = promised;
        let clipboard = self.clone();
        let offered = Found {
            text: contents.text,
            image: contents.image,
            files: contents.files.into(),
            private,
            elsewhere: false,
        };
        let own = self.board.promise(offered, move |wanted| match wanted {
            Wanted::Text => clipboard.fetch(number).map(Pasted::Text),
            Wanted::Image => {
                let got = clipboard.get(promise, number, Large::Image, 0)?;
                match &*got {
                    Got::Image(png) => Some(Pasted::Image(png.clone())),
                    Got::Files(..) => None,
                }
            }
            Wanted::File(file) => {
                let got = clipboard.get(promise, number, Large::Files, offered.files)?;
                match &*got {
                    Got::Files(paths, _) => paths.get(file).cloned().map(Pasted::File),
                    Got::Image(_) => None,
                }
            }
        })?;
        let mut state = self.state();
        state.own = Some(own);
        state.promised = Some(promised);
        Ok(())
    }

    /// Asks the other side for a picture or for all its `files`, unless they are here or on their way already. Runs on the
    /// main thread, for an app that pastes.
    fn get(
        self: &Arc<Self>,
        promise: u64,
        number: u64,
        what: Large,
        files: usize,
    ) -> Option<Arc<Got>> {
        {
            let mut state = self.state();
            let mut start = true;
            if let Some(download) = state.download(promise, what) {
                if download.refused.is_some_and(|it| it.elapsed() < TOGETHER) {
                    return None;
                }
                start = matches!(download.ended, Some((_, None)));
            }
            if start {
                self.start(&mut state, promise, number, what, files)?;
            }
            state.download(promise, what)?.waiting += 1;
        }
        let started = Instant::now();
        let waited = wait(|| {
            let mut state = self.state();
            let download = state.download(promise, what);
            started.elapsed() > HOLD || download.is_none_or(|it| it.ended.is_some())
        });
        let mut state = self.state();
        let download = state.download(promise, what)?;
        download.waiting -= 1;
        let got = download.ended.as_ref().and_then(|(_, got)| got.clone());
        if got.is_none() {
            download.refused = Some(Instant::now());
        }
        match waited {
            Ok(()) if got.is_none() => warn!("could not paste yet"),
            Ok(()) => {
                // Pasting has worked, so there is nothing left to tell.
                self.progress.send_replace(None);
            }
            Err(e) => warn!("could not paste: {e:#}"),
        }
        got
    }

    /// `None` if the other side is not there.
    fn start(
        self: &Arc<Self>,
        state: &mut State,
        promise: u64,
        number: u64,
        what: Large,
        files: usize,
    ) -> Option<()> {
        if !state.open {
            return None;
        }
        let transfer = unique();
        let get = Message::Get {
            transfer,
            number,
            what,
            credit: WINDOW,
        };
        state.peer.as_ref()?.messages.send(get).ok()?;
        let (send, pieces) = mpsc::channel();
        let before = state.download.replace(Download {
            transfer,
            promise,
            what,
            pieces: Some(Pieces {
                send,
                left: WINDOW,
                credit: WINDOW,
            }),
            waiting: 0,
            refused: None,
            ended: None,
        });
        if let Some((_, Some(got))) = before.and_then(|it| it.ended) {
            state.before = Some(got);
        }
        let clipboard = self.clone();
        thread::spawn(move || clipboard.arrive(transfer, what, files, pieces));
        Some(())
    }

    /// Receives a picture or files, on a thread of its own.
    fn arrive(&self, transfer: u64, what: Large, files: usize, pieces: mpsc::Receiver<Bulk>) {
        let started = Instant::now();
        let total = AtomicU64::new(0);
        let more = |done: u64, credit: Option<u64>| {
            let total = total.load(Ordering::Relaxed);
            if total > 0 {
                let done = done.min(total);
                self.progress
                    .send_replace(Some(Progress::Moving { done, total }));
            }
            let Some(credit) = credit else {
                return;
            };
            let mut state = self.state();
            if let Some(download) = &mut state.download
                && download.transfer == transfer
                && let Some(pieces) = &mut download.pieces
            {
                // Only here do both know the new total.
                pieces.left += credit - pieces.credit;
                pieces.credit = credit;
            } else {
                return;
            }
            state.tell(Message::More { transfer, credit });
        };
        let mut from = Incoming {
            pieces,
            piece: Vec::new(),
            read: 0,
            before: 0,
            credit: WINDOW,
            ended: false,
            more,
        };
        let result = match what {
            Large::Image => read_image(&mut from).map(Got::Image),
            Large::Files => Folder::new(transfer).and_then(|folder| {
                let known = |bytes| total.store(bytes, Ordering::Relaxed);
                let paths = files::unpack(&mut from, &folder.0, files, known)?;
                // The other side may only then say that something was wrong.
                ensure!(from.read(&mut [0])? == 0, "more than was announced");
                Ok(Got::Files(paths, folder))
            }),
        };
        let mut state = self.state();
        let Some(download) = &mut state.download else {
            return;
        };
        if download.transfer != transfer {
            return;
        }
        let stopped = download.pieces.take().is_none();
        let got = result
            .map(Arc::new)
            .map_err(|e| warn!("could not paste: {e:#}"));
        let failed = got.is_err();
        download.ended = Some((Instant::now(), got.ok()));
        if failed {
            state.tell(Message::Stop { transfer });
        }
        self.finish(started, failed, stopped);
    }

    /// Tells the user how it went.
    fn finish(&self, started: Instant, failed: bool, stopped: bool) {
        self.progress.send_replace(match () {
            () if stopped => None,
            () if failed => Some(Progress::Failed),
            () if started.elapsed() > HOLD => Some(Progress::Ready),
            () => None,
        });
    }

    /// Sends a picture or files that an app on the other side wants.
    fn give(self: &Arc<Self>, transfer: u64, number: u64, what: Large, credit: u64) {
        let credit = Credit::new(credit);
        let (peer, allowed) = {
            let mut state = self.state();
            let Some(peer) = state.peer.clone() else {
                return;
            };
            if let Some((_, before)) = state.sending.replace((transfer, credit.clone())) {
                before.stop();
            }
            let offered = state.offered == Some(number.cast_signed());
            let allowed = state.open && !state.busy && offered;
            state.busy |= allowed;
            (peer, allowed)
        };
        let clipboard = self.clone();
        thread::spawn(move || {
            let whole = allowed && clipboard.send(transfer, number, what, &credit, &peer.bulk);
            // Nobody listens only when the connection has just ended.
            let _ = peer.bulk.blocking_send(Bulk::Done { transfer, whole });
        });
    }

    /// Returns whether all of it was sent.
    fn send(
        &self,
        transfer: u64,
        number: u64,
        what: Large,
        credit: &Arc<Credit>,
        peer: &Sender<Bulk>,
    ) -> bool {
        enum Ours {
            Image(Vec<u8>),
            Files(Vec<PathBuf>),
        }
        let started = Instant::now();
        let number = number.cast_signed();
        // macOS may first ask the user.
        let ours = match what {
            Large::Image => {
                let image = self.board.image(number, self.shares_private);
                image.map(|it| it.map(Ours::Image))
            }
            Large::Files => {
                let files = self.board.files(number, self.shares_private);
                files.map(|it| it.map(Ours::Files))
            }
        };
        self.state().busy = false;
        let result = ours.and_then(|ours| {
            let ours = ours.context("it is not on the clipboard any more")?;
            let (files, total) = match &ours {
                Ours::Image(png) => (None, png.len() as u64),
                Ours::Files(paths) => {
                    let files = Packed::new(paths)?;
                    let total = files.bytes();
                    (Some(files), total)
                }
            };
            let to = Outgoing {
                transfer,
                credit: credit.clone(),
                peer: peer.clone(),
                sent: 0,
                progress: |sent: u64| {
                    let done = sent.min(total);
                    self.progress
                        .send_replace(Some(Progress::Moving { done, total }));
                },
            };
            let mut to = BufWriter::with_capacity(Bulk::MAX_PIECE, to);
            match (&ours, files) {
                (Ours::Image(png), _) => {
                    ensure!(
                        total <= MAX_IMAGE,
                        "a picture with {total} bytes is too large"
                    );
                    to.write_all(png)?;
                }
                (_, Some(files)) => files.write(&mut to)?,
                (_, None) => {}
            }
            Ok(to.flush()?)
        });
        let stopped = credit.is_stopped();
        match &result {
            Ok(()) => info!(?what, "sent what was copied"),
            Err(_) if stopped => info!(?what, "the other Mac does not need the rest"),
            Err(e) => warn!("could not copy: {e:#}"),
        }
        self.finish(started, result.is_err(), stopped);
        result.is_ok()
    }

    /// Asks the other side for its text. Runs on the main thread, for an app that pastes.
    fn fetch(&self, number: u64) -> Option<String> {
        let (send, text) = mpsc::channel();
        {
            let mut state = self.state();
            if !state.open {
                return None;
            }
            state.waiting = Some((number, send));
            let peer = state.peer.as_ref()?;
            peer.messages.send(Message::Fetch { number }).ok()?;
        }
        match text.recv_timeout(PATIENCE) {
            Ok(text) => Some(text).filter(|text| !text.is_empty()),
            Err(e) => {
                warn!("could not paste: {e}");
                None
            }
        }
    }

    /// Finds the text for an app on the other side.
    fn answer(&self, number: u64) {
        let peer = {
            let mut state = self.state();
            let allowed = state.open && !state.busy;
            let offered = state.offered == Some(number.cast_signed());
            let Some(peer) = state.peer.clone() else {
                return;
            };
            if !allowed || !offered {
                // Nobody listens only when the connection has just ended.
                let _ = peer.messages.send(Message::Text {
                    number,
                    text: String::new(),
                });
                return;
            }
            state.busy = true;
            peer
        };
        let found = self.board.text(number.cast_signed(), self.shares_private);
        let mut state = self.state();
        state.busy = false;
        // Reading may have taken long, because macOS asked the user.
        let text = found.map(|text| text.filter(|_| state.open).unwrap_or_default());
        let text = text.and_then(check).unwrap_or_else(|e| {
            warn!("could not copy: {e:#}");
            String::new()
        });
        let _ = peer.messages.send(Message::Text { number, text });
    }
}

fn read_image(from: &mut impl Read) -> Result<Vec<u8>> {
    let mut png = Vec::new();
    from.take(MAX_IMAGE + 1).read_to_end(&mut png)?;
    ensure!(png.len() as u64 <= MAX_IMAGE, "the picture is too large");
    ensure!(png.starts_with(PNG), "not a picture");
    Ok(png)
}

fn check(text: String) -> Result<String> {
    let (length, limit) = (text.len(), Message::MAX_TEXT);
    ensure!(
        length <= limit,
        "{length} bytes of text are too much to paste on the other Mac, at most {limit}"
    );
    Ok(text)
}

impl Connection {
    /// From now on both sides may use each other's clipboard. With `current`, that includes what is on ours already.
    pub async fn open(&self, current: bool) {
        let clipboard = self.0.clone();
        soon(move || {
            let _turn = clipboard.turn();
            let number = clipboard.board.number()?;
            let mut state = clipboard.state();
            state.seen = (!current).then_some((number, None));
            state.offered = None;
            state.open = true;
            Ok(())
        })
        .await;
    }

    /// Nothing may be exchanged any more until it is opened again.
    pub fn close(&self) {
        let mut state = self.0.state();
        state.open = false;
        state.offered = None;
        // Whoever waits stops at once.
        state.waiting = None;
        state.stop();
    }

    /// Offers what was copied since the last time.
    pub async fn look(&self, how: Look) {
        let clipboard = self.0.clone();
        soon(move || clipboard.look(how)).await;
    }

    /// Something arrived from the other side.
    pub async fn receive(&self, message: Message) {
        let clipboard = self.0.clone();
        match message {
            Message::Offer {
                number,
                private,
                contents,
            } if clipboard.state().open => {
                soon(move || clipboard.promise(number, private, contents)).await;
            }
            Message::Offer { .. } => {}
            Message::Fetch { number } => {
                spawn_blocking(move || clipboard.answer(number));
            }
            Message::Text { number, text } => {
                let mut state = clipboard.state();
                if let Some((_, app)) = state.waiting.take_if(|(wanted, _)| *wanted == number) {
                    // It has given up only if this took too long.
                    let _ = app.send(text);
                }
            }
            Message::Get {
                transfer,
                number,
                what,
                credit,
            } => clipboard.give(transfer, number, what, credit),
            Message::More { transfer, credit } => {
                if let Some((sending, now)) = &clipboard.state().sending
                    && *sending == transfer
                {
                    now.raise(credit);
                }
            }
            Message::Stop { transfer } => {
                let mut state = clipboard.state();
                if let Some((_, credit)) = state.sending.take_if(|(it, _)| *it == transfer) {
                    credit.stop();
                }
            }
        }
    }

    /// A piece of something large arrived from the other side. Never waits.
    pub fn receive_bulk(&self, bulk: Bulk) {
        let (Bulk::Piece { transfer, .. } | Bulk::Done { transfer, .. }) = bulk;
        let mut state = self.0.state();
        if let Some(download) = &mut state.download
            // It may be on its way from before we stopped it.
            && download.transfer == transfer
            && let Some(pieces) = &mut download.pieces
            && !pieces.add(bulk)
        {
            warn!("the other Mac sends more than we asked for");
            download.pieces = None;
        }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.close();
        self.0.state().peer = None;
    }
}

/// Waits for the clipboard, but not if the main thread is busy. The work is then done later.
async fn soon(work: impl FnOnce() -> Result<()> + Send + 'static) {
    let work = spawn_blocking(|| {
        if let Err(e) = work() {
            warn!("the clipboard failed: {e:#}");
        }
    });
    if timeout(SOON, work).await.is_err() {
        debug!("the clipboard is busy");
    }
}
