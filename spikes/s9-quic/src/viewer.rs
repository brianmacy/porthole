//! The viewer: ordinary sockets through the Tailscale app.

use std::{
    net::SocketAddr,
    path::PathBuf,
    time::{Duration, Instant},
};

use quinn::{Connection, ConnectionError, Endpoint, crypto::rustls::HandshakeData};
use rustls::crypto::SupportedKxGroup;
use s1_transport::{
    Failure,
    host::Link,
    viewer::{Echoes, Loss, millis, percentile},
    wire::{Blast, MAX_DATAGRAM, Message},
};
use serde::Deserialize;
use tokio::{net::UdpSocket, time::timeout};

use crate::{
    host::Quic,
    session::{self, CLASSICAL, HOST_NAME, Keys, POST_QUANTUM, Side, Transport},
};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    raw: SocketAddr,
    quic: SocketAddr,
    keys: PathBuf,
    transport: Transport,
    connects: usize,
    reply_timeout_ms: u64,
    rtt: Echoes,
    loss: Loss,
    stream_megabytes: u64,
}

pub async fn run(config: &Config, test: &str) -> Result<(), Failure> {
    let wait = Duration::from_millis(config.reply_timeout_ms);
    match test {
        "connect" => connects(config).await,
        "refused" => refused(config).await,
        "rtt" => rtt(config, wait).await,
        "loss" => {
            let (_endpoint, connection) = connect(config).await?;
            for mbits in &config.loss.mbits {
                let raw = raw(config).await?;
                loss(&Path::Raw(raw), "raw ", *mbits, &config.loss, wait).await?;
                let quic = Path::Quic(Quic(connection.clone()));
                loss(&quic, "quic", *mbits, &config.loss, wait).await?;
            }
            Ok(())
        }
        "stream" => stream(config).await,
        _ => Err(format!("unknown test {test}").into()),
    }
}

async fn connect(config: &Config) -> Result<(Endpoint, Connection), Failure> {
    let keys = Keys::load(&config.keys, Side::Viewer)?;
    connect_with(config, keys, POST_QUANTUM).await
}

/// Connects and waits for a first answer, because the host checks our key last.
async fn connect_with(
    config: &Config,
    keys: Keys,
    key_exchange: &'static dyn SupportedKxGroup,
) -> Result<(Endpoint, Connection), Failure> {
    let mut endpoint = Endpoint::client(([0, 0, 0, 0], 0).into())?;
    endpoint.set_default_client_config(session::viewer_config(
        keys,
        &config.transport,
        key_exchange,
    )?);
    let connection = open(&endpoint, config.quic).await?;
    Ok((endpoint, connection))
}

pub async fn open(endpoint: &Endpoint, host: SocketAddr) -> Result<Connection, Failure> {
    let connection = endpoint.connect(host, HOST_NAME)?.await?;
    match (transfer(&connection, 0, 0).await, connection.close_reason()) {
        (Ok(()), _) => Ok(connection),
        (Err(_), Some(reason)) => Err(reason.into()),
        (Err(e), None) => Err(e),
    }
}

async fn raw(config: &Config) -> Result<UdpSocket, Failure> {
    let socket = UdpSocket::bind(("0.0.0.0", 0)).await?;
    socket.connect(config.raw).await?;
    Ok(socket)
}

async fn connects(config: &Config) -> Result<(), Failure> {
    let mut times = Vec::new();
    for attempt in 0..config.connects {
        let started = Instant::now();
        let (endpoint, connection) = connect(config).await?;
        times.push(started.elapsed());
        let details = connection
            .handshake_data()
            .and_then(|data| data.downcast::<HandshakeData>().ok())
            .ok_or("no handshake details")?;
        let group = details.negotiated_key_exchange_group;
        if group != POST_QUANTUM.name() {
            return Err(format!("the key exchange was {group:?}").into());
        }
        if attempt == 0 {
            let stats = connection.stats();
            println!(
                "{group:?}; sent {} bytes in {} packets, received {} in {}",
                stats.udp_tx.bytes,
                stats.udp_tx.datagrams,
                stats.udp_rx.bytes,
                stats.udp_rx.datagrams
            );
        }
        connection.close(0_u32.into(), b"done");
        endpoint.wait_idle().await;
    }
    print_times("connect to first answer", &mut times, config.connects);
    Ok(())
}

