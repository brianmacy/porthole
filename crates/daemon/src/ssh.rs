//! Hands SSH connections from the tailnet to macOS's own sshd, which launchd starts for each of them.

use std::{
    fs,
    future::pending,
    io,
    net::IpAddr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use anyhow::{Context, Result};
use serde::Deserialize;
use tailnet::TailnetListener;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, copy, split},
    net::UnixStream,
    sync::Notify,
    time::Instant,
};
use tracing::{Instrument, error, info, info_span, warn};

/// As much as tokio copies at a time.
const BUFFER: usize = 8 * 1024;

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
    /// A connection whose client has sent nothing for this long keeps its place only until a new one needs it.
    pub silent_after_seconds: u16,
}

/// One connection, for as long as sshd serves it.
struct Connection {
    device: IpAddr,
    /// When its client last sent anything. One that is there answers sshd's question each minute, see package/ssh.plist.
    heard: Mutex<Instant>,
    /// A new connection has taken its place.
    replaced: Notify,
}

impl Connection {
    fn hears(&self) {
        *self.heard.lock().unwrap_or_else(PoisonError::into_inner) = Instant::now();
    }

    fn silence(&self) -> Duration {
        let heard = self.heard.lock().unwrap_or_else(PoisonError::into_inner);
        heard.elapsed()
    }
}

/// The connections that there are.
#[derive(Default)]
struct Places(Mutex<Vec<Arc<Connection>>>);

/// Room for one connection, until it is dropped.
struct Place {
    places: Arc<Places>,
    connection: Arc<Connection>,
}

impl Places {
    /// If there is no room, the connection that has been silent the longest makes some, if it is silent for long enough: a Mac
    /// that slept has often connected again, and its old connections must not keep it out.
    fn take(self: &Arc<Self>, device: IpAddr, config: &Config) -> Option<Place> {
        // Every change is complete before anything can panic.
        let mut taken = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let its_own = |it: &Connection| it.device == device;
        let device_is_full = taken.iter().filter(|it| its_own(it)).count() >= config.max_per_device;
        if device_is_full || taken.len() >= config.max_connections {
            let limit = Duration::from_secs(config.silent_after_seconds.into());
            let (longest, _) = taken
                .iter()
                .enumerate()
                .filter(|(_, it)| its_own(it) || !device_is_full)
                .map(|(index, it)| (index, it.silence()))
                .filter(|(_, silence)| *silence >= limit)
                .max_by_key(|(_, silence)| *silence)?;
            taken.swap_remove(longest).replaced.notify_one();
        }
        let connection = Arc::new(Connection {
            device,
            heard: Mutex::new(Instant::now()),
            replaced: Notify::new(),
        });
        taken.push(connection.clone());
        Some(Place {
            places: self.clone(),
            connection,
        })
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut taken = self.places.0.lock().unwrap_or_else(PoisonError::into_inner);
        taken.retain(|it| !Arc::ptr_eq(it, &self.connection));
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
        tokio::spawn(serve_one(stream, socket.clone(), place).instrument(info_span!("ssh", %from)));
    }
}

/// Serves one connection until it ends, or until a new one takes its place.
async fn serve_one(client: impl AsyncRead + AsyncWrite, socket: Arc<Path>, place: Place) {
    let connection = &place.connection;
    tokio::select! {
        result = relay(client, &socket, || connection.hears()) => match result {
            Ok(()) => info!("the SSH connection ended"),
            Err(e) => error!("the SSH connection failed: {e:#}"),
        },
        () = connection.replaced.notified() => {
            info!("the SSH connection was silent, and made room for a new one");
        }
    }
}

