//! What was copied on one Mac can be pasted on the other. Host and viewer run the same code. Copying only tells the other
//! side what there is, which then promises it to its own apps. It travels when one of them asks for it: text at once, and
//! pictures and files piece by piece, beside everything else.

mod files;
mod transfer;

use std::{
    collections::{HashMap, VecDeque},
    env, fs,
    io::{BufWriter, Read, Write},
    mem,
    path::{Path, PathBuf},
    process,
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use mac_sys::clipboard::{
    Clipboard as Board, Contents as Found, Found as Pasted, Over, Wanted, wait,
};
use mux::Refusals;
use proto::{Bulk, Clipboard as Message, Contents, Item, Large, Secret};
use rustix::process::{Pid, test_kill_process};
use tokio::{
    sync::{
        mpsc::{
            Receiver, Sender, UnboundedReceiver, UnboundedSender, channel, error::TrySendError,
            unbounded_channel,
        },
        watch,
    },
    task::spawn_blocking,
    time::{sleep, timeout},
};
use tracing::{debug, info, warn};

use crate::{
    files::Packed,
    transfer::{Credit, FIRST, Incoming, Outgoing, Pieces},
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
/// How often to look within [`TWICE`]. macOS does not tell. Whoever asks Universal Clipboard first makes everybody wait for the
/// other Mac, for up to 10 s, so we have to be faster than the app in which the user pastes. More often gains hardly anything,
/// because putting ours back takes a few milliseconds too.
const OFTEN: Duration = Duration::from_millis(10);
/// Longer than this it should not take until an app can paste what the other side has offered.
const LATE: Duration = Duration::from_millis(500);
/// Only on a macOS that does not tell otherwise what Universal Clipboard has brought: by then it usually knows what it is, and
/// asking no longer makes everybody wait.
pub const KNOWN: Duration = Duration::from_secs(2);
/// An app that pastes a picture or files waits for this long, a little less than macOS allows. After that they go on
/// arriving, and can be pasted once they are there.
const HOLD: Duration = Board::PATIENCE.saturating_sub(Duration::from_secs(5));
/// Files are asked for one after the other. If one was not there, the others are not either.
const TOGETHER: Duration = Duration::from_secs(1);
/// How long files stay after something else was copied. The app that has pasted them may still be reading.
const KEEP: Duration = Duration::from_secs(600);
/// What a password manager marks as private still reaches the other side this long after the user has left the window,
/// for a paste that was already on its way.
const GRACE: Duration = Duration::from_secs(5);
/// Largest picture in bytes.
const MAX_IMAGE: u64 = 256 << 20;
/// How a PNG file starts.
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";
/// How often to look whether something dragged has arrived.
const SOON_THERE: Duration = Duration::from_millis(5);
/// Pieces that wait for the network.
const WAITING: usize = 4;
/// What the folders for arriving files are called, before the number of the program and one of their own.
const FOLDER: &str = "porthole-paste-";

/// Never the same twice in a program.
fn unique() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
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
    /// This Mac's disk has no room for it.
    NoSpace,
    /// The other Mac's disk has no room for it.
    NoSpaceThere,
    /// Something else went wrong.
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
    /// Counts connections, and how often each was closed. Work that was waiting then is not done any more.
    era: u64,
    /// The clipboard's number when we last found something or were opened, and what there was, or `None` if it does not
    /// matter. It may still be marked as private later.
    seen: Option<(i64, Option<Found>)>,
    /// Its number after our own last change.
    own: Option<i64>,
    /// The last one that something from this Mac had, our own included.
    here: Option<i64>,
    /// The last one that Universal Clipboard had.
    elsewhere: Option<i64>,
    /// What we have promised last.
    promised: Option<Promised>,
    /// The number it has now.
    now: Option<Now>,
    /// The only contents that the other side may have.
    offered: Option<i64>,
    /// What the user drags here, for the other side.
    dragged: Option<(u64, Vec<PathBuf>)>,
    /// We are reading our clipboard for the other side.
    busy: bool,
    /// An app waits for this text.
    waiting: Option<(u64, mpsc::Sender<Secret>)>,
    /// What we send.
    sending: Option<(u64, Arc<Credit>)>,
    /// The transfer of files that the user has dropped on the other side, while it goes on.
    dropping: Option<u64>,
    /// The text that the other side asks for.
    asked: Newest<(u64, UnboundedSender<Message>)>,
    /// The picture or files that it asks for.
    wanted: Newest<Give>,
    /// What it may not have, if there was no room to tell it so.
    declined: Newest<Declined>,
    /// A thread keeps what was promised, see [`Clipboard::keep`].
    keeping: bool,
    /// How often it was told so, for each reason.
    refusals: HashMap<&'static str, Refusals>,
    /// What arrives or has arrived last.
    download: Option<Download>,
    /// The files from before that, which may still be in use.
    before: Option<Arc<Got>>,
    /// The user works in the other side's window, see [`Clipboard::in_use`].
    in_use: bool,
    /// When they last left it.
    left: Option<Instant>,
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

/// What the other side asks for. One thread at most does this, and only the newest waits for it, however often the other side asks:
/// it only waits for what it has asked for last.
struct Newest<T> {
    waits: Option<T>,
    /// There is a thread.
    busy: bool,
}

impl<T> Default for Newest<T> {
    fn default() -> Self {
        Self {
            waits: None,
            busy: false,
        }
    }
}

impl<T> Newest<T> {
    /// Returns whether it now needs a thread, see [`Clipboard::work_off`].
    fn add(&mut self, it: T) -> bool {
        self.waits = Some(it);
        !mem::replace(&mut self.busy, true)
    }

    /// The next one for the thread, which ends if there is none.
    fn next(&mut self) -> Option<T> {
        let next = self.waits.take();
        self.busy = next.is_some();
        next
    }
}

/// The answer to a [`Message::Get`] that gets nothing.
struct Declined {
    transfer: u64,
    to: Sender<Bulk>,
}

impl Declined {
    fn answer(&self) -> Bulk {
        Bulk::Done {
            transfer: self.transfer,
            whole: false,
        }
    }
}

/// The answer to a [`Message::Get`] that may get something.
struct Give {
    transfer: u64,
    number: u64,
    what: Large,
    credit: Arc<Credit>,
    /// The files, if they are [`Large::Dragged`].
    dragged: Option<Vec<PathBuf>>,
    /// Whether it may be something that a password manager marks as private.
    private: bool,
    to: Sender<Bulk>,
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
        #[expect(dead_code, reason = "removes the files")] Arc<Folder>,
    ),
}

/// Where something arrives.
enum Into {
    Image,
    /// A new folder for so many files and folders.
    New(usize),
    /// One that has something empty for each of them.
    Prepared(Arc<Folder>, usize),
}

/// What the user drags on the other side.
pub struct Dragged {
    number: u64,
    folder: Arc<Folder>,
    paths: Vec<PathBuf>,
}

impl Dragged {
    /// Where its files and folders are, empty until they have arrived.
    pub fn paths(&self) -> &[PathBuf] {
        &self.paths
    }
}

/// What the other side wants from here.
enum Ours {
    Image(Vec<u8>),
    Files(Vec<PathBuf>),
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
    /// Whether the other side may have what a password manager marks as private now: only while the user works in its
    /// window, or has only just left it. Otherwise whoever controls the other side could take it at any time.
    fn private_allowed(&self) -> bool {
        self.in_use || self.left.is_some_and(|left| left.elapsed() < GRACE)
    }

    /// Sends something to the other side, if it is there.
    fn tell(&self, message: Message) {
        if let Some(peer) = &self.peer {
            // Nobody listens only when the connection has just ended.
            let _ = peer.messages.send(message);
        }
    }

    /// Logs that the other side got nothing, but not each time that it asks.
    fn log_refusal(&mut self) {
        let reason = refusal(self);
        if let Some(times) = self.refusals.entry(reason).or_default().count() {
            warn!(times, "gave nothing: {reason}");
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
pub struct Connection(Arc<Clipboard>, Jobs);

impl Clipboard {
    /// Starts closed. The other side can have contents from password managers only if this one `shares_private`, and only
    /// while the user works in its window, see [`Clipboard::in_use`].
    pub fn new(board: Board, shares_private: bool) -> Arc<Self> {
        if let Err(e) = Folder::clean() {
            warn!("could not remove old files: {e:#}");
        }
        if let Some(why) = board.why_not() {
            warn!(
                "this macOS does not tell what Universal Clipboard brings, so pasting may give nothing for a while: {why:#}"
            );
        }
        Arc::new(Self {
            board,
            shares_private,
            turn: Mutex::default(),
            state: Mutex::default(),
            progress: watch::Sender::new(None),
        })
    }

    /// The user works in the other side's window, or no longer. Private contents reach the other side only while they
    /// do, so that it cannot take a password that was copied for something else.
    pub fn in_use(&self, yes: bool) {
        let mut state = self.state();
        if state.in_use && !yes {
            state.left = Some(Instant::now());
        }
        state.in_use = yes;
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
        state.era += 1;
        (Connection(self.clone(), Jobs::default()), messages, bulk)
    }

    fn state(&self) -> MutexGuard<'_, State> {
        // Every change is complete before anything can panic.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn turn(&self) -> MutexGuard<'_, ()> {
        self.turn.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn look(self: &Arc<Self>, offer: bool) -> Result<()> {
        let _turn = self.turn();
        if !self.state().open {
            return Ok(());
        }
        let number = self.board.number()?;
        let here = self.last_here(number);
        let (since, twice, own) = {
            let mut state = self.state();
            let now = state.now.filter(|now| now.number == number);
            let now = now.unwrap_or(Now {
                number,
                since: Instant::now(),
                elsewhere: false,
            });
            state.now = Some(now);
            if state.own == Some(number) {
                return Ok(());
            }
            // Without a function that tells: a number can come again when what Universal Clipboard has brought is gone.
            if now.elsewhere && !self.board.can_tell() {
                return Ok(());
            }
            if let Some((seen, found)) = state.seen
                && seen == number
                // Marks come late only for text.
                && found.is_none_or(|found| found.private || found.files > 0)
            {
                return Ok(());
            }
            let twice = state
                .promised
                .filter(|it| now.since.duration_since(it.since) < TWICE);
            (now.since, twice, state.own)
        };
        if here.is_some_and(|here| here != number) {
            // Not over something that the user has copied since the offer.
            return self.brought(number, twice.filter(|_| here == own));
        }
        if here.is_none() && twice.is_some() && since.elapsed() < KNOWN {
            return Ok(());
        }
        if !offer && twice.is_none() {
            return Ok(());
        }
        // Looks again next time if there is nothing, because it may still be on its way.
        let Some(found) = self.board.contents(number)? else {
            return Ok(());
        };
        if found.elsewhere {
            return self.brought(number, twice);
        }
        let mut state = self.state();
        // The user has copied something themself.
        state.promised = None;
        if !offer {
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

    /// The number of the last that was copied on this Mac, or `None` if macOS does not tell. Does not ask what it is: for
    /// something from Universal Clipboard, macOS would first ask the other device.
    fn last_here(&self, number: i64) -> Option<i64> {
        let (known, elsewhere) = {
            let state = self.state();
            (state.here, state.elsewhere)
        };
        if known == Some(number) {
            return known;
        }
        // Not while we hold the state, which an app that pastes needs on the main thread.
        let here = self.board.last_here(number, known, elsewhere);
        let mut state = self.state();
        state.here = here;
        if here.is_some_and(|here| here != number) {
            state.elsewhere = Some(number);
        } else if elsewhere == Some(number) {
            // Numbers come again when what Universal Clipboard had is gone.
            state.elsewhere = None;
        }
        here
    }

    /// Universal Clipboard has brought what has `number`, `twice` if it is probably what the other side has offered already.
    fn brought(self: &Arc<Self>, number: i64, twice: Option<Promised>) -> Result<()> {
        if let Some(promised) = twice {
            debug!("Universal Clipboard has brought it too");
            let (here, era) = {
                let state = self.state();
                (state.here, state.era)
            };
            return self.fulfil(era, promised, Some(Over { number, here }));
        }
        // Not offered. It may be the other side's own, which would then replace itself and be gone.
        if let Some(now) = &mut self.state().now {
            now.elsewhere = true;
        }
        Ok(())
    }

    /// `era` is the one in which it was offered.
    fn promise(
        self: &Arc<Self>,
        era: u64,
        (number, private, contents): (u64, bool, Contents),
    ) -> Result<()> {
        let promise = unique();
        {
            let _turn = self.turn();
            let promised = Promised {
                promise,
                number,
                private,
                contents,
                since: Instant::now(),
            };
            self.fulfil(era, promised, None)?;
        }
        // One thread at a time, or many offers in a row would each have one.
        if !mem::replace(&mut self.state().keeping, true) {
            let clipboard = self.clone();
            thread::spawn(move || clipboard.keep());
        }
        Ok(())
    }

    /// Keeps the newest promise from being replaced by the same from Universal Clipboard, until that cannot come any more.
    fn keep(self: &Arc<Self>) {
        // Otherwise looking holds up the main thread.
        let pause = if self.board.can_tell() { OFTEN } else { POLL };
        loop {
            thread::sleep(pause);
            {
                let mut state = self.state();
                let current = |it: Promised| it.since.elapsed() < TWICE;
                if !state.open || !state.promised.is_some_and(current) {
                    state.keeping = false;
                    return;
                }
            }
            let started = Instant::now();
            if let Err(e) = self.look(false) {
                self.state().keeping = false;
                warn!("the clipboard failed: {e:#}");
                return;
            }
            let took = started.elapsed();
            if took > LATE {
                warn!(
                    ?took,
                    "macOS's clipboard did not answer. If Universal Clipboard has just brought something, pasting gave nothing until now"
                );
            }
        }
    }

    /// Promises it to the apps on this Mac, for the first time or once more, `over` what Universal Clipboard has brought.
    fn fulfil(self: &Arc<Self>, era: u64, promised: Promised, over: Option<Over>) -> Result<()> {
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
        // The connection may have closed while the main thread was busy, and then nobody could ever paste it.
        let is_open = {
            let clipboard = self.clone();
            move || {
                let state = clipboard.state();
                state.open && state.era == era
            }
        };
        let own = self
            .board
            .promise(offered, over, is_open, move |wanted| match wanted {
                Wanted::Text => clipboard
                    .fetch(number)
                    .map(|text| Pasted::Text(text.into())),
                Wanted::Image => {
                    let got = clipboard.get(promise, number, Large::Image, Into::Image)?;
                    match &*got {
                        Got::Image(png) => Some(Pasted::Image(png.clone())),
                        Got::Files(..) => None,
                    }
                }
                Wanted::File(file) => {
                    let into = Into::New(offered.files);
                    let got = clipboard.get(promise, number, Large::Files, into)?;
                    match &*got {
                        Got::Files(paths, _) => paths.get(file).cloned().map(Pasted::File),
                        Got::Image(_) => None,
                    }
                }
            })?;
        let Some(own) = own else {
            // The next look tells what it is.
            return Ok(());
        };
        let mut state = self.state();
        state.own = Some(own);
        state.here = Some(own);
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
        into: Into,
    ) -> Option<Arc<Got>> {
        self.begin(promise, number, what, into)?;
        let started = Instant::now();
        let waited = wait(|| started.elapsed() > HOLD || self.is_over(promise, what));
        self.collect(promise, what, waited)
    }

    /// Begins to wait for something from the other side, and asks for it if nobody has.
    fn begin(self: &Arc<Self>, promise: u64, number: u64, what: Large, into: Into) -> Option<()> {
        let mut state = self.state();
        let mut start = true;
        if let Some(download) = state.download(promise, what) {
            if download.refused.is_some_and(|it| it.elapsed() < TOGETHER) {
                return None;
            }
            start = matches!(download.ended, Some((_, None)));
        }
        if start {
            self.start(&mut state, promise, number, what, into)?;
        }
        state.download(promise, what)?.waiting += 1;
        Some(())
    }

    fn is_over(&self, promise: u64, what: Large) -> bool {
        let mut state = self.state();
        let download = state.download(promise, what);
        download.is_none_or(|it| it.ended.is_some())
    }

    /// Ends what [`Clipboard::begin`] began.
    fn collect(&self, promise: u64, what: Large, waited: Result<()>) -> Option<Arc<Got>> {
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
        into: Into,
    ) -> Option<()> {
        if !state.open {
            return None;
        }
        let transfer = unique();
        let get = Message::Get {
            transfer,
            number,
            what,
            credit: FIRST,
        };
        state.peer.as_ref()?.messages.send(get).ok()?;
        let (send, pieces) = mpsc::channel();
        let before = state.download.replace(Download {
            transfer,
            promise,
            what,
            pieces: Some(Pieces {
                send,
                left: FIRST,
                credit: FIRST,
                ended: false,
            }),
            waiting: 0,
            refused: None,
            ended: None,
        });
        if let Some((_, Some(got))) = before.and_then(|it| it.ended) {
            state.before = Some(got);
        }
        let clipboard = self.clone();
        thread::spawn(move || clipboard.arrive(transfer, into, pieces));
        Some(())
    }

    /// Receives a picture or files, on a thread of its own.
    fn arrive(&self, transfer: u64, into: Into, pieces: mpsc::Receiver<Bulk>) {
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
        let mut from = Incoming::new(pieces, more);
        let mut unpack = |folder: Arc<Folder>, files, prepared| {
            let known = |bytes| total.store(bytes, Ordering::Relaxed);
            let paths = files::unpack(&mut from, &folder.0, files, prepared, known)?;
            // The other side may only then say that something was wrong.
            ensure!(from.read(&mut [0])? == 0, "more than was announced");
            Ok(Got::Files(paths, folder))
        };
        let result = match into {
            Into::New(files) => {
                Folder::new(transfer).and_then(|folder| unpack(Arc::new(folder), files, false))
            }
            Into::Prepared(folder, files) => unpack(folder, files, true),
            Into::Image => read_image(&mut from).map(Got::Image),
        };
        let mut state = self.state();
        let Some(download) = &mut state.download else {
            return;
        };
        if download.transfer != transfer {
            return;
        }
        let (what, stopped) = (download.what, download.pieces.take().is_none());
        let got = result.map(Arc::new).map_err(|e| {
            warn!("could not paste: {e:#}");
            if files::is_full(&e) {
                Progress::NoSpace
            } else {
                Progress::Failed
            }
        });
        let failure = got.as_ref().err().copied();
        download.ended = Some((Instant::now(), got.ok()));
        match failure {
            Some(Progress::NoSpace) => state.tell(Message::Full { transfer }),
            Some(_) => state.tell(Message::Stop { transfer }),
            None => {}
        }
        // Whoever drops something waits for as long as it takes.
        let gave_up = what != Large::Dragged && started.elapsed() > HOLD;
        self.finish(gave_up, failure, stopped);
    }

    /// Tells the user how it went.
    fn finish(&self, gave_up: bool, failure: Option<Progress>, stopped: bool) {
        self.progress.send_replace(match () {
            () if stopped => None,
            () if failure.is_some() => failure,
            () if gave_up => Some(Progress::Ready),
            () => None,
        });
    }

    /// Does `work` on a thread for everything that waits in `of`.
    fn work_off<T: 'static>(
        self: &Arc<Self>,
        of: fn(&mut State) -> &mut Newest<T>,
        work: fn(&Arc<Self>, T),
    ) {
        let clipboard = self.clone();
        thread::spawn(move || {
            loop {
                // The state is free again before the work.
                let next = of(&mut clipboard.state()).next();
                let Some(it) = next else {
                    return;
                };
                work(&clipboard, it);
            }
        });
    }

    /// An app on the other side wants a picture or files.
    fn give(self: &Arc<Self>, transfer: u64, number: u64, what: Large, credit: u64) {
        let credit = Credit::new(credit);
        let mut state = self.state();
        let private = self.shares_private && state.private_allowed();
        let Some(peer) = state.peer.clone() else {
            return;
        };
        let dragged = if what == Large::Dragged {
            let dragged = state.dragged.clone().filter(|(it, _)| *it == number);
            let dragged = dragged.filter(|_| state.open).map(|(_, paths)| paths);
            if dragged.is_none() {
                return self.decline(&mut state, transfer, peer.bulk);
            }
            dragged
        } else {
            let offered = state.offered == Some(number.cast_signed());
            let allowed = state.open && !state.busy && offered;
            if !allowed {
                state.log_refusal();
                return self.decline(&mut state, transfer, peer.bulk);
            }
            None
        };
        // Only now, so that asking for what they may not have stops nothing.
        if let Some((_, before)) = state.sending.replace((transfer, credit.clone())) {
            before.stop();
        }
        // The one before may still have waited, and is then forgotten.
        state.dropping = dragged.is_some().then_some(transfer);
        let give = Give {
            transfer,
            number,
            what,
            credit,
            dragged,
            private,
            to: peer.bulk,
        };
        if state.wanted.add(give) {
            self.work_off(|state| &mut state.wanted, Self::hand_over);
        }
    }

    /// Sends what an app on the other side wants, once the one before has ended.
    fn hand_over(self: &Arc<Self>, give: Give) {
        let Give {
            transfer,
            number,
            what,
            credit,
            dragged,
            private,
            to,
        } = give;
        // It may have been stopped while it waited.
        let whole = !credit.is_stopped() && {
            let ours = match dragged {
                Some(paths) => Ok(Ours::Files(paths)),
                None => self.read(number.cast_signed(), what, private),
            };
            self.send(transfer, what, ours, &credit, &to)
        };
        // Nobody listens only when the connection has just ended.
        let _ = to.blocking_send(Bulk::Done { transfer, whole });
        self.state().dropping.take_if(|it| *it == transfer);
    }

    /// Tells the other side that it gets nothing. If there is no room for that now, a thread waits for some.
    fn decline(self: &Arc<Self>, state: &mut State, transfer: u64, to: Sender<Bulk>) {
        let declined = Declined { transfer, to };
        // Nobody listens only when the connection has just ended.
        let Err(TrySendError::Full(_)) = declined.to.try_send(declined.answer()) else {
            return;
        };
        if state.declined.add(declined) {
            self.work_off(
                |state| &mut state.declined,
                |_, declined| {
                    let _ = declined.to.blocking_send(declined.answer());
                },
            );
        }
    }

    /// Reads our clipboard for the other side, including what is `private`. macOS may first ask the user.
    fn read(&self, number: i64, what: Large, private: bool) -> Result<Ours> {
        // Text may still be read at the same time, which does no harm.
        self.state().busy = true;
        let ours = if what == Large::Image {
            let image = self.board.image(number, private);
            image.map(|it| it.map(Ours::Image))
        } else {
            let files = self.board.files(number, private);
            files.map(|it| it.map(Ours::Files))
        };
        self.state().busy = false;
        Ok(ours??)
    }

    /// Returns whether all of it was sent.
    fn send(
        &self,
        transfer: u64,
        what: Large,
        ours: Result<Ours>,
        credit: &Arc<Credit>,
        peer: &Sender<Bulk>,
    ) -> bool {
        let started = Instant::now();
        let result = ours.and_then(|ours| {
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
        let gave_up = what != Large::Dragged && started.elapsed() > HOLD;
        if stopped && credit.is_full() {
            self.finish(gave_up, Some(Progress::NoSpaceThere), false);
        } else {
            let failure = result.as_ref().err().map(|_| Progress::Failed);
            self.finish(gave_up, failure, stopped);
        }
        result.is_ok()
    }

    /// Asks the other side for its text. Runs on the main thread, for an app that pastes.
    fn fetch(&self, number: u64) -> Option<Secret> {
        let (send, text) = mpsc::channel();
        {
            let mut state = self.state();
            let asked = state.open
                && state.peer.as_ref().is_some_and(|peer| {
                    let fetch = Message::Fetch { number };
                    peer.messages.send(fetch).is_ok()
                });
            if !asked {
                warn!("could not paste: the other Mac is not connected, or nobody is logged in");
                return None;
            }
            state.waiting = Some((number, send));
        }
        match text.recv_timeout(PATIENCE) {
            Ok(text) if text.expose().is_empty() => {
                warn!("could not paste: the other Mac gives nothing, and its log says why");
                None
            }
            Ok(text) => Some(text),
            Err(e) => {
                warn!("could not paste: {e}");
                None
            }
        }
    }

    /// Fetches what was dragged on the other side and dropped here, for an app that waits for one `file` of so many. `take`
    /// may move it away. Not for the main thread.
    pub fn fetch_dragged(
        self: &Arc<Self>,
        number: u64,
        files: usize,
        file: usize,
        take: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<()> {
        let what = Large::Dragged;
        let begun = self.begin(number, number, what, Into::New(files));
        begun.context("it cannot be fetched any more")?;
        while !self.is_over(number, what) {
            thread::sleep(SOON_THERE);
        }
        let got = self.collect(number, what, Ok(()));
        match got.as_deref() {
            Some(Got::Files(paths, _)) => take(paths.get(file).context("no such file")?),
            _ => bail!("it did not arrive"),
        }
    }

    /// An app on the other side wants text.
    fn ask(self: &Arc<Self>, number: u64) {
        let mut state = self.state();
        let Some(peer) = &state.peer else {
            return;
        };
        let asked = (number, peer.messages.clone());
        if state.asked.add(asked) {
            self.work_off(|state| &mut state.asked, Self::answer);
        }
    }

    /// Finds the text for an app on the other side.
    fn answer(self: &Arc<Self>, (number, to): (u64, UnboundedSender<Message>)) {
        let private = {
            let mut state = self.state();
            let allowed = state.open && !state.busy;
            let offered = state.offered == Some(number.cast_signed());
            if !allowed || !offered {
                state.log_refusal();
                // Nobody listens only when the connection has just ended.
                let _ = to.send(Message::Text {
                    number,
                    text: Secret::default(),
                });
                return;
            }
            state.busy = true;
            self.shares_private && state.private_allowed()
        };
        let found = self.board.text(number.cast_signed(), private);
        let mut state = self.state();
        state.busy = false;
        // Reading may have taken long, because macOS asked the user.
        let text = found.and_then(|text| {
            ensure!(state.open, "{}", refusal(&state));
            check(text?.into())
        });
        let text = text.unwrap_or_else(|e| {
            warn!("could not copy: {e:#}");
            Secret::default()
        });
        let _ = to.send(Message::Text { number, text });
    }
}

/// The name and kind of each file and folder.
fn items(paths: &[PathBuf]) -> Result<Vec<Item>> {
    let item = |path: &PathBuf| {
        let name = path.file_name().context("a disk cannot be dragged")?;
        let name = name.to_str().context("a name that is not text")?;
        let folder = fs::metadata(path).with_context(|| mux::quoted(path.display()))?;
        Ok(Item::new(name.to_owned(), folder.is_dir())?)
    };
    paths.iter().map(item).collect()
}

fn read_image(from: &mut impl Read) -> Result<Vec<u8>> {
    let mut png = Vec::new();
    from.take(MAX_IMAGE + 1).read_to_end(&mut png)?;
    ensure!(png.len() as u64 <= MAX_IMAGE, "the picture is too large");
    ensure!(png.starts_with(PNG), "not a picture");
    Ok(png)
}

/// Why the other side may not have what it asks for.
fn refusal(state: &State) -> &'static str {
    match () {
        () if !state.open => "nobody is logged in, or the clipboard is switched off",
        () if state.busy => "something is being read already",
        () => "it is not on offer any more",
    }
}

fn check(text: Secret) -> Result<Secret> {
    let (length, limit) = (text.expose().len(), Message::MAX_TEXT);
    ensure!(
        length <= limit,
        "{length} bytes of text are too much to paste on the other Mac, at most {limit}"
    );
    Ok(text)
}

impl Connection {
    /// Does `work` later, after what waits already, unless the connection is closed first.
    fn later(&self, kind: Kind, work: impl FnOnce(&Arc<Clipboard>) -> Result<()> + Send + 'static) {
        let (clipboard, era) = (self.0.clone(), self.0.state().era);
        self.1.add(kind, move || {
            if clipboard.state().era == era {
                work(&clipboard)
            } else {
                Ok(())
            }
        });
    }

    /// Whether everything from before is done. The clipboard is then as it should be, and what was to be sent waits in the
    /// channel.
    pub fn is_settled(&self) -> bool {
        *self.1.waiting.borrow() == 0
    }

    /// Waits for that, but not long. Only what may paste has to: it comes after what was copied before it.
    pub async fn settled(&self) {
        let mut waiting = self.1.waiting.subscribe();
        let done = waiting.wait_for(|waiting| *waiting == 0);
        if timeout(SOON, done).await.is_err() {
            debug!("the clipboard is busy");
        }
    }

    /// From now on both sides may use each other's clipboard. With `current`, that includes what is on ours already.
    pub fn open(&self, current: bool) {
        let era = self.0.state().era;
        self.later(Kind::Other, move |clipboard| {
            let _turn = clipboard.turn();
            let number = clipboard.board.number()?;
            let mut state = clipboard.state();
            // Closed while this waited. Nobody would close it again.
            if state.era != era {
                return Ok(());
            }
            state.seen = (!current).then_some((number, None));
            state.offered = None;
            state.open = true;
            Ok(())
        });
    }

    /// The user drags `paths` here. They can be dropped on the other side until something else is dragged. Returns whether the
    /// other side knows. If nobody waits for that any more, it never does.
    pub async fn drag(&self, paths: Vec<PathBuf>) -> bool {
        if !self.0.state().open {
            return false;
        }
        // Looking at the files can take long on a slow disk.
        let work = spawn_blocking(move || {
            let count = paths.len();
            ensure!(
                (1..=Contents::MAX_FILES.into()).contains(&count),
                "{count} files cannot be dragged to the other Mac"
            );
            Ok((items(&paths)?, paths))
        });
        let (items, paths) = match work.await.map_err(anyhow::Error::from).flatten() {
            Ok(found) => found,
            Err(e) => {
                warn!("could not drag: {e:#}");
                return false;
            }
        };
        let mut state = self.0.state();
        if !state.open {
            return false;
        }
        let number = unique();
        state.dragged = Some((number, paths));
        state.tell(Message::Drag { number, items });
        true
    }

    /// What is dragged has left the window, in either direction.
    pub fn end_drag(&self) {
        self.0.state().tell(Message::DragEnd);
    }

    /// Whether files that were dropped on the other side are still on their way there. Its mouse waits for them.
    pub fn is_dropping(&self) -> bool {
        self.0.state().dropping.is_some()
    }

    /// Prepares for files that the user drags on the other side, with something empty for each of them.
    pub fn receive_drag(&self, number: u64, items: &[Item]) -> Result<Dragged> {
        ensure!(self.0.state().open, "not while nobody is logged in");
        let folder = Folder::new(unique())?;
        let paths = files::prepare(&folder.0, items)?;
        Ok(Dragged {
            number,
            folder: Arc::new(folder),
            paths,
        })
    }

    /// Fetches what was dropped. Returns whether all of it is there.
    pub async fn fetch(&self, dragged: &Dragged) -> bool {
        let (number, what) = (dragged.number, Large::Dragged);
        let into = Into::Prepared(dragged.folder.clone(), dragged.paths.len());
        if self.0.begin(number, number, what, into).is_none() {
            return false;
        }
        while !self.0.is_over(number, what) {
            sleep(SOON_THERE).await;
        }
        let got = self.0.collect(number, what, Ok(()));
        matches!(got.as_deref(), Some(Got::Files(paths, _)) if *paths == dragged.paths)
    }

    /// Lets [`Connection::fetch`] end now.
    pub fn stop_fetching(&self, dragged: &Dragged) {
        let mut state = self.0.state();
        if let Some(download) = state.download(dragged.number, Large::Dragged)
            && download.pieces.take().is_some()
        {
            let transfer = download.transfer;
            state.tell(Message::Stop { transfer });
        }
    }

    /// Nothing may be exchanged any more until it is opened again.
    pub fn close(&self) {
        let mut state = self.0.state();
        state.open = false;
        state.era += 1;
        state.offered = None;
        state.dragged = None;
        // Whoever waits stops at once.
        state.waiting = None;
        state.stop();
    }

    /// Offers what was copied since the last time.
    pub fn look(&self) {
        self.later(Kind::Other, |clipboard| clipboard.look(true));
    }

    /// For looking again and again. Without `offer`, it only notes whether something was copied, which is offered at the next look
    /// with it. Does nothing while something else waits, or this would pile up.
    pub fn poll(&self, offer: bool) {
        if self.is_settled() {
            self.later(Kind::Other, move |clipboard| clipboard.look(offer));
        }
    }

    /// Something arrived from the other side. Never waits.
    pub fn receive(&self, message: Message) {
        let clipboard = self.0.clone();
        match message {
            Message::Offer {
                number,
                private,
                contents,
            } => {
                let era = clipboard.state().era;
                self.later(Kind::Offer, move |clipboard| {
                    if !clipboard.state().open {
                        return Ok(());
                    }
                    clipboard.promise(era, (number, private, contents))
                });
            }
            Message::Fetch { number } => clipboard.ask(number),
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
            // Not about the clipboard, see `receive_drag`.
            Message::Drag { .. } | Message::DragEnd => {}
            Message::More { transfer, credit } => {
                if let Some((sending, now)) = &clipboard.state().sending
                    && *sending == transfer
                {
                    now.raise(credit);
                }
            }
            Message::Full { transfer } => {
                let mut state = clipboard.state();
                if let Some((_, credit)) = state.sending.take_if(|(it, _)| *it == transfer) {
                    credit.stop_full();
                    // Everything may have been sent already. Otherwise `send` says it again when it ends.
                    clipboard
                        .progress
                        .send_replace(Some(Progress::NoSpaceThere));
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

type Job = Box<dyn FnOnce() -> Result<()> + Send>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Something that the other side has copied. A newer one takes the place of one that still waits, so that it cannot make them pile up.
    Offer,
    Other,
}

/// The jobs that wait.
#[derive(Default)]
struct Queue {
    jobs: Mutex<Waiting>,
    changed: Condvar,
}

#[derive(Default)]
struct Waiting {
    jobs: VecDeque<(Kind, Job)>,
    /// Nobody does them any more.
    ended: bool,
}

impl Queue {
    fn lock(&self) -> MutexGuard<'_, Waiting> {
        // Every change is complete before anything can panic.
        self.jobs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits for the next job. `None` at the end.
    fn next(&self) -> Option<Job> {
        let idle = |waiting: &mut Waiting| waiting.jobs.is_empty() && !waiting.ended;
        let waiting = self.changed.wait_while(self.lock(), idle);
        let mut waiting = waiting.unwrap_or_else(PoisonError::into_inner);
        if waiting.ended {
            return None;
        }
        waiting.jobs.pop_front().map(|(_, job)| job)
    }

    fn end(&self) {
        let mut waiting = self.lock();
        waiting.ended = true;
        waiting.jobs.clear();
        self.changed.notify_one();
    }
}

/// Work on the clipboard, one after the other on a thread of its own, because each may have to wait for the main thread.
struct Jobs {
    queue: Arc<Queue>,
    /// How many are not done yet.
    waiting: watch::Sender<usize>,
}

impl Default for Jobs {
    fn default() -> Self {
        /// Also if a job panics, which the log then has.
        struct Ends(Arc<Queue>, watch::Sender<usize>);
        impl Drop for Ends {
            fn drop(&mut self) {
                self.0.end();
                self.1.send_replace(0);
            }
        }
        let queue = Arc::<Queue>::default();
        let waiting = watch::Sender::new(0);
        let ends = Ends(queue.clone(), waiting.clone());
        // Until the connection is gone.
        thread::spawn(move || {
            let Ends(queue, waiting) = &ends;
            while let Some(job) = queue.next() {
                if let Err(e) = job() {
                    warn!("the clipboard failed: {e:#}");
                }
                waiting.send_modify(|waiting| *waiting -= 1);
            }
        });
        Self { queue, waiting }
    }
}

impl Jobs {
    fn add(&self, kind: Kind, job: impl FnOnce() -> Result<()> + Send + 'static) {
        let mut queue = self.queue.lock();
        if queue.ended {
            return;
        }
        let old = (kind == Kind::Offer)
            .then(|| queue.jobs.iter().position(|(it, _)| *it == Kind::Offer))
            .flatten();
        if let Some(old) = old {
            queue.jobs.remove(old);
        } else {
            self.waiting.send_modify(|waiting| *waiting += 1);
        }
        // Last, because what waits already was asked for before it.
        queue.jobs.push_back((kind, Box::new(job)));
        self.queue.changed.notify_one();
    }
}

impl Drop for Jobs {
    fn drop(&mut self) {
        self.queue.end();
    }
}

/// Knows what may paste, or use the clipboard in another way: a key while Command or Control is held.
#[derive(Debug, Default)]
pub struct Shortcuts(Vec<u16>);

impl Shortcuts {
    /// Both keys for Command and both for Control.
    const HOLDS: [u16; 4] = [54, 55, 59, 62];

    /// A key goes up or down. Returns whether that may paste.
    pub fn key(&mut self, code: u16, down: bool) -> bool {
        if Self::HOLDS.contains(&code) {
            self.0.retain(|held| *held != code);
            if down {
                self.0.push(code);
            }
            return false;
        }
        down && !self.0.is_empty()
    }

    /// Nothing is held any more.
    pub fn release(&mut self) {
        self.0.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_shortcuts_may_paste() {
        const V: u16 = 9;
        const SHIFT: u16 = 56;
        let mut shortcuts = Shortcuts::default();
        assert!(!shortcuts.key(V, true));
        assert!(!shortcuts.key(SHIFT, true));
        assert!(!shortcuts.key(V, true));
        for hold in Shortcuts::HOLDS {
            assert!(!shortcuts.key(hold, true));
            assert!(shortcuts.key(V, true));
            assert!(!shortcuts.key(V, false));
            assert!(!shortcuts.key(hold, false));
            assert!(!shortcuts.key(V, true));
        }
        shortcuts.key(55, true);
        shortcuts.release();
        assert!(!shortcuts.key(V, true));
    }

    /// A new offer waits behind everything that was there before it, such as opening the clipboard.
    #[test]
    fn only_the_newest_offer_waits() {
        let jobs = Jobs::default();
        let (hold, held) = mpsc::channel::<()>();
        let (send, done) = mpsc::channel();
        // Taken at once, or nothing would wait.
        let (begin, begun) = mpsc::channel();
        jobs.add(Kind::Other, move || {
            begin.send(())?;
            Ok(held.recv()?)
        });
        begun.recv().unwrap();
        let add = |kind, name: &'static str| {
            let send = send.clone();
            jobs.add(kind, move || Ok(send.send(name)?));
        };
        add(Kind::Offer, "an old offer");
        add(Kind::Other, "one");
        for _ in 0..1000 {
            add(Kind::Offer, "an old offer");
        }
        add(Kind::Other, "two");
        add(Kind::Offer, "the last offer");
        assert_eq!(*jobs.waiting.borrow(), 4);
        assert_eq!(jobs.queue.lock().jobs.len(), 3);
        hold.send(()).unwrap();
        let next = || done.recv_timeout(PATIENCE).unwrap();
        assert_eq!([next(), next(), next()], ["one", "two", "the last offer"]);
    }

    /// Otherwise they would pile up, and each paste would wait for them.
    #[test]
    fn nothing_waits_after_a_crash() {
        let jobs = Jobs::default();
        jobs.add(Kind::Other, || panic!("on purpose"));
        let started = Instant::now();
        while !jobs.queue.lock().ended || *jobs.waiting.borrow() > 0 {
            assert!(started.elapsed() < PATIENCE);
            thread::sleep(SOON_THERE);
        }
        jobs.add(Kind::Other, || Ok(()));
        assert_eq!(*jobs.waiting.borrow(), 0);
        assert!(jobs.queue.lock().jobs.is_empty());
    }

    #[test]
    fn private_contents_only_while_the_window_is_in_use() {
        let mut state = State::default();
        assert!(!state.private_allowed(), "before the user came");
        state.in_use = true;
        assert!(state.private_allowed());
        state.in_use = false;
        state.left = Some(Instant::now());
        assert!(state.private_allowed(), "a paste may be on its way");
        state.left = Instant::now().checked_sub(GRACE);
        assert!(!state.private_allowed(), "the user has gone");
    }
}
