//! Hands SSH connections from the tailnet to macOS's own sshd, which launchd starts for each of them.

use std::{
    collections::BTreeMap,
    fs,
    future::pending,
    io,
    net::IpAddr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};

use anyhow::{Context, Result};
use serde::Deserialize;
use tailnet::TailnetListener;
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt, copy, split},
    net::UnixStream,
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
    max_per_device: usize,
}

/// How many connections each device has.
#[derive(Default)]
struct Places(Mutex<BTreeMap<IpAddr, usize>>);

/// Room for one connection, until it is dropped.
struct Place {
    places: Arc<Places>,
    device: IpAddr,
}

impl Places {
    fn take(self: &Arc<Self>, device: IpAddr, config: &Config) -> Option<Place> {
        // Every change is complete before anything can panic.
        let mut taken = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let its_own = taken.get(&device).copied().unwrap_or(0);
        if its_own >= config.max_per_device
            || taken.values().sum::<usize>() >= config.max_connections
        {
            return None;
        }
        taken.insert(device, its_own + 1);
        Some(Place {
            places: self.clone(),
            device,
        })
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut taken = self.places.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(its_own) = taken.get_mut(&self.device) {
            *its_own -= 1;
            if *its_own == 0 {
                taken.remove(&self.device);
            }
        }
    }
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
    let places = Arc::new(Places::default());
    let socket: Arc<Path> = config.socket.as_path().into();
    loop {
        let (stream, from) = connections.accept().await?;
        let Some(place) = places.take(from.ip(), config) else {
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

    #[test]
    fn one_device_does_not_lock_out_the_others() {
        let config = Config {
            port: 22,
            socket: PathBuf::new(),
            host_keys: Vec::new(),
            max_connections: 3,
            max_per_device: 2,
        };
        let places = Arc::new(Places::default());
        let [a, b, c] = [1, 2, 3].map(|n| IpAddr::from([100, 64, 0, n]));
        let first = places.take(a, &config).unwrap();
        let _second = places.take(a, &config).unwrap();
        assert!(places.take(a, &config).is_none());
        let other = places.take(b, &config).unwrap();
        assert!(places.take(c, &config).is_none());
        drop(other);
        let _other = places.take(c, &config).unwrap();
        drop(first);
        let _first = places.take(a, &config).unwrap();
        assert_eq!(places.0.lock().unwrap().len(), 2);
    }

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
