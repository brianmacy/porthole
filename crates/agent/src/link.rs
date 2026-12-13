//! The connection to the daemon. Each one serves a single session.

use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use mac_sys::capture::{Capture, Captured, Event};
use proto::{FromAgent, Size, ToAgent, Update};
use serde::Deserialize;
use tokio::{
    net::{
        UnixStream,
        unix::{OwnedReadHalf, OwnedWriteHalf},
    },
    sync::mpsc::unbounded_channel,
    task::spawn_blocking,
    time::sleep,
};
use tracing::{debug, info};

use crate::{input::Player, pipeline::Pipeline, report::Report, screen::Screen};

/// How soon to try again after a problem, or while the daemon does not run.
const RETRY: Duration = Duration::from_secs(1);

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    socket: PathBuf,
    /// The only user whose daemon may see the screen.
    uid: u32,
}

/// Returns only when this program has been updated.
pub async fn run(config: crate::Config) -> Result<()> {
    let screen = Screen::new(config.screen);
    let program = std::env::current_exe()?;
    let version = || {
        std::fs::metadata(&program)
            .and_then(|file| file.modified())
            .ok()
    };
    let running = version();
    while version() == running {
        let started = Instant::now();
        match connect(&config.daemon).await {
            Ok(stream) => match session(stream, &screen, config.report_seconds).await {
                Ok(()) => info!("the session ended"),
                Err(e) => info!("the session ended: {e:#}"),
            },
            Err(e) => debug!("no daemon: {e:#}"),
        }
        // Be ready for the next viewer at once, unless nothing works.
        if started.elapsed() < RETRY {
            sleep(RETRY).await;
        }
    }
    info!("updated, starting again");
    Ok(())
}

async fn connect(config: &Config) -> Result<UnixStream> {
    let stream = UnixStream::connect(&config.socket).await?;
    let uid = stream.peer_cred()?.uid();
    ensure!(uid == config.uid, "the daemon runs as user {uid}");
    Ok(stream)
}

async fn session(stream: UnixStream, screen: &Screen, report_seconds: u64) -> Result<()> {
    let (mut from_daemon, mut to_daemon) = stream.into_split();
    let first = mux::read(&mut from_daemon).await;
    let ToAgent::Start { size } = first.context("the daemon closed the connection")? else {
        bail!("the daemon confirmed a picture before the session");
    };
    let pipeline = Arc::new(Pipeline::new(Report::new(report_seconds)));
    let capture = spawn_blocking({
        let (screen, pipeline) = (screen.clone(), pipeline.clone());
        move || {
            screen.start(size, move |event| match event {
                Event::Frame(picture) => pipeline.show(picture),
                Event::Stopped(e) => pipeline.end(Err(e.context("macOS stopped the capture"))),
            })
        }
    })
    .await?;
    let result = match capture {
        Ok((display, capture)) => {
            let mut player = Player::new(display, size);
            let result = pictures(
                size,
                &pipeline,
                &mut player,
                &mut from_daemon,
                &mut to_daemon,
            )
            .await;
            let result = result.and(player.release());
            // It may already have stopped by itself, which `result` says.
            let stopped = spawn_blocking(move || Capture::stop(capture)).await?;
            result.and(stopped)
        }
        Err(e) => Err(e),
    };
    let screen = screen.clone();
    spawn_blocking(move || screen.end()).await?;
    if let Err(e) = &result {
        let reason = format!("{e:#}");
        // The daemon may be gone, which is then the reason itself.
        if let Err(e) = mux::write(&mut to_daemon, &FromAgent::Failed { reason }).await {
            debug!("could not tell the daemon: {e}");
        }
    }
    result
}

async fn pictures(
    size: Size,
    pipeline: &Arc<Pipeline<Captured>>,
    player: &mut Player,
    from_daemon: &mut OwnedReadHalf,
    to_daemon: &mut OwnedWriteHalf,
) -> Result<()> {
    mux::write(to_daemon, &FromAgent::Started { size }).await?;
    let (send, mut updates) = unbounded_channel::<Update>();
    let worker = spawn_blocking({
        let pipeline = pipeline.clone();
        move || pipeline.run(size, &send)
    });
    let outgoing = async {
        while let Some(update) = updates.recv().await {
            mux::write(to_daemon, &FromAgent::Update(update)).await?;
        }
        // The worker has stopped and says why.
        Ok(())
    };
    let incoming = async {
        loop {
            match mux::read(from_daemon).await? {
                ToAgent::Shown { sequence, window } => pipeline.shown(sequence, window),
                ToAgent::Input(input) => player.play(input)?,
                ToAgent::Start { .. } => bail!("the daemon started twice"),
            }
        }
    };
    let result: Result<()> = tokio::select! {
        result = outgoing => result,
        result = incoming => result,
    };
    pipeline.end(Ok(()));
    worker.await?.and(result)
}