/// Both of these must fail.
async fn refused(config: &Config) -> Result<(), Failure> {
    let keys = || Keys::load(&config.keys, Side::Viewer);
    for (what, result) in [
        (
            "classical key exchange",
            connect_with(config, keys()?, CLASSICAL).await,
        ),
        (
            "unknown viewer key",
            connect_with(config, keys()?.with_unknown_key()?, POST_QUANTUM).await,
        ),
    ] {
        match result {
            Ok(_) => return Err(format!("{what} was accepted").into()),
            Err(e) if matches!(e.downcast_ref(), Some(ConnectionError::TimedOut)) => {
                return Err("no answer, so this shows nothing".into());
            }
            Err(e) => println!("{what}: refused, {e}"),
        }
    }
    Ok(())
}

fn print_times(what: &str, times: &mut [Duration], total: usize) {
    times.sort_unstable();
    println!(
        "{what} ms: p50={:.2} p95={:.2} p99={:.2} max={:.2}; {} of {total}",
        millis(percentile(times, 50)),
        millis(percentile(times, 95)),
        millis(percentile(times, 99)),
        millis(percentile(times, 100)),
        times.len(),
    );
}

/// The two ways to send the same datagrams.
enum Path {
    Raw(UdpSocket),
    Quic(Quic),
}

impl Path {
    async fn send(&self, message: Vec<u8>) -> Result<(), Failure> {
        match self {
            Self::Raw(socket) => drop(socket.send(&message).await?),
            Self::Quic(quic) => quic.send(message).await?,
        }
        Ok(())
    }

    /// `None` if nothing arrived in time.
    async fn receive(&self, wait: Duration) -> Result<Option<Message>, Failure> {
        let mut buffer = [0; MAX_DATAGRAM];
        let next = async {
            Ok::<_, Failure>(match self {
                Self::Raw(socket) => {
                    let size = socket.recv(&mut buffer).await?;
                    Message::decode(&buffer[..size])
                }
                Self::Quic(quic) => Message::decode(&quic.0.read_datagram().await?),
            })
        };
        match timeout(wait, next).await {
            Ok(message) => Ok(message?),
            Err(_) => Ok(None),
        }
    }
}

/// Sends the same echoes both ways at the same moments, so both see the same network.
async fn rtt(config: &Config, wait: Duration) -> Result<(), Failure> {
    let (_endpoint, connection) = connect(config).await?;
    let paths = [
        Path::Raw(raw(config).await?),
        Path::Quic(Quic(connection.clone())),
    ];
    let total = config.rtt.packets_per_second * config.rtt.seconds;
    let gap = Duration::from_secs(1) / config.rtt.packets_per_second;
    let started = Instant::now() + gap;
    let sending = async {
        for sequence in 0..total {
            tokio::time::sleep_until((started + gap * sequence).into()).await;
            let mut message = Message::Echo {
                sequence: sequence.into(),
            }
            .encode();
            message.resize(64, 0);
            // Take turns going first.
            let first = sequence as usize % 2;
            paths[first].send(message.clone()).await?;
            paths[1 - first].send(message).await?;
        }
        Ok::<_, Failure>(())
    };
    let replies = async |path: &Path| {
        let mut times = vec![None; total as usize];
        while let Some(message) = path.receive(wait).await? {
            if let Message::Echo { sequence } = message {
                let due = started + gap * u32::try_from(sequence)?;
                times[usize::try_from(sequence)?].get_or_insert(due.elapsed());
            }
        }
        Ok::<_, Failure>(times)
    };
    let (_, raw, quic) = tokio::try_join!(sending, replies(&paths[0]), replies(&paths[1]))?;
    let mut added: Vec<f64> = raw
        .iter()
        .zip(&quic)
        .filter_map(|(raw, quic)| Some(quic.as_ref()?.as_secs_f64() - raw.as_ref()?.as_secs_f64()))
        .map(|seconds| seconds * 1000.0)
        .collect();
    added.sort_unstable_by(f64::total_cmp);
    for (name, times) in [("raw  rtt", raw), ("quic rtt", quic)] {
        let mut times: Vec<_> = times.into_iter().flatten().collect();
        print_times(name, &mut times, total as usize);
    }
    if !added.is_empty() {
        println!(
            "added by quic, pair by pair, ms: p50={:.2} p95={:.2}",
            added[added.len() / 2],
            added[added.len() * 95 / 100]
        );
    }
    println!(
        "quic's own packets lost: {}",
        connection.stats().path.lost_packets
    );
    Ok(())
}

