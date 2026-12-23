//! The hands of the viewer's user on this Mac: they type, click, and carry files between the Macs. See ADR 0013.

use std::{cell::Cell, convert::Infallible, pin::pin, sync::Arc, time::Duration};

use anyhow::{Context, Result};
use clipboard::{Connection, Dragged};
use mac_sys::{
    clipboard::Clipboard as Board,
    drag::Carrier,
    session::{self, State},
};
use proto::{Input, Item};
use tokio::{
    sync::{mpsc::Receiver, watch},
    task::spawn_blocking,
    time::{Instant, sleep, timeout},
};
use tracing::{info, warn};

use crate::{input::Player, seat::Seat};

/// The left mouse button, which drags.
const LEFT: u8 = 0;
const ESCAPE: u16 = 53;
/// How often to look whether the user has begun to drag files.
const LOOK: Duration = Duration::from_millis(50);
/// The main thread can be busy for long, when macOS asks the user something. They need their mouse to answer.
const SOON: Duration = Duration::from_secs(1);
/// How often to look whether macOS has done something.
const STEP: Duration = Duration::from_millis(5);
/// An app that is dragged over needs a moment before it takes a drop.
const SETTLE: Duration = Duration::from_millis(100);
/// Folders open when something hovers over them for longer, and then it would be dropped somewhere else.
const HOVER: Duration = Duration::from_millis(300);

/// Whether what the viewer's user does may reach this Mac. Nothing does once the screen has gone to another user, such as
/// somebody who logs in at the Mac itself while the viewer's user is at the login page. While the desktop is hidden, only the
/// lock screen gets it. Once the screen has been anything but locked, by somebody at the Mac itself or by the viewer's user,
/// nothing more reaches it until the agent knows that it was the viewer's user, who then sees the desktop. The agent looks just
/// before each input, so that none that waited reaches it either. See ADR 0002.
pub struct Gate<'a> {
    /// Whose screen it is.
    seat: &'a Seat,
    /// The screen went to another user, or the agent could not tell. The session ends soon then.
    left: Cell<bool>,
    /// The session began at the lock screen, and shows only that until the viewer's user has unlocked it.
    hidden: bool,
    /// The viewer's user has unlocked it themself, and sees the desktop.
    visible: &'a Cell<bool>,
    /// The screen has been unlocked, or macOS could not say, since the session began.
    shut: Cell<bool>,
}

impl<'a> Gate<'a> {
    pub fn new(seat: &'a Seat, hidden: bool, visible: &'a Cell<bool>) -> Self {
        Self {
            seat,
            left: Cell::new(false),
            hidden,
            visible,
            shut: Cell::new(false),
        }
    }

    fn is_open(&self) -> Result<bool> {
        self.is_open_at(|| self.seat.is_ours(), session::state)
    }

    fn is_open_at(
        &self,
        ours: impl FnOnce() -> Result<bool>,
        state: impl FnOnce() -> Result<State>,
    ) -> Result<bool> {
        if self.left.get() {
            return Ok(false);
        }
        // Shut first, so that it stays shut if the agent cannot tell.
        self.left.set(true);
        let ours = ours()?;
        self.left.set(!ours);
        if !ours {
            return Ok(false);
        }
        if !self.hidden || self.visible.get() {
            return Ok(true);
        }
        if self.shut.get() {
            return Ok(false);
        }
        // Likewise.
        self.shut.set(true);
        let open = state()? == State::Locked;
        self.shut.set(!open);
        Ok(open)
    }
}

/// What the user does.
pub enum Act {
    Input(Input),
    /// They drag files from their own Mac over this one.
    Drag {
        number: u64,
        items: Vec<Item>,
    },
    /// What they drag has left this Mac.
    DragEnd,
}

/// The next thing to do. Of several moves of the mouse in a row only the last one counts. `ahead` keeps what came after them.
async fn next(acts: &mut Receiver<Act>, ahead: &mut Option<Act>) -> Option<Act> {
    let mut act = match ahead.take() {
        Some(act) => act,
        None => acts.recv().await?,
    };
    while let Act::Input(Input::Pointer { .. }) = act {
        match acts.try_recv() {
            Ok(newer @ Act::Input(Input::Pointer { .. })) => act = newer,
            other => {
                *ahead = other.ok();
                break;
            }
        }
    }
    Some(act)
}

