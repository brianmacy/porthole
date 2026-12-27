//! The connection to the daemon. Each one serves a single session.

use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use clipboard::{Clipboard, Connection};
use mac_sys::{
    animations,
    capture::{Capture, Captured, Event},
    clipboard::Clipboard as Board,
    cursor,
    drag::Carrier,
    password,
    power::Awake,
    session::{self, State},
};
use mux::{Buffered, Socket};
use proto::{Bulk, Cursor, FromAgent, Secret, Size, ToAgent};

use crate::menu::Presence;
use serde::Deserialize;
use tokio::{
    net::{
        UnixStream,
        unix::{OwnedReadHalf, OwnedWriteHalf},
    },
    sync::{
        Notify,
        mpsc::{Receiver, UnboundedReceiver, channel, unbounded_channel},
        oneshot, watch,
    },
    task::spawn_blocking,
    time::{sleep, timeout},
};
use tracing::{debug, info, warn};

use crate::{
    guard::{self, Deadline},
    hands::{self, Act, Gate, Hands},
    input::{Ended, Played, Player, Typed},
    pipeline::Pipeline,
    report::Report,
    screen::Screen,
    seat::Seat,
};

/// How soon to try again after a problem, or while the daemon does not run.
const RETRY: Duration = Duration::from_secs(1);
/// How long the last picture of a session may take. Usually a few milliseconds.
const WORKER_ENDS: Duration = Duration::from_millis(200);
/// How soon to notice that the mouse pointer looks different.
const POINTER_POLL: Duration = Duration::from_millis(20);
/// What the user does while the hands are busy with a drag. If there is more, it waits in the daemon.
const ACTS: usize = 4096;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    socket: PathBuf,
    /// The only user whose daemon may see the screen.
    uid: u32,
}

/// Serves viewers while our session is on the screen. Returns only when this program has been updated.
pub async fn run(config: crate::Config, presence: watch::Sender<Presence>) -> Result<()> {
    let screen = Screen::new(config.screen);
    let seat = Seat::new(config.console);
    let program = std::env::current_exe()?;
    let version = || {
        std::fs::metadata(&program)
            .and_then(|file| file.modified())
            .ok()
    };
    let running = version();
    let (deadline, deadlines) = watch::channel(None);
    // What a password manager has copied stays on this Mac.
    let clipboard = Clipboard::new(Board::general(), false);
    let carrier = Arc::new(Carrier::default());
    let desk = (&clipboard, &carrier);
    tokio::spawn(guard::lock_when_left(deadlines, seat.clone()));
    while version() == running {
        if !seat.is_ours()? {
            presence.send_replace(Presence::Away);
            // Whoever is on the screen now brings their own display.
            let screen = screen.clone();
            spawn_blocking(move || screen.close()).await?;
            // An update can wait until then, because nobody uses this agent.
            seat.wait(true).await?;
            info!("on the screen");
            continue;
        }
        let started = Instant::now();
        match connect(&config.daemon).await {
            Ok(stream) => {
                presence.send_replace(Presence::Ready);
                let seconds = config.report_seconds;
                let watching = (&deadline, &presence);
                match session(stream, &screen, &seat, desk, watching, seconds).await {
                    Ok(()) => info!("the session ended"),
                    Err(e) => info!("the session ended: {e:#}"),
                }
            }
            Err(e) => {
                presence.send_replace(Presence::NoService);
                debug!("no daemon: {e:#}");
            }
        }
        // Be ready for the next viewer at once, unless nothing works.
        if started.elapsed() < RETRY {
            sleep(RETRY).await;
        }
    }
    info!("updated, starting again");
    if deadline.borrow().is_some() {
        // Nobody would do it later.
        guard::lock(&seat).await?;
    }
    Ok(())
}

