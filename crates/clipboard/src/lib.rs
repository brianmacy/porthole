//! Text that was copied on one Mac can be pasted on the other. Host and viewer run the same code. Copying only tells the
//! other side that there is text, which then promises it to its own apps. The text travels when one of them asks for it.

use std::{
    sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc},
    time::Duration,
};

use anyhow::{Result, ensure};
use mac_sys::clipboard::Clipboard as Board;
use proto::Clipboard as Message;
use tokio::{
    sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel},
    task::spawn_blocking,
    time::timeout,
};
use tracing::{debug, warn};

/// How often to look for new text. macOS does not tell.
pub const POLL: Duration = Duration::from_millis(250);

/// The app that pastes hangs while it waits for the text.
const PATIENCE: Duration = Duration::from_secs(5);
/// The main thread can be busy for long, when macOS asks the user whether we may read the clipboard. They need their mouse
/// to answer, so nothing may wait for that.
const SOON: Duration = Duration::from_millis(250);

/// This Mac's clipboard. It outlives connections, because a promise does too.
pub struct Clipboard {
    board: Board,
    /// Whether the other side may have text that a password manager has marked as private.
    shares_private: bool,
    /// Held while the clipboard is looked at or changed, but never on the main thread.
    turn: Mutex<()>,
    /// Never held while waiting for the main thread.
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// Messages for the other side, while there is one.
    peer: Option<UnboundedSender<Message>>,
    /// Whether the other side may know about our clipboard and change it.
    open: bool,
    /// The clipboard's number when we last found something or were opened, and whether we are done with it. Otherwise it
    /// may still be marked as private.
    seen: Option<(i64, bool)>,
    /// Its number after our own last change.
    own: Option<i64>,
    /// The only text that the other side may have.
    offered: Option<i64>,
    /// We are finding the text for the other side.
    busy: bool,
    /// An app waits for this text.
    waiting: Option<(u64, mpsc::Sender<String>)>,
}

/// The clipboard during one connection.
pub struct Connection(Arc<Clipboard>);

impl Clipboard {
    /// Starts closed. The other side can have text from password managers only if this one `shares_private`.
    pub fn new(board: Board, shares_private: bool) -> Arc<Self> {
        Arc::new(Self {
            board,
            shares_private,
            turn: Mutex::default(),
            state: Mutex::default(),
        })
    }

    /// A new connection, closed at first, and what to send on it. The one before must have ended.
    pub fn connect(self: &Arc<Self>) -> (Connection, UnboundedReceiver<Message>) {
        let (send, messages) = unbounded_channel();
        let mut state = self.state();
        state.peer = Some(send);
        state.open = false;
        (Connection(self.clone()), messages)
    }

    fn state(&self) -> MutexGuard<'_, State> {
        // Every change is complete before anything can panic.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn turn(&self) -> MutexGuard<'_, ()> {
        self.turn.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn look(&self) -> Result<()> {
        let _turn = self.turn();
        if !self.state().open {
            return Ok(());
        }
        let number = self.board.number()?;
        {
            let state = self.state();
            if state.own == Some(number) || state.seen == Some((number, true)) {
                return Ok(());
            }
        }
        // Looks again next time if there is none, because it may still be on its way.
        let Some(private) = self.board.privacy()? else {
            return Ok(());
        };
        let mut state = self.state();
        // Offered again if the mark came late, so that the other side marks it too.
        if state.seen == Some((number, private)) {
            return Ok(());
        }
        state.seen = Some((number, private));
        state.offered = (self.shares_private || !private).then_some(number);
        if let (Some(peer), Some(number)) = (&state.peer, state.offered) {
            let number = number.cast_unsigned();
            // Nobody listens only when the connection has just ended.
            let _ = peer.send(Message::Offer { number, private });
        }
        Ok(())
    }

    fn promise(self: &Arc<Self>, number: u64, private: bool) -> Result<()> {
        let _turn = self.turn();
        let clipboard = self.clone();
        let own = self
            .board
            .promise(private, move || clipboard.fetch(number))?;
        self.state().own = Some(own);
        Ok(())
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
            state.peer.as_ref()?.send(Message::Fetch { number }).ok()?;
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
                let _ = peer.send(Message::Text {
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
        let _ = peer.send(Message::Text { number, text });
    }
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
            state.seen = (!current).then_some((number, true));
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
    }

    /// Offers what was copied since the last time.
    pub async fn look(&self) {
        let clipboard = self.0.clone();
        soon(move || clipboard.look()).await;
    }

    /// Something arrived from the other side.
    pub async fn receive(&self, message: Message) {
        let clipboard = self.0.clone();
        match message {
            Message::Offer { number, private } if clipboard.state().open => {
                soon(move || clipboard.promise(number, private)).await;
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
