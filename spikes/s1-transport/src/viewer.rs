//! The viewer: ordinary sockets through the Tailscale app, so it measures what the host delivers.

use std::{
    collections::HashSet,
    io::{ErrorKind, Read},
    net::{SocketAddr, TcpStream, ToSocketAddrs, UdpSocket},
    thread,
    time::{Duration, Instant},
};

use serde::Deserialize;

use crate::{
    Failure, log,
    wire::{Blast, MAX_DATAGRAM, Message},
};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    host: String,
    reply_timeout_ms: u64,
    rtt: Echoes,
    loss: Loss,
    tcp_seconds: u64,
    watch: Echoes,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Echoes {
    pub packets_per_second: u32,
    pub seconds: u32,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Loss {
    pub mbits: Vec<u32>,
    pub seconds: u32,
    pub datagram_bytes: u32,
}

pub fn run(config: &Config, test: &str) -> Result<(), Failure> {
    let host = config
        .host
        .to_socket_addrs()
        .map_err(|e| format!("{}: {e}", config.host))?
        .find(SocketAddr::is_ipv4)
        .ok_or("the host has no IPv4 address")?;
    let socket = UdpSocket::bind(("0.0.0.0", 0))?;
    socket.connect(host)?;
    let timeout = Duration::from_millis(config.reply_timeout_ms);
    socket.set_read_timeout(Some(timeout))?;
    match test {
        "who" => who_am_i(&socket),
        "rtt" => rtt(&socket, &config.rtt, timeout),
        "loss" => config
            .loss
            .mbits
            .iter()
            .try_for_each(|mbits| loss(&socket, *mbits, &config.loss)),
        "tcp" => tcp(host, Duration::from_secs(config.tcp_seconds)),
        "watch" => watch(&socket, &config.watch, timeout),
        _ => Err(format!("unknown test {test}").into()),
    }
}

/// One datagram, or `None` if none arrived in time.
fn receive<'a>(socket: &UdpSocket, buffer: &'a mut [u8]) -> Result<Option<&'a [u8]>, Failure> {
    match socket.recv(buffer) {
        Ok(size) => Ok(Some(&buffer[..size])),
        Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => Ok(None),
        // The host is gone for now; it counts as no answer.
        Err(e) if is_network_error(e.kind()) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn who_am_i(socket: &UdpSocket) -> Result<(), Failure> {
    socket.send(&Message::WhoAmI.encode())?;
    let mut buffer = [0; MAX_DATAGRAM];
    let reply = receive(socket, &mut buffer)?.ok_or("no answer: refused or unreachable")?;
    println!("{}", String::from_utf8_lossy(reply));
    Ok(())
}

/// Sends echoes at a steady pace from another thread. Returns how long each took, in order of
/// arrival, with the time it arrived.
fn echoes(
    socket: &UdpSocket,
    plan: &Echoes,
    timeout: Duration,
) -> Result<(u64, Vec<(Instant, Duration)>), Failure> {
    let total = u64::from(plan.packets_per_second) * u64::from(plan.seconds);
    let gap = Duration::from_secs(1) / plan.packets_per_second;
    let started = Instant::now();
    let due = |sequence: u64| started + gap.mul_f64(sequence as f64);
    let end = due(total) + timeout;
    let sender = socket.try_clone()?;
    thread::scope(|scope| {
        let sending = scope.spawn(move || -> std::io::Result<()> {
            for sequence in 0..total {
                thread::sleep(due(sequence).saturating_duration_since(Instant::now()));
                // Padded to the size of a small input message.
                let mut datagram = Message::Echo { sequence }.encode();
                datagram.resize(64, 0);
                match sender.send(&datagram) {
                    // The network is down; the missing reply counts as a loss.
                    Err(e) if is_network_error(e.kind()) => {}
                    result => drop(result?),
                }
            }
            Ok(())
        });
        let mut replies = Vec::new();
        let mut seen = HashSet::new();
        let mut buffer = [0; MAX_DATAGRAM];
        while Instant::now() < end && seen.len() as u64 != total {
            let Some(datagram) = receive(socket, &mut buffer)? else {
                continue;
            };
            let now = Instant::now();
            if let Some(Message::Echo { sequence }) = Message::decode(datagram)
                && seen.insert(sequence)
            {
                replies.push((now, now.saturating_duration_since(due(sequence))));
            }
        }
        sending.join().map_err(|_| "the sender panicked")??;
        Ok((total, replies))
    })
}

fn is_network_error(kind: ErrorKind) -> bool {
    matches!(
        kind,
        ErrorKind::HostUnreachable
            | ErrorKind::NetworkUnreachable
            | ErrorKind::NetworkDown
            | ErrorKind::ConnectionRefused
            | ErrorKind::AddrNotAvailable
    )
}

fn rtt(socket: &UdpSocket, plan: &Echoes, timeout: Duration) -> Result<(), Failure> {
    let (total, replies) = echoes(socket, plan, timeout)?;
    let mut times: Vec<_> = replies.iter().map(|r| r.1).collect();
    times.sort_unstable();
    println!(
        "rtt ms: p50={:.2} p95={:.2} p99={:.2} max={:.2}; lost {} of {total}",
        millis(percentile(&times, 50)),
        millis(percentile(&times, 95)),
        millis(percentile(&times, 99)),
        millis(percentile(&times, 100)),
        total - times.len() as u64,
    );
    Ok(())
}

/// Nearest-rank percentile of sorted values.
pub fn percentile(sorted: &[Duration], percent: usize) -> Option<Duration> {
    let rank = (sorted.len() * percent).div_ceil(100);
    sorted.get(rank.saturating_sub(1)).copied()
}

pub fn millis(time: Option<Duration>) -> f64 {
    time.map_or(f64::NAN, |t| t.as_secs_f64() * 1000.0)
}

fn loss(socket: &UdpSocket, mbits: u32, plan: &Loss) -> Result<(), Failure> {
    let blast = Blast {
        kbits: mbits * 1000,
        millis: plan.seconds * 1000,
        datagram_bytes: plan.datagram_bytes,
    };
    socket.send(&Message::Blast(blast).encode())?;
    let mut received = 0_u64;
    let mut first = None;
    let mut last = Instant::now();
    let mut buffer = [0; MAX_DATAGRAM];
    let sent = loop {
        let datagram = receive(socket, &mut buffer)?.ok_or("the blast stopped arriving")?;
        match Message::decode(datagram) {
            Some(Message::Data { .. }) => {
                last = Instant::now();
                first.get_or_insert(last);
                received += 1;
            }
            Some(Message::Done { sent }) => break sent,
            _ => {}
        }
    };
    let due = blast.due(blast.millis.into());
    let seconds = first.map_or(f64::NAN, |f| last.duration_since(f).as_secs_f64());
    println!(
        "{mbits} Mbit/s: host sent {sent} of {due} due, lost {} ({:.3}%), received {:.1} Mbit/s",
        sent.saturating_sub(received),
        100.0 * sent.saturating_sub(received) as f64 / sent as f64,
        received as f64 * f64::from(plan.datagram_bytes) * 8.0 / seconds / 1e6,
    );
    // Let the repeated endings of this blast arrive before the next one starts.
    while receive(socket, &mut buffer)?.is_some() {}
    Ok(())
}

fn tcp(host: SocketAddr, length: Duration) -> Result<(), Failure> {
    let mut stream = TcpStream::connect(host)?;
    let mut buffer = vec![0; 256 * 1024];
    let mut bytes = 0_usize;
    let started = Instant::now();
    while started.elapsed() < length {
        let size = stream.read(&mut buffer)?;
        if size == 0 {
            return Err("the host closed the connection".into());
        }
        bytes += size;
    }
    let seconds = started.elapsed().as_secs_f64();
    println!("tcp: {:.1} Mbit/s", bytes as f64 * 8.0 / seconds / 1e6);
    Ok(())
}

/// Prints every gap in the replies, to time recovery after the network drops.
fn watch(socket: &UdpSocket, plan: &Echoes, timeout: Duration) -> Result<(), Failure> {
    log("watching; drop the host's network now");
    let started = Instant::now();
    let (total, replies) = echoes(socket, plan, timeout)?;
    let arrivals: Vec<_> = replies.iter().map(|r| r.0).collect();
    let end = started + Duration::from_secs(plan.seconds.into());
    for (from, length) in gaps(started, &arrivals, end) {
        println!(
            "no replies for {:.1} s, from {:.1} s after the start",
            length.as_secs_f64(),
            from.as_secs_f64()
        );
    }
    println!("{} of {total} answered", replies.len());
    Ok(())
}

/// Every silence over a second, including before the first reply and after the last: when it began,
/// counted from `started`, and how long it lasted.
fn gaps(started: Instant, arrivals: &[Instant], end: Instant) -> Vec<(Duration, Duration)> {
    let times = [&[started], arrivals, &[end]].concat();
    times
        .windows(2)
        .map(|pair| {
            let length = pair[1].saturating_duration_since(pair[0]);
            (pair[0].duration_since(started), length)
        })
        .filter(|(_, length)| *length > Duration::from_secs(1))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gaps_at_both_ends_count() {
        let started = Instant::now();
        let at = |seconds| started + Duration::from_secs(seconds);
        let seconds = |gaps: Vec<(Duration, Duration)>| -> Vec<_> {
            gaps.iter()
                .map(|(from, length)| (from.as_secs(), length.as_secs()))
                .collect()
        };

        assert_eq!(
            seconds(gaps(started, &[at(9), at(10), at(70), at(71)], at(75))),
            [(0, 9), (10, 60), (71, 4)]
        );
        assert_eq!(seconds(gaps(started, &[], at(5))), [(0, 5)]);
    }

    #[test]
    fn percentiles_use_nearest_rank() {
        let times: Vec<_> = (1..=200).map(Duration::from_millis).collect();
        assert_eq!(percentile(&times, 50), Some(Duration::from_millis(100)));
        assert_eq!(percentile(&times, 95), Some(Duration::from_millis(190)));
        assert_eq!(percentile(&times, 100), Some(Duration::from_millis(200)));
        assert_eq!(percentile(&times[..1], 50), Some(Duration::from_millis(1)));
        assert_eq!(percentile(&[], 50), None);
    }

    #[test]
    fn echoes_are_timed_and_losses_counted() {
        let host = UdpSocket::bind(("127.0.0.1", 0)).unwrap();
        let socket = UdpSocket::bind(("127.0.0.1", 0)).unwrap();
        socket.connect(host.local_addr().unwrap()).unwrap();
        let timeout = Duration::from_millis(200);
        socket.set_read_timeout(Some(timeout)).unwrap();
        let answering = thread::spawn(move || {
            let mut buffer = [0; MAX_DATAGRAM];
            for count in 0..50 {
                let (size, from) = host.recv_from(&mut buffer).unwrap();
                if count % 10 != 0 {
                    host.send_to(&buffer[..size], from).unwrap();
                }
            }
        });
        let plan = Echoes {
            packets_per_second: 100,
            seconds: 1,
        };
        let (total, replies) = echoes(&socket, &plan, timeout).unwrap();
        answering.join().unwrap();
        assert_eq!((total, replies.len()), (100, 45));
        assert!(replies.iter().all(|r| r.1 < timeout));
    }
}