async fn connect(config: &Config) -> Result<UnixStream> {
    let stream = UnixStream::connect(&config.socket).await?;
    let uid = stream.peer_cred()?.uid();
    ensure!(uid == config.uid, "the daemon runs as user {uid}");
    Ok(stream)
}

async fn session(
    stream: UnixStream,
    screen: &Screen,
    seat: &Seat,
    desk: (&Arc<Clipboard>, &Arc<Carrier>),
    (deadline, presence): (&watch::Sender<Deadline>, &watch::Sender<Presence>),
    report_seconds: u64,
) -> Result<()> {
    mux::widen(&stream)?;
    let (from_daemon, to_daemon) = stream.into_split();
    let (mut from_daemon, mut to_daemon) = (Buffered::new(from_daemon), Socket::new(to_daemon));
    let first = tokio::select! {
        first = mux::read(&mut from_daemon) => first,
        left = seat.wait(false) => return left,
    };
    let ToAgent::Start {
        size,
        guarded,
        lock_after,
        visitor,
    } = first.context("the daemon closed the connection")?
    else {
        bail!("the daemon sent something else before the session");
    };
    // An older service names nobody.
    let visitor = if visitor.is_empty() {
        "somebody".to_owned()
    } else {
        visitor
    };
    presence.send_replace(Presence::Visited(visitor));
    deadline.send_replace(None);
    let mut grace = Duration::from_secs(lock_after.into());
    let result = show(
        size,
        guarded,
        (screen, seat, desk),
        Pipeline::new(size, Report::new(report_seconds)),
        (&mut from_daemon, &mut to_daemon),
    )
    .await;
    if let Ok(End::Left) = result {
        grace = Duration::ZERO;
    }
    deadline.send_replace(Some(tokio::time::Instant::now() + grace));
    let screen = screen.clone();
    spawn_blocking(move || screen.end()).await?;
    if let Err(e) = &result {
        let reason = format!("{e:#}");
        // The daemon may be gone, which is then the reason itself.
        if let Err(e) = to_daemon.write(&FromAgent::Failed { reason }).await {
            debug!("could not tell the daemon: {e}");
        }
    }
    result.map(|_| ())
}

/// Why a session ended without a problem.
pub enum End {
    /// The viewer's user has closed the window.
    Left,
    /// The worker or the display stopped without an error.
    Stopped,
}

/// Why no session can start, if System Settings has not allowed this program what it needs. A program signed differently,
/// such as a new build of it, must be allowed again.
fn not_allowed(may_record: bool, may_control: bool) -> Option<String> {
    let missing: Vec<_> = [
        (may_record, "Screen & System Audio Recording"),
        // Without it, nothing that the viewer's user types reaches the lock screen.
        (may_control, "Accessibility"),
    ]
    .into_iter()
    .filter_map(|(allowed, name)| (!allowed).then_some(name))
    .collect();
    (!missing.is_empty()).then(|| {
        format!(
            "On that Mac, Porthole Host is not allowed under {}. Turn it on in System Settings → Privacy & Security.",
            missing.join(" and ")
        )
    })
}

