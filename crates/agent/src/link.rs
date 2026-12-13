//! The connection to the daemon. Each one serves a single session.

use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use mac_sys::{
    capture::{Capture, Captured, Event},
    power::Awake,
};
use proto::{FromAgent, Size, ToAgent, Update};
use serde::Deserialize;
use tokio::{
    net::{
        UnixStream,
        unix::{OwnedReadHalf, OwnedWriteHalf},
    },
    sync::{mpsc::unbounded_channel, oneshot, watch},
    task::spawn_blocking,
    time::sleep,
};
use tracing::{debug, info};

use crate::{
    guard::{self, Deadline},
    input::Player,
    pipeline::Pipeline,
    report::Report,
    screen::Screen,
    seat::Seat,
};

/// How soon to try again after a problem, or while the daemon does not run.
const RETRY: Duration = Duration::from_secs(1);

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    socket: PathBuf,
    /// The only user whose daemon may see the screen.
    uid: u32,
}

/// Serves viewers while our session is on the screen. Returns only when this program has been updated.
pub async fn run(config: crate::Config) -> Result<()> {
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
    tokio::spawn(guard::lock_when_left(deadlines, seat.clone()));
    while version() == running {
        if !seat.is_ours()? {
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
                let seconds = config.report_seconds;
                match session(stream, &screen, &seat, &deadline, seconds).await {
                    Ok(()) => info!("the session ended"),
                    Err(e) => info!("the session ended: {e:#}"),
                }
            }
            Err(e) => debug!("no daemon: {e:#}"),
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
    deadline: &watch::Sender<Deadline>,
    report_seconds: u64,
) -> Result<()> {
    let (mut from_daemon, mut to_daemon) = stream.into_split();
    let first = tokio::select! {
        first = mux::read(&mut from_daemon) => first,
        left = seat.wait(false) => return left,
    };
    let ToAgent::Start {
        size,
        guarded,
        lock_after,
    } = first.context("the daemon closed the connection")?
    else {
        bail!("the daemon sent something else before the session");
    };
    deadline.send_replace(None);
    let mut grace = Duration::from_secs(lock_after.into());
    let result = show(
        size,
        guarded,
        screen,
        seat,
        Pipeline::new(Report::new(report_seconds)),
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
        if let Err(e) = mux::write(&mut to_daemon, &FromAgent::Failed { reason }).await {
            debug!("could not tell the daemon: {e}");
        }
    }
    result.map(|_| ())
}

/// Why a session ended without a problem.
enum End {
    /// The viewer's user has closed the window.
    Left,
    /// The worker or the display stopped without an error.
    Stopped,
}

async fn show(
    size: Size,
    guarded: bool,
    screen: &Screen,
    seat: &Seat,
    pipeline: Pipeline<Captured>,
    (from_daemon, to_daemon): (&mut OwnedReadHalf, &mut OwnedWriteHalf),
) -> Result<End> {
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
    let (display, guard) = spawn_blocking({
        let (screen, handler) = (screen.clone(), handler.clone());
        move || -> Result<_> {
            let display = screen.start(size)?;
            let guard = if guarded {
                guard::capture(display, handler)?
            } else {
                None
            };
            Ok((display, guard))
        }
    })
    .await??;

    let (opened, open) = oneshot::channel();
    // Runs until the session ends, and then stops the capture by dropping it.
    let capture = async {
        if let Some(guard) = guard {
            guard::unlocked().await?;
            spawn_blocking(move || Capture::stop(guard)).await??;
        }
        // The other side is gone only when the session ends.
        let _ = opened.send(());
        let (screen, handler) = (screen.clone(), handler());
        let _capture = spawn_blocking(move || screen.capture(display, handler)).await??;
        std::future::pending::<Result<End>>().await
    };
    let mut player = Player::new(display, size);
    let pictures = pictures(size, &pipeline, &mut player, open, from_daemon, to_daemon);
    let result = tokio::select! {
        result = pictures => result,
        result = capture => result,
        left = seat.wait(false) => left.and(Err(anyhow!("the screen went to another user"))),
    };
    pipeline.end(Ok(()));
    let released = player.release();
    let end = result?;
    released?;
    Ok(end)
}

async fn pictures(
    size: Size,
    pipeline: &Arc<Pipeline<Captured>>,
    player: &mut Player,
    open: oneshot::Receiver<()>,
    from_daemon: &mut OwnedReadHalf,
    to_daemon: &mut OwnedWriteHalf,
) -> Result<End> {
    mux::write(to_daemon, &FromAgent::Started { size }).await?;
    let (send, mut updates) = unbounded_channel::<Update>();
    let worker = spawn_blocking({
        let pipeline = pipeline.clone();
        move || pipeline.run(size, &send)
    });
    let outgoing = async {
        let mut open = Some(open);
        loop {
            let opened = async {
                match &mut open {
                    Some(open) => open.await,
                    None => std::future::pending().await,
                }
            };
            let message = tokio::select! {
                update = updates.recv() => match update {
                    Some(update) => FromAgent::Update(update),
                    // The worker has stopped and says why.
                    None => return Ok(End::Stopped),
                },
                result = opened => {
                    open = None;
                    // The capture failed, which ends the session too.
                    if result.is_err() { continue }
                    FromAgent::Open
                }
            };
            mux::write(to_daemon, &message).await?;
        }
    };
    let incoming = async {
        loop {
            match mux::read(from_daemon).await? {
                ToAgent::Shown { sequence } => pipeline.shown(sequence),
                ToAgent::Input(input) => player.play(input)?,
                ToAgent::Lock => return Ok(End::Left),
                ToAgent::Start { .. } => bail!("the daemon started twice"),
            }
        }
    };
    let result: Result<End> = tokio::select! {
        result = outgoing => result,
        result = incoming => result,
    };
    pipeline.end(Ok(()));
    worker.await?.and(result)
}
