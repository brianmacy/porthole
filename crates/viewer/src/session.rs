//! Connects to the host, again and again, and paints what arrives.

use std::{net::SocketAddr, path::PathBuf, sync::Arc, time::Duration};

use anyhow::{Context, Result, anyhow, bail};
use engine::Receiver;
use mac_sys::window::{Event, Painter, Window};
use mux::{HOST_NAME, Keys, Side, Transport};
use proto::{FromViewer, Size, ToViewer, Update, VERSION};
use quinn::{Connection, Endpoint, SendStream};
use serde::Deserialize;
use tokio::{
    net::lookup_host,
    sync::{Mutex, mpsc, watch},
    task::spawn_blocking,
    time::{sleep, timeout},
};
use tracing::{debug, enabled, info, warn};

const RETRY: Duration = Duration::from_secs(1);
/// The window counts as resized when its size has not changed for this long.
const RESIZED: Duration = Duration::from_millis(300);
/// For telling the host that we leave.
const FAREWELL: Duration = Duration::from_millis(500);
/// Updates between the network and the painter. The host waits for the painter long before this many.
const WAITING: usize = 64;
/// Same as the host's.
const FINGERPRINT_EVERY: u64 = 100;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Name or address, and port.
    host: String,
    /// Holds viewer.key, viewer.pem and host.pem.
    keys: PathBuf,
    transport: Transport,
}

enum End {
    Resized,
    Closed,
}

/// Returns when the user closes the window.
pub async fn run(
    config: Config,
    window: Window,
    painter: Painter,
    mut events: watch::Receiver<Event>,
) -> Result<()> {
    let keys = Keys::load(&config.keys, Side::Viewer)?;
    let mut endpoint = Endpoint::client(SocketAddr::from(([0, 0, 0, 0], 0)))?;
    endpoint.set_default_client_config(mux::viewer_config(keys, &config.transport)?);
    let painter = Arc::new(Mutex::new(painter));
    loop {
        events.mark_unchanged();
        let size = wanted(&window)?;
        window.set_title(&format!("{}: connecting", config.host));
        let session = async {
            let connection = connect(&endpoint, &config.host).await?;
            let result = show(&connection, size, &window, &painter, &config.host).await;
            connection.close(0_u8.into(), b"");
            result
        };
        let end = tokio::select! {
            result = session => Err(result.err().unwrap_or_else(|| anyhow!("the session ended"))),
            end = changes(&window, size, events.clone()) => Ok(end),
        };
        match end {
            // Dropping the session has closed the connection.
            Ok(End::Resized) => {}
            Ok(End::Closed) => break,
            Err(e) => {
                warn!("{e:#}");
                window.set_title(&format!("{}: {e}", config.host));
                if *events.borrow() == Event::Closed {
                    break;
                }
                sleep(RETRY).await;
            }
        }
    }
    endpoint.close(0_u8.into(), b"the viewer has quit");
    // The host notices by itself if this does not arrive.
    let _ = timeout(FAREWELL, endpoint.wait_idle()).await;
    Ok(())
}

/// The screen that fits the window exactly.
fn wanted(window: &Window) -> Result<Size> {
    let (width, height) = window.pixels();
    let even = |pixels: f64, min: u16, max: usize| {
        let max = u16::try_from(max).unwrap_or(u16::MAX);
        (pixels as u16).clamp(min, max) & !1
    };
    let size = Size::new(
        even(width, Size::MIN.width() as u16, Size::MAX.width()),
        even(height, Size::MIN.height() as u16, Size::MAX.height()),
    )?;
    Ok(size)
}

/// Waits until the user closes the window or gives it a lasting new size.
async fn changes(window: &Window, size: Size, mut events: watch::Receiver<Event>) -> End {
    loop {
        if *events.borrow_and_update() == Event::Closed || events.changed().await.is_err() {
            return End::Closed;
        }
        while let Ok(Ok(())) = timeout(RESIZED, events.changed()).await {
            if *events.borrow_and_update() == Event::Closed {
                return End::Closed;
            }
        }
        if wanted(window).is_ok_and(|now| now != size) {
            return End::Resized;
        }
    }
}

async fn connect(endpoint: &Endpoint, host: &str) -> Result<Connection> {
    let address = lookup_host(host)
        .await
        .with_context(|| format!("cannot find {host}"))?
        .find(SocketAddr::is_ipv4)
        .context("the host has no IPv4 address")?;
    let connection = endpoint.connect(address, HOST_NAME)?.await?;
    Ok(connection)
}

async fn show(
    connection: &Connection,
    size: Size,
    window: &Window,
    painter: &Arc<Mutex<Painter>>,
    host: &str,
) -> Result<()> {
    let (mut to_host, mut from_host) = connection.open_bi().await?;
    let hello = FromViewer::Hello {
        version: VERSION,
        size,
    };
    mux::write(&mut to_host, &hello).await?;
    let size = match mux::read(&mut from_host).await? {
        ToViewer::Welcome { size } => size,
        ToViewer::Goodbye { reason } => bail!(reason),
        ToViewer::Update(_) => bail!("the host sent a picture too early"),
    };
    info!(width = size.width(), height = size.height(), rtt = ?connection.rtt(), "showing");
    window.set_title(host);

    let (to_painter, updates) = mpsc::channel(WAITING);
    let (shown, confirmations) = mpsc::unbounded_channel();
    let painting = spawn_blocking({
        let painter = painter.clone();
        move || paint(size, &mut painter.blocking_lock(), updates, &shown)
    });
    let incoming = async move {
        loop {
            match mux::read(&mut from_host).await? {
                ToViewer::Update(update) => {
                    if to_painter.send(update).await.is_err() {
                        // The painter says why.
                        return Ok(());
                    }
                }
                ToViewer::Goodbye { reason } => bail!(reason),
                ToViewer::Welcome { .. } => bail!("the host said welcome twice"),
            }
        }
    };
    let result: Result<()> = tokio::select! {
        result = incoming => result,
        result = confirm(&mut to_host, confirmations) => result,
    };
    painting.await?.and(result)
}

async fn confirm(to_host: &mut SendStream, mut shown: mpsc::UnboundedReceiver<u64>) -> Result<()> {
    while let Some(sequence) = shown.recv().await {
        mux::write(to_host, &FromViewer::Shown { sequence }).await?;
    }
    Ok(())
}

/// Applies updates until there are no more. Skips ahead when several are waiting.
fn paint(
    size: Size,
    painter: &mut Painter,
    mut updates: mpsc::Receiver<Update>,
    shown: &mpsc::UnboundedSender<u64>,
) -> Result<()> {
    let mut receiver = Receiver::new(size)?;
    painter.start(size.width(), size.height())?;
    while let Some(first) = updates.blocking_recv() {
        let mut next = Some(first);
        let mut last = 0;
        while let Some(update) = next {
            let areas = receiver.apply(&update.body)?;
            let picture = receiver.picture();
            for area in &areas {
                painter.upload(
                    (area.x, area.y),
                    (area.width, area.height),
                    picture.from(area),
                    picture.stride(),
                )?;
            }
            last = update.sequence;
            if last.is_multiple_of(FINGERPRINT_EVERY) && enabled!(tracing::Level::DEBUG) {
                debug!(sequence = last, fingerprint = picture.fingerprint());
            }
            next = updates.try_recv().ok();
        }
        if !painter.present()? {
            debug!("the window is not visible");
        }
        if shown.send(last).is_err() {
            return Ok(());
        }
    }
    Ok(())
}