pub struct Hands {
    player: Player,
    carrier: Arc<Carrier>,
    /// The files from the other Mac that are dragged here.
    carried: Option<Arc<Dragged>>,
    /// Whether the user holds the left button themself.
    pressed: watch::Sender<bool>,
}

impl Hands {
    pub fn new(player: Player, carrier: Arc<Carrier>) -> Self {
        Self {
            player,
            carrier,
            carried: None,
            pressed: watch::Sender::new(false),
        }
    }

    /// Whether the user holds the left button themself.
    pub fn pressed(&self) -> watch::Receiver<bool> {
        self.pressed.subscribe()
    }

    /// Does everything in turn, until there is nothing more to come.
    pub async fn work(
        &mut self,
        clipboard: &Connection,
        acts: &mut Receiver<Act>,
        gate: &Gate<'_>,
    ) -> Result<()> {
        let mut ahead = None;
        loop {
            let act = tokio::select! {
                act = next(acts, &mut ahead) => act,
                // What is held would stay held on a desktop that is somebody else's, until the next input.
                () = sleep(LOOK), if self.holds() => {
                    if !gate.is_open()? {
                        self.release().await?;
                    }
                    continue;
                }
            };
            let Some(act) = act else {
                break;
            };
            // Letting go is always allowed: it only ends what the viewer's user began.
            if !matches!(act, Act::Input(Input::Release)) && !gate.is_open()? {
                // Or what they hold would stay held on that desktop.
                self.release().await?;
                continue;
            }
            match act {
                Act::Drag { number, items } => self.take(clipboard, number, &items).await?,
                Act::DragEnd if self.player.holds(LEFT) => self.leave().await?,
                Act::DragEnd => {}
                Act::Input(input) => match input {
                    Input::Button {
                        button: LEFT,
                        down: false,
                        ..
                    } if self.carried.is_some() => self.put(clipboard, acts).await?,
                    Input::Release => self.release().await?,
                    _ => self.play(input)?,
                },
            }
        }
        Ok(())
    }

    /// Whether the viewer's user holds anything on this Mac.
    fn holds(&self) -> bool {
        self.carried.is_some() || self.player.holds_any()
    }

    fn play(&mut self, input: Input) -> Result<()> {
        let result = self.player.play(input);
        if let Input::Button {
            button: LEFT, down, ..
        } = input
        {
            self.pressed.send_replace(down);
        }
        result
    }

    /// Takes files from the other Mac into the hand: a window of ours under the mouse begins to drag them when it is
    /// clicked. From then on macOS and its apps see an ordinary drag.
    async fn take(&mut self, clipboard: &Connection, number: u64, items: &[Item]) -> Result<()> {
        self.release().await?;
        let dragged = match clipboard.receive_drag(number, items) {
            Ok(dragged) => Arc::new(dragged),
            Err(e) => {
                warn!("no files can be dropped: {e:#}");
                return Ok(());
            }
        };
        // Already now, so that `release` cleans up if the session ends.
        self.carried = Some(dragged.clone());
        let at = self.player.pointer();
        let cover = move |carrier: &Carrier| carrier.cover(at, dragged.paths());
        let mut works =
            self.on_main(cover).await.is_some() && self.until(move |it| it.covers(at)).await;
        if works {
            self.player.button(LEFT, true, 1)?;
            works = self.until(|it| Ok(it.is_dragging())).await;
        }
        if works {
            self.uncover().await;
            info!(files = items.len(), "dragging files from the other Mac");
        } else {
            warn!("macOS does not drag the files");
            self.leave().await?;
        }
        Ok(())
    }