/// Passes on bytes until sshd is done. Calls `heard` each time that the client has sent some.
async fn relay(client: impl AsyncRead + AsyncWrite, socket: &Path, heard: impl Fn()) -> Result<()> {
    let name = || socket.display().to_string();
    let mut server = UnixStream::connect(socket).await.with_context(name)?;
    let (mut from_client, mut to_client) = split(client);
    let (mut from_server, mut to_server) = server.split();
    let requests = async {
        let mut buffer = vec![0; BUFFER];
        loop {
            let length = from_client.read(&mut buffer).await?;
            if length == 0 {
                break;
            }
            heard();
            to_server.write_all(&buffer[..length]).await?;
        }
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
    use tokio::{io::duplex, net::UnixListener, time::advance};

    use super::*;

    const CONFIG: Config = Config {
        port: 22,
        socket: PathBuf::new(),
        host_keys: Vec::new(),
        max_connections: 3,
        max_per_device: 2,
        silent_after_seconds: 180,
    };
    const DEVICES: [IpAddr; 3] = {
        const fn device(n: u8) -> IpAddr {
            IpAddr::V4(std::net::Ipv4Addr::new(100, 64, 0, n))
        }
        [device(1), device(2), device(3)]
    };

    #[test]
    fn one_device_does_not_lock_out_the_others() {
        let (config, [a, b, c]) = (CONFIG, DEVICES);
        let places = Arc::new(Places::default());
        let first = places.take(a, &config).unwrap();
        let _second = places.take(a, &config).unwrap();
        assert!(places.take(a, &config).is_none());
        let other = places.take(b, &config).unwrap();
        assert!(places.take(c, &config).is_none());
        drop(other);
        let _other = places.take(c, &config).unwrap();
        drop(first);
        let _first = places.take(a, &config).unwrap();
        assert_eq!(places.0.lock().unwrap().len(), 3);
    }

    #[tokio::test(start_paused = true)]
    async fn silent_connections_make_room_and_live_ones_stay() {
        let (config, [a, b, c]) = (CONFIG, DEVICES);
        let places = Arc::new(Places::default());
        let slept = places.take(a, &config).unwrap();
        advance(Duration::from_secs(100)).await;
        let slept_later = places.take(a, &config).unwrap();
        advance(Duration::from_secs(79)).await;
        // Silent for 179 s and 79 s.
        assert!(places.take(a, &config).is_none());
        advance(Duration::from_secs(1)).await;
        let new = places.take(a, &config).unwrap();
        slept.connection.replaced.notified().await;
        // Only the longest silent one had to go, and it does not take the new one's room along.
        drop(slept);
        assert!(places.take(a, &config).is_none());

        // All places are taken, and one of `a` is silent for long enough. That one serves `c`.
        advance(Duration::from_secs(100)).await;
        let live = places.take(b, &config).unwrap();
        advance(Duration::from_secs(100)).await;
        new.connection.hears();
        live.connection.hears();
        let _other = places.take(c, &config).unwrap();
        slept_later.connection.replaced.notified().await;
        assert!(places.take(c, &config).is_none());
        assert_eq!(places.0.lock().unwrap().len(), 3);
    }

    /// A client whose Mac sleeps says nothing, and one that is there answers sshd.
    #[tokio::test]
    async fn a_client_that_slept_can_connect_again() {
        let socket = std::env::temp_dir().join(format!("rdd-{}-places.sock", std::process::id()));
        let listener = UnixListener::bind(&socket).unwrap();
        let places = Arc::new(Places::default());
        let connect = || {
            let (client, theirs) = duplex(100);
            let place = places.take(DEVICES[0], &CONFIG)?;
            let task = tokio::spawn(serve_one(theirs, socket.clone().into(), place));
            Some((client, task))
        };
        let (mut answers, first) = connect().unwrap();
        let (mut sleeps, second) = connect().unwrap();
        let mut sshds = Vec::new();
        for _ in 0..2 {
            sshds.push(listener.accept().await.unwrap().0);
        }
        assert!(connect().is_none());
        let limit = Duration::from_secs(CONFIG.silent_after_seconds.into());
        for connection in places.0.lock().unwrap().iter() {
            *connection.heard.lock().unwrap() -= limit;
        }
        answers.write_all(b"here").await.unwrap();
        sshds[0].read_exact(&mut [0; 4]).await.unwrap();
        let _third = connect().unwrap();
        second.await.unwrap();
        // Its client is told, if it ever comes back.
        assert_eq!(sleeps.read(&mut [0]).await.unwrap(), 0);
        answers.write_all(b"here").await.unwrap();
        sshds[0].read_exact(&mut [0; 4]).await.unwrap();
        assert!(!first.is_finished());
        fs::remove_file(&socket).unwrap();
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
            async move { relay(theirs, &socket, || ()).await }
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
        assert!(super::relay(duplex(1).0, &socket, || ()).await.is_err());
    }
}