async fn loss(
    path: &Path,
    name: &str,
    mbits: u32,
    plan: &Loss,
    wait: Duration,
) -> Result<(), Failure> {
    let blast = Blast {
        kbits: mbits * 1000,
        millis: plan.seconds * 1000,
        datagram_bytes: plan.datagram_bytes,
    };
    path.send(Message::Blast(blast).encode()).await?;
    let (mut received, mut first, mut last) = (0_u64, None, Instant::now());
    let sent = loop {
        match path.receive(wait).await?.ok_or("the blast stopped")? {
            Message::Data { .. } => {
                last = Instant::now();
                first.get_or_insert(last);
                received += 1;
            }
            Message::Done { sent } => break sent,
            _ => {}
        }
    };
    let seconds = first.map_or(f64::NAN, |first| last.duration_since(first).as_secs_f64());
    println!(
        "{name} {mbits} Mbit/s: sent {sent} of {} due, lost {} ({:.3}%), received {:.1} Mbit/s",
        blast.due(blast.millis.into()),
        sent.saturating_sub(received),
        100.0 * sent.saturating_sub(received) as f64 / sent as f64,
        received as f64 * f64::from(plan.datagram_bytes) * 8.0 / seconds / 1e6,
    );
    // Let the repeated endings arrive before the next blast.
    while path.receive(wait).await?.is_some() {}
    Ok(())
}

async fn stream(config: &Config) -> Result<(), Failure> {
    let (_endpoint, connection) = connect(config).await?;
    let bytes = config.stream_megabytes * 1_000_000;
    for (name, download, upload) in [("host to viewer", bytes, 0), ("viewer to host", 0, bytes)] {
        let started = Instant::now();
        transfer(&connection, download, upload).await?;
        let seconds = started.elapsed().as_secs_f64();
        println!("{name}: {:.1} Mbit/s", bytes as f64 * 8.0 / seconds / 1e6);
    }
    Ok(())
}

/// Receives `download` bytes and sends `upload` bytes on a new stream. Checks both amounts.
pub async fn transfer(connection: &Connection, download: u64, upload: u64) -> Result<(), Failure> {
    let (mut send, mut receive) = connection.open_bi().await?;
    send.write_all(&download.to_le_bytes()).await?;
    let sending = async {
        let chunk = [0; 16 * 1024];
        let mut left = upload;
        while left > 0 {
            let size = chunk.len().min(left.try_into().unwrap_or(usize::MAX));
            send.write_all(&chunk[..size]).await?;
            left -= size as u64;
        }
        send.finish()?;
        Ok::<_, Failure>(())
    };
    let receiving = async {
        let mut size = 0_u64;
        let mut tail = Vec::new();
        while let Some(chunk) = receive.read_chunk(usize::MAX, true).await? {
            size += chunk.bytes.len() as u64;
            tail.extend_from_slice(&chunk.bytes[chunk.bytes.len().saturating_sub(8)..]);
            tail.drain(..tail.len().saturating_sub(8));
        }
        Ok::<_, Failure>((size, tail))
    };
    let (_, (size, tail)) = tokio::try_join!(sending, receiving)?;
    let confirmed = u64::from_le_bytes(tail.try_into().map_err(|_| "a short answer")?);
    if size != download + 8 || confirmed != upload {
        return Err(format!("received {size} bytes, the host received {confirmed}").into());
    }
    Ok(())
}
