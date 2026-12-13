//! Connects each viewer to the agent.

use std::{
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use anyhow::{Result, bail, ensure};
use proto::{FromAgent, FromViewer, Size, ToAgent, ToViewer, VERSION};
use quinn::{Connection, Endpoint, RecvStream, SendStream};
use tokio::time::timeout;
use tracing::{info, warn};

use crate::agent::Agents;

/// For the viewer's first message, and for the last one to arrive there.
const PATIENCE: Duration = Duration::from_secs(5);
/// An agent needs a moment to connect again after a session, and to create the screen.
const AGENT_PATIENCE: Duration = Duration::from_secs(10);

/// Serves viewers until the endpoint closes. A new viewer replaces the one before.
pub async fn serve(endpoint: Endpoint, agents: Arc<Agents>) -> Result<()> {
    let current: Arc<Mutex<Option<Connection>>> = Arc::default();
    while let Some(incoming) = endpoint.accept().await {
        let from = incoming.remote_address();
        let (agents, current) = (agents.clone(), current.clone());
        tokio::spawn(async move {
            let connection = match incoming.await {
                Ok(connection) => connection,
                Err(e) => return warn!(%from, "a viewer did not get in: {e}"),
            };
            info!(%from, "a viewer connected");
            let before = current
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .replace(connection.clone());
            if let Some(before) = before {
                before.close(1_u8.into(), b"another viewer connected");
            }
            match session(&connection, &agents).await {
                Ok(()) => info!(%from, "the session ended"),
                Err(e) => info!(%from, "the session ended: {e:#}"),
            }
            connection.close(0_u8.into(), b"the session ended");
        });
    }
    bail!("the tailnet connection has closed")
}

async fn session(connection: &Connection, agents: &Agents) -> Result<()> {
    let (mut to_viewer, mut from_viewer) = timeout(PATIENCE, connection.accept_bi()).await??;
    let result = match greet(&mut from_viewer).await {
        Ok(size) => pictures(connection, agents, size, &mut to_viewer, &mut from_viewer).await,
        Err(e) => Err(e),
    };
    if let Err(e) = &result
        && connection.close_reason().is_none()
    {
        let reason = e.to_string();
        mux::write(&mut to_viewer, &ToViewer::Goodbye { reason }).await?;
        to_viewer.finish()?;
        timeout(PATIENCE, to_viewer.stopped()).await??;
    }
    result
}

async fn greet(from_viewer: &mut RecvStream) -> Result<Size> {
    match timeout(PATIENCE, mux::read(from_viewer)).await?? {
        FromViewer::Hello { version, size } => {
            ensure!(
                version == VERSION,
                "the host speaks version {VERSION}, the viewer {version}"
            );
            Ok(size)
        }
        other => bail!("expected a hello, not {other:?}"),
    }
}

async fn pictures(
    connection: &Connection,
    agents: &Agents,
    size: Size,
    to_viewer: &mut SendStream,
    from_viewer: &mut RecvStream,
) -> Result<()> {
    let Ok(mut agent) = timeout(AGENT_PATIENCE, agents.next()).await else {
        bail!("nobody is logged in on the host, or the agent is not running");
    };
    let (mut from_agent, mut to_agent) = agent.split();
    mux::write(&mut to_agent, &ToAgent::Start { size }).await?;
    let size = match timeout(AGENT_PATIENCE, mux::read(&mut from_agent)).await?? {
        FromAgent::Started { size } => size,
        FromAgent::Failed { reason } => bail!(reason),
        FromAgent::Update(_) => bail!("the agent sent a picture too early"),
    };
    info!(width = size.width(), height = size.height(), "showing");
    mux::write(to_viewer, &ToViewer::Welcome { size }).await?;

    let updates = async {
        loop {
            match mux::read(&mut from_agent).await? {
                FromAgent::Update(update) => {
                    mux::write(to_viewer, &ToViewer::Update(update)).await?;
                }
                FromAgent::Failed { reason } => bail!(reason),
                FromAgent::Started { .. } => bail!("the agent started twice"),
            }
        }
    };
    let confirmations = async {
        loop {
            match mux::read(from_viewer).await? {
                FromViewer::Shown { sequence } => {
                    let window = connection.stats().path.cwnd;
                    let window = u32::try_from(window).unwrap_or(u32::MAX);
                    mux::write(&mut to_agent, &ToAgent::Shown { sequence, window }).await?;
                }
                FromViewer::Hello { .. } => bail!("the viewer said hello twice"),
            }
        }
    };
    tokio::select! {
        result = updates => result,
        result = confirmations => result,
    }
}
