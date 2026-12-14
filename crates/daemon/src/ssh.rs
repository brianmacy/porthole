//! Hands SSH connections from the tailnet to macOS's own sshd, which launchd starts for each of them.

use std::{
    fs,
    future::pending,
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context, Result};
use serde::Deserialize;
use tailnet::TailnetListener;
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt, copy, split},
    net::UnixStream,
    sync::Semaphore,
};
use tracing::{error, info, warn};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub port: u16,
    /// Each connection to it gets an sshd.
    socket: PathBuf,
    /// Files with sshd's public keys.
    host_keys: Vec<PathBuf>,
    max_connections: usize,
}

/// sshd's public keys, as Tailscale wants them.
pub fn host_keys(config: &Config) -> Result<Vec<String>> {
    let read = |path: &PathBuf| {
        let text = fs::read_to_string(path).with_context(|| path.display().to_string())?;
        // Without the comment, which names whoever made the key.
        let mut words = text.split_whitespace();
        let kind = words.next().context("the key file is empty")?;
        let key = words.next().context("the key file has no key")?;
        Ok(format!("{kind} {key}"))
    };
    config.host_keys.iter().map(read).collect()
}

/// Serves until the node stops accepting connections.
pub async fn serve(config: &Config, mut connections: TailnetListener) -> Result<()> {
    let room = Arc::new(Semaphore::new(config.max_connections));
    let socket: Arc<Path> = config.socket.as_path().into();
    loop {
        let (stream, from) = connections.accept().await?;
        let Ok(place) = room.clone().try_acquire_owned() else {
            warn!(%from, "too many SSH connections");
            continue;
        };
        info!(%from, "an SSH connection");
        let socket = socket.clone();
        tokio::spawn(async move {
            match relay(stream, &socket).await {
                Ok(()) => info!(%from, "the SSH connection ended"),
                Err(e) => error!(%from, "the SSH connection failed: {e:#}"),
            }
            drop(place);
        });
    }
}

/// Passes on bytes until sshd is done.
async fn relay(client: impl AsyncRead + AsyncWrite, socket: &Path) -> Result<()> {
    let name = || socket.display().to_string();
    let mut server = UnixStream::connect(socket).await.with_context(name)?;
    let (mut from_client, mut to_client) = split(client);
    let (mut from_server, mut to_server) = server.split();
    let requests = async {
        copy(&mut from_client, &mut to_server).await?;
        to_server.shutdown().await?;
        // sshd may still have something to say. The client's stream cannot be closed in one direction only, so it must
        // not end before sshd does.
        pending::<io::Result<u64>>().await
    };
    let result = tokio::select! {
        result = copy(&mut from_server, &mut to_client) => result,
        result = requests => result,
    };
    result?;
    Ok(to_client.flush().await?)
}

#[cfg(test)]
mod tests {
    use tokio::{
        io::{AsyncReadExt, duplex},
        net::UnixListener,
    };

    use super::*;

    #[tokio::test]
    async fn the_answer_arrives_even_if_the_client_has_finished() {
        let socket = std::env::temp_dir().join(format!("rdd-{}-ssh.sock", std::process::id()));
        let listener = UnixListener::bind(&socket).unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            stream.read_to_end(&mut request).await.unwrap();
            stream.write_all(&request).await.unwrap();
        });
        let (client, theirs) = duplex(100);
        let relay = tokio::spawn({
            let socket = socket.clone();
            async move { relay(theirs, &socket).await }
        });
        let (mut receive, mut send) = split(client);
        let sent = vec![7; 100_000];
        send.write_all(&sent).await.unwrap();
        send.shutdown().await.unwrap();
        let mut received = Vec::new();
        receive.read_to_end(&mut received).await.unwrap();
        assert!(received == sent);
        relay.await.unwrap().unwrap();
        server.await.unwrap();
        fs::remove_file(&socket).unwrap();
        // Nobody starts an sshd.
        assert!(super::relay(duplex(1).0, &socket).await.is_err());
    }
}