async fn show(
    size: Size,
    guarded: bool,
    (screen, seat, (clipboard, carrier)): (&Screen, &Seat, (&Arc<Clipboard>, &Arc<Carrier>)),
    pipeline: Pipeline<Captured>,
    (from_daemon, to_daemon): (&mut Buffered<OwnedReadHalf>, &mut Socket<OwnedWriteHalf>),
) -> Result<End> {
    if let Some(reason) = not_allowed(mac_sys::capture::is_allowed(), mac_sys::input::is_allowed())
    {
        bail!(reason);
    }
    let pipeline = Arc::new(pipeline);
    let handler = {
        let pipeline = pipeline.clone();
        move || {
            let pipeline = pipeline.clone();
            move |event| match event {
                Event::Frame(picture) => pipeline.show(picture),
                Event::Stopped(e) => pipeline.end(Err(e.context("macOS stopped the capture"))),
            }
        }
    };
    // A sleeping display cannot be captured, and the lock screen lets it sleep after 30 s.
    let _awake = Awake::new("remote desktop viewer")?;
    let guarded = guarded || guard::is_locked(seat).await?;
    // Whoever logs in there may have typed their password here. The daemon checks it once it knows who that was.
    let at_login_page = session::state()? == State::LoginPage;
    // What may be the password, while the desktop is hidden.
    let typed = RefCell::new(Typed::default());
    let (display, guard) = spawn_blocking({
        let (screen, seat, handler) = (screen.clone(), seat.clone(), handler.clone());
        move || -> Result<_> {
            let display = screen.start(size)?;
            let guard = if guarded {
                guard::capture(display, &seat, handler)?
            } else {
                None
            };
            Ok((display, guard))
        }
    })
    .await??;

    // Only the lock screen is shown, and gets what the viewer's user does, until they have unlocked it.
    let hidden = guard.is_some();
    let (opened, open) = oneshot::channel();
    // Runs until the session ends, and then stops the capture by dropping it.
    let capture = async {
        if let Some(guard) = guard {
            guard::unlocked().await?;
            let ended = typed.borrow().just_ended().cloned();
            // Taken from here, so that it is not kept for longer.
            *typed.borrow_mut() = Typed::default();
            let by_viewer = match ended {
                Some(Ended::Line(text)) => {
                    spawn_blocking(move || password::verify_own(text.expose())).await??
                }
                // Not checked, so that it does not count as a failed attempt in macOS.
                Some(Ended::Edited) => bail!(
                    "The password was edited with the arrow keys or a shortcut, which Porthole cannot follow. Connect again and type it without them."
                ),
                None => false,
            };
            ensure!(
                by_viewer,
                "Somebody unlocked that Mac without the password from here. Connect again to log in yourself."
            );
            spawn_blocking(move || Capture::stop(guard)).await??;
        }
        // The other side is gone only when the session ends.
        let _ = opened.send(());
        let (screen, handler) = (screen.clone(), handler());
        let _capture = spawn_blocking(move || screen.capture(display, handler)).await??;
        std::future::pending::<Result<End>>().await
    };
    let mut hands = Hands::new(Player::new(display, size, Played::post), carrier.clone());
    let pictures = pictures(
        size,
        &pipeline,
        (&mut hands, clipboard, (&typed, at_login_page, hidden)),
        seat,
        open,
        from_daemon,
        to_daemon,
    );
    let result = tokio::select! {
        result = pictures => result,
        result = capture => result,
        left = seat.wait(false) => left.and(Err(anyhow!("the screen went to another user"))),
    };
    pipeline.end(Ok(()));
    let released = hands.release().await;
    let freed = let_go(seat).await;
    let end = result?;
    released?;
    freed?;
    Ok(end)
}

/// Releases what macOS still takes for held after a session, or the shortcut that locks the screen would not work.
async fn let_go(seat: &Seat) -> Result<()> {
    if !seat.is_ours()? {
        return Ok(());
    }
    let held = spawn_blocking(mac_sys::input::let_go).await??;
    if !held.is_empty() {
        warn!(?held, "macOS still takes keys for held");
    }
    Ok(())
}

