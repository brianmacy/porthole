//! The hands of the viewer's user on this Mac: they type, click, and carry files between the Macs. See ADR 0013.

use std::{cell::Cell, convert::Infallible, pin::pin, sync::Arc, time::Duration};

use anyhow::{Context, Result};
use clipboard::{Connection, Dragged, Shortcuts};
use mac_sys::{
    clipboard::Clipboard as Board,
    drag::Carrier,
    session::{self, State},
};
use mux::Refusals;
use proto::{Input, Item};
use tokio::{
    sync::{
        OwnedSemaphorePermit, Semaphore,
        mpsc::{Receiver, Sender, channel},
        watch,
    },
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

/// What the user does while the hands are busy with a drag.
const ACTS: usize = 4096;
/// Drags that may wait among that. The names of the files take up to 257 KB each.
const DRAGS: usize = 4;

/// Whether what the viewer's user does may reach this Mac. Nothing does once the screen has gone to another user, such as
/// somebody who logs in at the Mac itself while the viewer's user is at the login page. While the desktop is hidden, only the
/// lock screen gets it. Once the screen has been anything but locked, by somebody at the Mac itself or by the viewer's user,
/// nothing more reaches it until the agent knows that it was the viewer's user, who then sees the desktop. An unclear answer
/// keeps out only what comes until the next clear one. The agent looks just before each input, so that none that waited reaches
/// it either. See ADR 0002.
pub struct Gate<'a> {
    /// Whose screen it is.
    seat: &'a Seat,
    /// The screen went to another user, or the agent could not tell. The session ends soon then.
    left: Cell<bool>,
    /// The session began at the lock screen, and shows only that until the viewer's user has unlocked it.
    hidden: bool,
    /// The viewer's user has unlocked it themself, and sees the desktop.
    visible: &'a Cell<bool>,
    /// The screen has shown something else than the lock screen, or looking at it has failed, since the session began.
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
        let state = state()?;
        self.shut
            .set(!matches!(state, State::Locked | State::Unclear));
        Ok(state == State::Locked)
    }
}

/// What the user does.
pub enum Act {
    Input(Input),
    /// They drag files from their own Mac over this one.
    Drag {
        number: u64,
        items: Vec<Item>,
        #[expect(dead_code, reason = "makes room for another when it is dropped")]
        room: OwnedSemaphorePermit,
    },
    /// What they drag has left this Mac.
    DragEnd,
}

/// Where what the user does waits for the hands. If there is more, it waits in the daemon.
pub struct Acts {
    send: Sender<Act>,
    drags: Arc<Semaphore>,
}

impl Acts {
    /// Also for the hands.
    pub fn new() -> (Self, Receiver<Act>) {
        let (send, acts) = channel(ACTS);
        let drags = Arc::new(Semaphore::new(DRAGS));
        (Self { send, drags }, acts)
    }

    pub async fn add(&self, act: Act) {
        // Nobody listens only when the session has just ended.
        let _ = self.send.send(act).await;
    }