    /// Drops the files where the mouse is, but only once they have arrived. Until then the button stays pressed, and the
    /// user can only stop it.
    async fn put(&mut self, clipboard: &Connection, acts: &mut Receiver<Act>) -> Result<()> {
        let Some(dragged) = self.carried.clone() else {
            return Ok(());
        };
        let at = self.player.pointer();
        let mut fetch = pin!(clipboard.fetch(&dragged));
        let hover = Instant::now() + HOVER;
        let (mut covered, mut moved) = (false, None);
        let whole = loop {
            tokio::select! {
                whole = &mut fetch => break whole,
                () = tokio::time::sleep_until(hover), if !covered => {
                    covered = true;
                    self.on_main(move |it| it.cover(at, &[])).await;
                }
                act = acts.recv() => match act {
                    None => return Ok(()),
                    Some(Act::Input(input @ Input::Pointer { .. })) => moved = Some(input),
                    Some(Act::Input(Input::Key { code: ESCAPE, down: true, .. })) => {
                        clipboard.stop_fetching(&dragged);
                    }
                    Some(Act::Drag { .. }) => warn!("files are still being dropped"),
                    Some(_) => {}
                },
            }
        };
        if whole {
            if covered {
                self.uncover().await;
                self.until(move |it| Ok(!it.covers(at)?)).await;
            }
            // The app there has to notice it first.
            self.player.stay()?;
            sleep(SETTLE).await;
            self.player.stay()?;
            self.player.button(LEFT, false, 1)?;
            self.carried = None;
            info!("dropped files from the other Mac");
        } else {
            self.leave().await?;
        }
        moved.map_or(Ok(()), |input| self.play(input))
    }

    /// Ends a drag without dropping anything: over a window of ours, which takes nothing.
    async fn leave(&mut self) -> Result<()> {
        let at = self.player.pointer();
        let covered = self.on_main(move |it| it.cover(at, &[])).await.is_some()
            && self.until(move |it| it.covers(at)).await;
        if covered {
            self.player.stay()?;
            sleep(SETTLE).await;
        } else {
            // Less good, because it can also reach an app.
            self.player.tap(ESCAPE)?;
        }
        self.player.button(LEFT, false, 1)?;
        self.pressed.send_replace(false);
        self.until(|it| Ok(!it.is_dragging())).await;
        sleep(SETTLE).await;
        self.uncover().await;
        self.carried = None;
        Ok(())
    }

    /// Lets go of everything.
    pub async fn release(&mut self) -> Result<()> {
        if self.carried.is_some() {
            self.leave().await?;
        }
        self.pressed.send_replace(false);
        self.player.release()
    }

    async fn uncover(&self) {
        let uncover = |carrier: &Carrier| {
            carrier.uncover();
            Ok(())
        };
        self.on_main(uncover).await;
    }

    /// `None` if it did not work or the main thread is busy. The work may then be done later.
    async fn on_main<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Carrier) -> Result<T> + Send + 'static,
    ) -> Option<T> {
        let carrier = self.carrier.clone();
        let work = timeout(SOON, spawn_blocking(move || work(&carrier))).await;
        let done = work
            .context("the main thread is busy")
            .and_then(|work| work?);
        done.inspect_err(|e| warn!("could not drag: {e:#}")).ok()
    }

    /// Whether something becomes true soon.
    async fn until(&self, is: impl Fn(&Carrier) -> Result<bool> + Copy + Send + 'static) -> bool {
        let end = Instant::now() + SOON;
        while Instant::now() < end {
            match self.on_main(is).await {
                Some(true) => return true,
                Some(false) => sleep(STEP).await,
                None => return false,
            }
        }
        false
    }
}