async fn pictures(
    size: Size,
    pipeline: &Arc<Pipeline<Captured>>,
    (hands, clipboard, (typed, at_login_page, hidden)): (
        &mut Hands,
        &Arc<Clipboard>,
        (&RefCell<Typed>, bool, bool),
    ),
    seat: &Seat,
    open: oneshot::Receiver<()>,
    from_daemon: &mut Buffered<OwnedReadHalf>,
    to_daemon: &mut Socket<OwnedWriteHalf>,
) -> Result<End> {
    to_daemon.write(&FromAgent::Started { size }).await?;
    let (send, updates) = unbounded_channel::<FromAgent>();
    let worker = spawn_blocking({
        let pipeline = pipeline.clone();
        move || pipeline.run(size, &send)
    });
    let (clipboard, copied, bulk) = clipboard.connect();
    let (visible, clipboard_ready) = (Cell::new(false), Notify::new());
    let (pointer, pointers) = watch::channel(None);
    let (ended, lines) = unbounded_channel();
    let outgoing = Outgoing {
        updates,
        open,
        pointers,
        copied,
        bulk,
        lines,
    };
    // The mouse may have to wait for files, which arrive over the same connection.
    let (act, mut acts) = channel(ACTS);
    let act = async |what| {
        // Nobody listens only when the session has just ended.
        let _ = act.send(what).await;
    };
    let incoming = async {
        loop {
            match mux::read(from_daemon).await? {
                ToAgent::Shown { sequence, speed } => pipeline.shown(sequence, speed),
                ToAgent::NoVideo => pipeline.no_video(),
                ToAgent::Input(input) => {
                    // Not what the user types on their desktop.
                    if at_login_page || !visible.get() {
                        let line = typed.borrow_mut().input(input);
                        if at_login_page && let Some(line) = line {
                            // The daemon checks it, so it is not kept here too.
                            typed.borrow_mut().forget();
                            // One that was edited is not checked, so that it does not count as a failed attempt in macOS.
                            if let Ended::Line(line) = line {
                                // Nobody listens only when the session has just ended.
                                let _ = ended.send(line);
                            }
                        }
                    }
                    act(Act::Input(input)).await;
                }
                ToAgent::Clipboard(proto::Clipboard::Drag { number, items }) => {
                    act(Act::Drag { number, items }).await;
                }
                ToAgent::Clipboard(proto::Clipboard::DragEnd) => act(Act::DragEnd).await,
                ToAgent::Clipboard(message) => clipboard.receive(message),
                ToAgent::Bulk(bulk) => clipboard.receive_bulk(bulk),
                ToAgent::Lock => return Ok(End::Left),
                ToAgent::Start { .. } => bail!("the daemon started twice"),
            }
        }
    };
    let pressed = hands.pressed();
    let gate = Gate::new(seat, hidden, &visible);
    let result: Result<End> = tokio::select! {
        result = outgoing.send(to_daemon, &visible, &clipboard_ready) => result,
        result = hands.work(&clipboard, &mut acts, &gate) => result.map(|()| End::Stopped),
        never = hands::watch(pressed, &clipboard) => match never {},
        result = incoming => result,
        result = share(&clipboard, &visible, &clipboard_ready) => result,
        result = follow(&visible, &pointer) => result,
    };
    pipeline.end(Ok(()));
    // An encoder that hangs must not hold up the lock. The worker ends by itself after that.
    match timeout(WORKER_ENDS, worker).await {
        Ok(ended) => ended?.and(result),
        Err(_) => {
            warn!("the last picture takes long");
            result
        }
    }
}

/// What the daemon hears from here during a session.
pub struct Outgoing {
    /// The session ends when there will be no more.
    pub updates: UnboundedReceiver<FromAgent>,
    /// Once the viewer's user may see everything.
    pub open: oneshot::Receiver<()>,
    /// What the mouse pointer looks like. Only the newest one counts.
    pub pointers: watch::Receiver<Option<Cursor>>,
    /// For the viewer's clipboard.
    pub copied: UnboundedReceiver<proto::Clipboard>,
    /// The same, but large.
    pub bulk: Receiver<Bulk>,
    /// What the viewer's user typed at the login page.
    pub lines: UnboundedReceiver<Secret>,
}