    pub async fn drag(&self, number: u64, items: Vec<Item>) -> Result<()> {
        let room = self.drags.clone().acquire_owned().await?;
        self.add(Act::Drag {
            number,
            items,
            room,
        })
        .await;
        Ok(())
    }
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

/// How the wait for dropped files ended.
#[derive(Debug, PartialEq)]
enum Meanwhile<T> {
    /// With this, and the mouse was last moved there.
    Arrived(T, Option<Input>),
    /// Nothing may reach this screen any more.
    Shut,
    /// The session is over.
    Over,
}

pub struct Hands {
    player: Player,
    carrier: Arc<Carrier>,
    /// The files from the other Mac that are dragged here.
    carried: Option<Arc<Dragged>>,
    /// Whether the user holds the left button themself.
    pressed: watch::Sender<bool>,
    shortcuts: Shortcuts,
    /// Drags that came to nothing.
    refusals: Refusals,
}

impl Hands {
    pub fn new(player: Player, carrier: Arc<Carrier>) -> Self {
        Self {
            player,
            carrier,
            carried: None,
            pressed: watch::Sender::new(false),
            shortcuts: Shortcuts::default(),
            refusals: Refusals::default(),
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
            if self.may_paste(&act) {
                clipboard.settled().await;
            }
            // Letting go is always allowed: it only ends what the viewer's user began.
            if !matches!(act, Act::Input(Input::Release)) && !gate.is_open()? {
                // Or what they hold would stay held on that desktop.
                self.release().await?;
                continue;
            }
            match act {
                Act::Drag { number, items, .. } => self.take(clipboard, number, &items).await?,
                Act::DragEnd if self.player.holds(LEFT) => self.leave().await?,
                Act::DragEnd => {}
                Act::Input(input) => match input {
                    Input::Button {
                        button: LEFT,
                        down: false,
                        ..
                    } if self.carried.is_some() => self.put(clipboard, acts, gate).await?,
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

    /// Whether what was copied on the other Mac has to be here before this. Everything else need not wait for the clipboard.
    fn may_paste(&mut self, act: &Act) -> bool {
        match *act {
            Act::Input(Input::Key { code, down, .. }) => self.shortcuts.key(code, down),
            Act::Input(Input::Release) => {
                self.shortcuts.release();
                false
            }
            _ => false,
        }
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
                if let Some(times) = self.refusals.count() {
                    warn!(times, "no files can be dropped: {e:#}");
                }
                return Ok(());
            }
        };
        // Already now, so that `release` cleans up if the session ends.
        self.carried = Some(dragged.clone());
        let at = self.player.pointer();
        let cover = move |carrier: &Carrier| carrier.cover(at, dragged.paths());
        let mut works = on_main(&self.carrier, cover).await.is_some()
            && self.until(move |it| it.covers(at)).await;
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

    /// Drops the files where the mouse is, but only once they have arrived. Until then the button stays pressed.
    async fn put(
        &mut self,
        clipboard: &Connection,
        acts: &mut Receiver<Act>,
        gate: &Gate<'_>,
    ) -> Result<()> {
        let Some(dragged) = self.carried.clone() else {
            return Ok(());
        };
        let at = self.player.pointer();
        let carrier = self.carrier.clone();
        // Whether all of them came, and whether our window is under the mouse.
        let arrival = async {
            let mut fetch = pin!(clipboard.fetch(&dragged));
            if let Ok(whole) = timeout(HOVER, &mut fetch).await {
                return (whole, false);
            }
            on_main(&carrier, move |it| it.cover(at, &[])).await;
            (fetch.await, true)
        };
        let desk = (|| clipboard.stop_fetching(&dragged), || clipboard.settled());
        let (whole, covered, moved) = match self.meanwhile(arrival, desk, acts, gate).await? {
            Meanwhile::Over => return Ok(()),
            Meanwhile::Shut => return self.release().await,
            Meanwhile::Arrived((whole, covered), moved) => (whole, covered, moved),
        };
        if whole {
            if covered {
                self.uncover().await;
                self.until(move |it| Ok(!it.covers(at)?)).await;
            }
            // The app there has to notice it first.
            self.player.stay()?;
            sleep(SETTLE).await;
            // All of this took a moment.
            if !gate.is_open()? {
                return self.release().await;
            }
            self.player.stay()?;
            self.player.button(LEFT, false, 1)?;
            self.carried = None;
            info!("dropped files from the other Mac");
        } else {
            self.leave().await?;
        }
        match moved {
            Some(input) if gate.is_open()? => self.play(input),
            _ => Ok(()),
        }
    }

    /// Does what the user does while dropped files are on their way, until these have `arrived`. Keys work as always, except
    /// Escape, which stops the files, and a paste waits until the clipboard is `settled`. The mouse has to stay where it is, so clicks and scrolling do nothing: the viewer says so.
    async fn meanwhile<T>(
        &mut self,
        arrived: impl Future<Output = T>,
        (stop, settled): (impl Fn(), impl AsyncFn()),
        acts: &mut Receiver<Act>,
        gate: &Gate<'_>,
    ) -> Result<Meanwhile<T>> {
        let mut arrived = pin!(arrived);
        let mut moved = None;
        let mut refused = 0_u32;
        let result = loop {
            let act = tokio::select! {
                result = &mut arrived => break Meanwhile::Arrived(result, moved),
                act = acts.recv() => match act {
                    Some(act) => Some(act),
                    None => break Meanwhile::Over,
                },
                () = sleep(LOOK) => None,
            };
            if act.as_ref().is_some_and(|act| self.may_paste(act)) {
                settled().await;
            }
            if let Some(Act::Input(Input::Release)) = act {
                // Only the button that we hold for the files stays pressed.
                self.player.release_except(Some(LEFT))?;
                continue;
            }
            if !gate.is_open()? {
                stop();
                break Meanwhile::Shut;
            }
            match act {
                Some(Act::Input(input)) => match input {
                    Input::Pointer { .. } => moved = Some(input),
                    Input::Key {
                        code: ESCAPE, down, ..
                    } if down || !self.player.holds_key(ESCAPE) => {
                        if down {
                            stop();
                        }
                    }
                    Input::Key { .. } => self.play(input)?,
                    Input::Button {
                        button,
                        down: false,
                        ..
                    } if button != LEFT && self.player.holds(button) => self.play(input)?,
                    Input::Button { down: false, .. } | Input::Release => {}
                    Input::Button { .. } | Input::Scroll { .. } => refused += 1,
                },
                Some(Act::Drag { .. }) => {
                    if let Some(times) = self.refusals.count() {
                        warn!(times, "files are still being dropped");
                    }
                }
                Some(Act::DragEnd) | None => {}
            }
        };
        if refused > 0 {
            info!(refused, "no clicks or scrolling while files arrived");
        }
        Ok(result)
    }

    /// Ends a drag without dropping anything: over a window of ours, which takes nothing.
    async fn leave(&mut self) -> Result<()> {
        let at = self.player.pointer();
        let covered = on_main(&self.carrier, move |it| it.cover(at, &[]))
            .await
            .is_some()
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
        on_main(&self.carrier, uncover).await;
    }

    /// Whether something becomes true soon.
    async fn until(&self, is: impl Fn(&Carrier) -> Result<bool> + Copy + Send + 'static) -> bool {
        let end = Instant::now() + SOON;
        while Instant::now() < end {
            match on_main(&self.carrier, is).await {
                Some(true) => return true,
                Some(false) => sleep(STEP).await,
                None => return false,
            }
        }
        false
    }
}

/// `None` if it did not work or the main thread is busy. The work may then be done later.
async fn on_main<T: Send + 'static>(
    carrier: &Arc<Carrier>,
    work: impl FnOnce(&Carrier) -> Result<T> + Send + 'static,
) -> Option<T> {
    let carrier = carrier.clone();
    let work = timeout(SOON, spawn_blocking(move || work(&carrier))).await;
    let done = work
        .context("the main thread is busy")
        .and_then(|work| work?);
    done.inspect_err(|e| warn!("could not drag: {e:#}")).ok()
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
                        Ok(files) if !files.is_empty() => {
                            clipboard.drag(files).await;
                        }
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
    use std::{cell::RefCell, os::unix::fs::symlink, path::PathBuf, rc::Rc};

    use anyhow::bail;
    use mac_sys::input::Mouse;
    use proto::Size;
    use tokio::sync::{mpsc, oneshot};

    use super::*;
    use crate::input::Played;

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
    fn an_unclear_answer_shuts_the_lock_screen_only_until_a_clear_one() {
        let (seat, visible) = (seat(), Cell::new(false));
        let gate = Gate::new(&seat, true, &visible);
        for _ in 0..2 {
            assert!(!gate.is_open_at(ours, at(State::Unclear)).unwrap());
            assert!(!gate.is_open_at(ours, at(State::Unclear)).unwrap());
            assert!(gate.is_open_at(ours, at(State::Locked)).unwrap());
        }
        // Somebody has unlocked it meanwhile.
        assert!(!gate.is_open_at(ours, at(State::Unclear)).unwrap());
        assert!(!gate.is_open_at(ours, at(State::Unlocked)).unwrap());
        for state in [State::Locked, State::Unclear, State::Locked] {
            assert!(!gate.is_open_at(ours, at(state)).unwrap());
        }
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

    #[tokio::test]
    async fn only_a_few_drags_wait() {
        let (acts, mut waiting) = Acts::new();
        let soon = Duration::from_millis(50);
        for number in 0..DRAGS as u64 {
            timeout(soon, acts.drag(number, Vec::new()))
                .await
                .unwrap()
                .unwrap();
        }
        assert!(timeout(soon, acts.drag(9, Vec::new())).await.is_err());
        // Everything else still has room.
        timeout(soon, acts.add(Act::DragEnd)).await.unwrap();
        // The hands have taken one.
        assert!(matches!(
            waiting.recv().await,
            Some(Act::Drag { number: 0, .. })
        ));
        timeout(soon, acts.drag(9, Vec::new()))
            .await
            .unwrap()
            .unwrap();
    }

    const COMMAND: u16 = 55;
    const A: u16 = 0;
    const RIGHT: u8 = 1;

    fn key(code: u16, down: bool) -> Act {
        Act::Input(Input::Key {
            code,
            down,
            repeated: false,
        })
    }

    fn click(button: u8, down: bool) -> Act {
        Act::Input(Input::Button {
            button,
            down,
            clicks: 1,
        })
    }

    /// For what does not paste.
    async fn settled() {
        panic!("this waits for the clipboard");
    }

    /// Hands that have just dropped files, which are still on their way, and write down what they would do.
    struct Dropping {
        hands: Hands,
        played: Rc<RefCell<Vec<Played>>>,
        send: mpsc::Sender<Act>,
        acts: Receiver<Act>,
        /// Belongs to whoever is on the screen.
        console: PathBuf,
    }

    impl Dropping {
        fn new(name: &str) -> Self {
            let played = Rc::new(RefCell::new(Vec::new()));
            let player = Player::new(0, Size::new(640, 480).unwrap(), {
                let played = played.clone();
                move |what| {
                    played.borrow_mut().push(what);
                    Ok(())
                }
            });
            let mut hands = Hands::new(player, Arc::default());
            hands.player.button(LEFT, true, 1).unwrap();
            played.take();
            let (send, acts) = mpsc::channel(64);
            let console = format!("agent-{}-{name}", std::process::id());
            let console = std::env::temp_dir().join(console);
            symlink(env!("CARGO_MANIFEST_DIR"), &console).unwrap();
            Self {
                hands,
                played,
                send,
                acts,
                console,
            }
        }

        async fn user(&self, acts: impl IntoIterator<Item = Act>) {
            for act in acts {
                assert!(self.send.send(act).await.is_ok());
            }
        }

        /// The keys that went up or down since the last time, and the buttons.
        fn done(&self) -> (Vec<(u16, bool)>, Vec<Mouse>) {
            let (mut keys, mut buttons) = (Vec::new(), Vec::new());
            for played in self.played.take() {
                match played {
                    Played::Key { code, down, .. } => keys.push((code, down)),
                    Played::Mouse { what, .. } => buttons.push(what),
                    Played::Scroll { .. } => panic!("it scrolled"),
                }
            }
            (keys, buttons)
        }
    }

    impl Drop for Dropping {
        fn drop(&mut self) {
            std::fs::remove_file(&self.console).unwrap();
        }
    }

    #[tokio::test]
    async fn keys_work_while_a_slow_file_arrives() {
        let mut it = Dropping::new("keys");
        let (seat, shown) = (Seat::new(it.console.clone()), Cell::new(true));
        let gate = Gate::new(&seat, false, &shown);
        // Held since before the drop.
        it.hands.player.play(command(true)).unwrap();
        it.hands.player.button(RIGHT, true, 1).unwrap();
        it.done();
        let to = |x| Act::Input(Input::Pointer { x, y: 0 });
        it.user([
            to(1),
            Act::Input(command(false)),
            click(RIGHT, false),
            key(A, true),
            key(A, false),
            // Nothing of this may move the drop or end it.
            click(LEFT, true),
            click(LEFT, false),
            click(RIGHT, true),
            click(RIGHT, false),
            Act::Input(Input::Scroll {
                x: 0,
                y: 9,
                phase: 0,
                momentum: 0,
            }),
            to(2),
        ])
        .await;
        let slow = sleep(LOOK * 3);
        let end = it
            .hands
            .meanwhile(slow, (|| panic!("stopped"), settled), &mut it.acts, &gate);
        let moved = Some(Input::Pointer { x: 2, y: 0 });
        assert_eq!(end.await.unwrap(), Meanwhile::Arrived((), moved));
        let (keys, buttons) = it.done();
        assert_eq!(keys, [(COMMAND, false), (A, true), (A, false)]);
        assert_eq!(buttons, [Mouse::Up(RIGHT)]);
        assert!(it.hands.player.holds(LEFT));
    }

    fn command(down: bool) -> Input {
        Input::Key {
            code: COMMAND,
            down,
            repeated: false,
        }
    }

    /// As when the user goes to another window.
    #[tokio::test]
    async fn letting_go_of_everything_works_while_a_slow_file_arrives() {
        let mut it = Dropping::new("release");
        let (seat, shown) = (Seat::new(it.console.clone()), Cell::new(true));
        let gate = Gate::new(&seat, false, &shown);
        it.user([
            key(COMMAND, true),
            Act::Input(Input::Release),
            key(ESCAPE, true),
            key(ESCAPE, false),
        ])
        .await;
        let (stop, stopped) = oneshot::channel();
        let stop = Cell::new(Some(stop));
        let stop = || stop.take().unwrap().send(()).unwrap();
        // Escape ends the transfer, and nothing else does.
        let end = it
            .hands
            .meanwhile(stopped, (stop, settled), &mut it.acts, &gate)
            .await;
        assert_eq!(end.unwrap(), Meanwhile::Arrived(Ok(()), None));
        let (keys, buttons) = it.done();
        assert_eq!(keys, [(COMMAND, true), (COMMAND, false)]);
        assert_eq!(buttons, []);
        assert!(it.hands.player.holds(LEFT), "the files are still held");
    }

    #[tokio::test]
    async fn the_session_ends_while_a_slow_file_arrives() {
        let mut it = Dropping::new("end");
        let (seat, shown) = (Seat::new(it.console.clone()), Cell::new(true));
        let gate = Gate::new(&seat, false, &shown);
        it.user([key(COMMAND, true)]).await;
        it.send = mpsc::channel(1).0;
        let never = std::future::pending::<()>();
        let end = it
            .hands
            .meanwhile(never, (|| (), settled), &mut it.acts, &gate);
        assert_eq!(end.await.unwrap(), Meanwhile::Over);
        // As `link::show` does then.
        it.hands.release().await.unwrap();
        let (keys, buttons) = it.done();
        assert_eq!(keys, [(COMMAND, true), (COMMAND, false)]);
        assert_eq!(buttons, [Mouse::Up(LEFT)]);
    }

    #[tokio::test]
    async fn another_user_gets_nothing_while_a_slow_file_arrives() {
        for with_input in [false, true] {
            let mut it = Dropping::new(&format!("theirs-{with_input}"));
            let (seat, shown) = (Seat::new(it.console.clone()), Cell::new(true));
            let gate = Gate::new(&seat, false, &shown);
            assert!(gate.is_open().unwrap());
            // Belongs to root.
            std::fs::remove_file(&it.console).unwrap();
            symlink("/", &it.console).unwrap();
            if with_input {
                it.user([key(A, true)]).await;
            }
            let stopped = Cell::new(false);
            let never = std::future::pending::<()>();
            let stop = || stopped.set(true);
            let end = it
                .hands
                .meanwhile(never, (stop, settled), &mut it.acts, &gate);
            assert_eq!(end.await.unwrap(), Meanwhile::Shut);
            assert!(stopped.get());
            assert_eq!(it.done(), (Vec::new(), Vec::new()));
        }
    }

    #[tokio::test]
    async fn only_a_paste_waits_for_the_clipboard() {
        const V: u16 = 9;
        let mut it = Dropping::new("paste");
        let (seat, shown) = (Seat::new(it.console.clone()), Cell::new(true));
        let gate = Gate::new(&seat, false, &shown);
        it.user([key(A, true), key(A, false), key(COMMAND, true)])
            .await;
        it.user([key(V, true), key(V, false), key(COMMAND, false)])
            .await;
        let played = it.played.clone();
        let settled = async || {
            // Everything before it is already done.
            assert_eq!(played.borrow().len(), 3);
            sleep(LOOK).await;
        };
        let slow = sleep(LOOK * 4);
        let end = it
            .hands
            .meanwhile(slow, (|| (), settled), &mut it.acts, &gate);
        end.await.unwrap();
        let (keys, _) = it.done();
        let codes: Vec<_> = keys.iter().map(|(code, _)| *code).collect();
        assert_eq!(codes, [A, A, COMMAND, V, V, COMMAND]);
    }
}