/// Tells the viewer about files that its user begins to drag here, while the left button is `pressed`.
pub async fn watch(mut pressed: watch::Receiver<bool>, clipboard: &Connection) -> Infallible {
    let board = Arc::new(Board::dragged());
    let number = async || {
        let board = board.clone();
        spawn_blocking(move || board.number()).await?
    };
    let files = async |number| {
        let board = board.clone();
        spawn_blocking(move || board.files(number, false)).await?
    };
    loop {
        if pressed.wait_for(|pressed| *pressed).await.is_err() {
            // The session ends.
            std::future::pending::<()>().await;
        }
        let look = async {
            let mut last = number().await?;
            while *pressed.borrow() {
                sleep(LOOK).await;
                let now = number().await?;
                if now != last {
                    last = now;
                    match files(now).await? {
                        Some(files) if !files.is_empty() => clipboard.drag(files).await,
                        _ => {}
                    }
                }
            }
            anyhow::Ok(())
        };
        if let Err(e) = look.await {
            warn!("could not see what is dragged: {e:#}");
            // Not again and again for the same drag.
            let _ = pressed.wait_for(|pressed| !*pressed).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use anyhow::bail;

    use super::*;

    fn at(state: State) -> impl FnOnce() -> Result<State> {
        move || Ok(state)
    }

    fn ours() -> Result<bool> {
        Ok(true)
    }

    fn seat() -> Seat {
        Seat::new(env!("CARGO_MANIFEST_DIR").into())
    }

    fn unknown() -> Result<State> {
        bail!("looked")
    }

    #[test]
    fn a_hidden_desktop_gets_input_only_until_it_is_unlocked() {
        let (seat, visible) = (seat(), Cell::new(false));
        let gate = Gate::new(&seat, true, &visible);
        // The viewer's user types their password into the lock screen.
        assert!(gate.is_open_at(ours, at(State::Locked)).unwrap());
        assert!(gate.is_open_at(ours, at(State::Locked)).unwrap());
        // Somebody has unlocked it, and the agent does not know yet who it was.
        assert!(!gate.is_open_at(ours, at(State::Unlocked)).unwrap());
        // Even if it is locked again at once, or macOS cannot say.
        assert!(!gate.is_open_at(ours, at(State::Locked)).unwrap());
        assert!(!gate.is_open_at(ours, unknown).unwrap());
        // It was the viewer's user, who now sees the desktop.
        visible.set(true);
        assert!(gate.is_open_at(ours, unknown).unwrap());
    }

    #[test]
    fn a_hidden_desktop_gets_nothing_when_nobody_can_tell() {
        let (seat, visible) = (seat(), Cell::new(false));
        let gate = Gate::new(&seat, true, &visible);
        assert!(gate.is_open_at(ours, unknown).is_err());
        assert!(!gate.is_open_at(ours, at(State::Locked)).unwrap());
        let gate = Gate::new(&seat, true, &visible);
        assert!(!gate.is_open_at(ours, at(State::LoginPage)).unwrap());
    }

    #[test]
    fn a_shown_desktop_gets_everything() {
        let (seat, hidden, shown) = (seat(), Cell::new(false), Cell::new(true));
        assert!(
            Gate::new(&seat, false, &hidden)
                .is_open_at(ours, unknown)
                .unwrap()
        );
        assert!(
            Gate::new(&seat, true, &shown)
                .is_open_at(ours, unknown)
                .unwrap()
        );
    }

    #[test]
    fn nothing_reaches_a_screen_that_went_to_another_user() {
        let (seat, shown) = (seat(), Cell::new(true));
        // At the login page, and then somebody logs in at the Mac itself.
        let gate = Gate::new(&seat, false, &shown);
        assert!(gate.is_open_at(ours, at(State::LoginPage)).unwrap());
        assert!(!gate.is_open_at(|| Ok(false), at(State::LoginPage)).unwrap());
        // For the rest of the session, even when the screen comes back.
        assert!(!gate.is_open_at(ours, at(State::LoginPage)).unwrap());
        // Or when the agent cannot tell whose screen it is.
        let gate = Gate::new(&seat, false, &shown);
        assert!(gate.is_open_at(|| bail!("looked"), unknown).is_err());
        assert!(!gate.is_open_at(ours, unknown).unwrap());
    }

    #[test]
    fn the_gate_is_real() {
        // This folder is ours.
        let (seat, shown) = (seat(), Cell::new(true));
        assert!(Gate::new(&seat, false, &shown).is_open().unwrap());
        let theirs = Seat::new("/".into());
        assert!(!Gate::new(&theirs, false, &shown).is_open().unwrap());
    }

    #[tokio::test]
    async fn only_the_last_of_several_moves_counts() {
        let (send, mut acts) = tokio::sync::mpsc::channel(8);
        let click = |down| Input::Button {
            button: LEFT,
            down,
            clicks: 1,
        };
        let to = |x| Input::Pointer { x, y: 0 };
        for input in [to(1), to(2), click(true), to(3), to(4), click(false)] {
            assert!(send.send(Act::Input(input)).await.is_ok());
        }
        drop(send);
        let mut ahead = None;
        let mut done = Vec::new();
        while let Some(act) = next(&mut acts, &mut ahead).await {
            if let Act::Input(input) = act {
                done.push(input);
            }
        }
        // A click stays where the mouse was.
        assert_eq!(done, [to(2), click(true), to(4), click(false)]);
    }
}