impl Outgoing {
    /// Sends everything, until there are no more updates. `visible` becomes true once the viewer's user may see everything.
    pub async fn send(
        self,
        to_daemon: &mut Socket<OwnedWriteHalf>,
        visible: &Cell<bool>,
        clipboard_ready: &Notify,
    ) -> Result<End> {
        let Self {
            mut updates,
            open,
            mut pointers,
            mut copied,
            mut bulk,
            mut lines,
        } = self;
        let mut open = Some(open);
        loop {
            let opened = async {
                match &mut open {
                    Some(open) => open.await,
                    None => std::future::pending().await,
                }
            };
            let message = tokio::select! {
                // What is small goes first.
                biased;
                result = opened => {
                    open = None;
                    // The capture failed, which ends the session too.
                    if result.is_err() { continue }
                    visible.set(true);
                    FromAgent::Open
                }
                // Only the newest one counts.
                Ok(()) = pointers.changed() => match pointers.borrow_and_update().clone() {
                    Some(cursor) => FromAgent::Cursor(cursor),
                    None => continue,
                },
                () = clipboard_ready.notified() => FromAgent::ClipboardReady,
                Some(line) = lines.recv() => FromAgent::Typed(line),
                Some(message) = copied.recv() => FromAgent::Clipboard(message),
                update = updates.recv() => match update {
                    Some(update) => update,
                    // The worker has stopped and says why.
                    None => return Ok(End::Stopped),
                },
                Some(bulk) = bulk.recv() => FromAgent::Bulk(bulk),
            };
            to_daemon.write(&message).await?;
        }
    }
}

/// Tells the viewer what the mouse pointer looks like, but only once its user may see the desktop.
async fn follow(visible: &Cell<bool>, pointer: &watch::Sender<Option<Cursor>>) -> Result<End> {
    let (mut seed, mut last) = (None, None);
    loop {
        sleep(POINTER_POLL).await;
        let now = cursor::seed();
        if !visible.get() || (now.is_some() && now == seed) {
            continue;
        }
        seed = now;
        let image = spawn_blocking(|| cursor::current(Cursor::MAX_SIDE)).await?;
        let image = match image {
            Ok(image) => image,
            Err(e) => {
                // The old one stays, and the next one may work.
                warn!("no pointer: {e:#}");
                continue;
            }
        };
        if image != last {
            if let Some(image) = &image {
                pointer.send_replace(Some(Cursor {
                    width: image.width,
                    height: image.height,
                    x: image.x,
                    y: image.y,
                    body: engine::pack(&image.pixels)?,
                }));
            }
            last = image;
        }
    }
}

/// Lets the viewer use the clipboard, but only while its user sees the desktop: not at the login page, and not while the
/// screen is locked. From the first time on, until the session ends, windows also appear without animations.
async fn share(clipboard: &Connection, visible: &Cell<bool>, ready: &Notify) -> Result<End> {
    let mut shared = false;
    let mut animations = None;
    loop {
        sleep(clipboard::POLL).await;
        let may = visible.get() && session::state()? == State::Unlocked;
        match (shared, may) {
            (false, true) => {
                clipboard.open(false);
                ready.notify_one();
                if animations.is_none() {
                    animations = animations::Off::new().inspect_err(|e| warn!("{e:#}")).ok();
                }
            }
            (true, true) => clipboard.poll(true),
            (true, false) => clipboard.close(),
            (false, false) => {}
        }
        shared = may;
    }
}

#[cfg(test)]
mod tests {
    use super::not_allowed;

    #[test]
    fn names_what_system_settings_must_allow() {
        assert_eq!(not_allowed(true, true), None);
        let control = not_allowed(true, false).unwrap();
        assert!(control.contains("not allowed under Accessibility."));
        assert!(!control.contains("Recording"));
        let record = not_allowed(false, true).unwrap();
        assert!(record.contains("not allowed under Screen & System Audio Recording."));
        assert!(!record.contains("Accessibility"));
        let both = not_allowed(false, false).unwrap();
        assert!(both.contains("Screen & System Audio Recording and Accessibility"));
        assert!(both.contains("Porthole Host"));
        assert!(both.contains("Privacy & Security"));
    }
}
