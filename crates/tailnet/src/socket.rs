//! Lets quinn use a UDP socket of our Tailscale node, and drops what others than the allowed users send.

use std::{
    collections::HashMap,
    io::{self, IoSliceMut},
    net::{IpAddr, SocketAddr},
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    task::{Context, Poll, ready},
};

use bytes::Bytes;
use quinn::{
    AsyncUdpSocket, UdpPoller,
    udp::{RecvMeta, Transmit},
};
use tailscale::netstack::UdpSocket;
use tokio::sync::mpsc::{Receiver, Sender, channel, error::TrySendError};
use tracing::error;

use crate::gate::{Gate, Known};

type Datagram = (SocketAddr, Bytes);

/// Several datagrams for the same address, which QUIC hands over at once.
struct Batch {
    to: SocketAddr,
    contents: Bytes,
    /// How long each of them is. The last one may be shorter.
    each: usize,
}

impl Batch {
    fn new(transmit: &Transmit) -> Self {
        Self {
            to: transmit.destination,
            contents: Bytes::copy_from_slice(transmit.contents),
            each: transmit.segment_size.unwrap_or(transmit.contents.len()),
        }
    }

    fn datagrams(&self) -> impl Iterator<Item = &[u8]> {
        self.contents.chunks(self.each.max(1))
    }
}

/// How many datagrams quinn may hand over at once. It never does with more than this.
const AT_ONCE: usize = 10;

/// How many datagrams of one address wait while it is looked up. The first flight of a QUIC connection has fewer.
const HELD: usize = 16;
/// How many addresses are looked up at a time. The others have to send again.
const LOOKUPS: usize = 64;

/// Looks addresses up beside the stream of datagrams, so that a slow lookup holds up nobody else.
struct Door {
    gate: Gate,
    received: Sender<Datagram>,
    /// What waits for each lookup that runs.
    held: Mutex<HashMap<IpAddr, Vec<Datagram>>>,
}

impl Door {
    fn new(gate: Gate, received: Sender<Datagram>) -> Arc<Self> {
        Arc::new(Self {
            gate,
            received,
            held: Mutex::default(),
        })
    }

    fn held(&self) -> MutexGuard<'_, HashMap<IpAddr, Vec<Datagram>>> {
        // Every change is complete before anything can panic.
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Passes on what an allowed user sends. Returns false when nobody reads any more. Waits only if QUIC is slow. Meanwhile the
    /// node keeps what arrives, in a much larger buffer.
    async fn pass(self: &Arc<Self>, datagram: Datagram) -> bool {
        let ip = datagram.0.ip();
        let admitted = match self.gate.known(ip) {
            Known::Yes(admitted) => admitted,
            Known::Outdated(admitted) => {
                self.look_up(ip, None);
                admitted
            }
            Known::No => {
                self.look_up(ip, Some(datagram));
                return true;
            }
        };
        !admitted || self.received.send(datagram).await.is_ok()
    }

    /// Starts a lookup, unless one runs already, after which `datagram` is passed on if its sender may be heard.
    fn look_up(self: &Arc<Self>, ip: IpAddr, datagram: Option<Datagram>) {
        {
            let mut held = self.held();
            if let Some(waiting) = held.get_mut(&ip) {
                if waiting.len() < HELD {
                    waiting.extend(datagram);
                }
                return;
            }
            if held.len() >= LOOKUPS {
                return;
            }
            held.insert(ip, datagram.into_iter().collect());
        }
        let door = self.clone();
        tokio::spawn(async move {
            let admitted = door.gate.look_up(ip).await;
            let waiting = door.held().remove(&ip).unwrap_or_default();
            if admitted {
                for datagram in waiting {
                    if door.received.send(datagram).await.is_err() {
                        return;
                    }
                }
            }
        });
    }
}

/// Two tasks carry datagrams to and from the node, so quinn never waits for it.
#[derive(Debug)]
pub struct TailnetSocket {
    address: SocketAddr,
    outgoing: Sender<Batch>,
    incoming: Mutex<Receiver<Datagram>>,
}

impl TailnetSocket {
    pub(crate) fn new(socket: UdpSocket, gate: Gate, queue: usize) -> Self {
        let address = socket.local_addr();
        let socket = Arc::new(socket);
        let (this, mut to_send, received) = Self::with(address, queue);
        let sender = socket.clone();
        tokio::spawn(async move {
            while let Some(batch) = to_send.recv().await {
                for datagram in batch.datagrams() {
                    if let Err(e) = sender.send_to(batch.to, datagram).await {
                        return error!(%address, "sending failed: {e}");
                    }
                }
            }
        });
        let door = Door::new(gate, received);
        tokio::spawn(async move {
            loop {
                match socket.recv_from_bytes().await {
                    Ok(datagram) => {
                        if !door.pass(datagram).await {
                            return;
                        }
                    }
                    Err(e) => return error!(%address, "receiving failed: {e}"),
                }
            }
        });
        this
    }

    /// The socket, what it wants to send, and where to put what it receives. `queue` counts datagrams, in both directions: nothing
    /// urgent can overtake what waits here.
    fn with(address: SocketAddr, queue: usize) -> (Self, Receiver<Batch>, Sender<Datagram>) {
        let (outgoing, to_send) = channel((queue / AT_ONCE).max(1));
        let (received, incoming) = channel(queue);
        let this = Self {
            address,
            outgoing,
            incoming: Mutex::new(incoming),
        };
        (this, to_send, received)
    }
}

fn closed() -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "the tailnet socket has closed")
}

impl AsyncUdpSocket for TailnetSocket {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        Box::pin(Room {
            outgoing: self.outgoing.clone(),
            waiting: Mutex::new(None),
        })
    }

    fn try_send(&self, transmit: &Transmit) -> io::Result<()> {
        // Without a copy if there is no room.
        let room = self.outgoing.try_reserve().map_err(|e| match e {
            TrySendError::Full(()) => io::ErrorKind::WouldBlock.into(),
            TrySendError::Closed(()) => closed(),
        })?;
        room.send(Batch::new(transmit));
        Ok(())
    }

    fn poll_recv(
        &self,
        cx: &mut Context,
        buffers: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        let mut incoming = self.incoming.lock().unwrap_or_else(PoisonError::into_inner);
        let mut count = 0;
        for (buffer, meta) in buffers.iter_mut().zip(meta) {
            let (addr, datagram) = match incoming.poll_recv(cx) {
                Poll::Ready(Some(datagram)) => datagram,
                // The end is reported the next time.
                _ if count > 0 => break,
                Poll::Ready(None) => return Poll::Ready(Err(closed())),
                Poll::Pending => return Poll::Pending,
            };
            // QUIC agrees on a packet size, so a longer one is not for us; quinn drops what is cut off.
            let len = datagram.len().min(buffer.len());
            buffer[..len].copy_from_slice(&datagram[..len]);
            *meta = RecvMeta {
                addr,
                len,
                stride: len,
                ecn: None,
                dst_ip: None,
            };
            count += 1;
        }
        Poll::Ready(Ok(count))
    }

    fn max_transmit_segments(&self) -> usize {
        AT_ONCE
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        Ok(self.address)
    }
}

type Waiting = Pin<Box<dyn Future<Output = bool> + Send>>;

/// Wakes quinn when the outgoing queue has room again.
struct Room {
    outgoing: Sender<Batch>,
    waiting: Mutex<Option<Waiting>>,
}

impl std::fmt::Debug for Room {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Room").finish_non_exhaustive()
    }
}

impl UdpPoller for Room {
    fn poll_writable(self: Pin<&mut Self>, cx: &mut Context) -> Poll<io::Result<()>> {
        let room = self.get_mut();
        let waiting = room
            .waiting
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner);
        let outgoing = &room.outgoing;
        let has_room = ready!(
            waiting
                .get_or_insert_with(|| {
                    let outgoing = outgoing.clone();
                    Box::pin(async move { outgoing.reserve().await.is_ok() })
                })
                .as_mut()
                .poll(cx)
        );
        *waiting = None;
        Poll::Ready(if has_room { Ok(()) } else { Err(closed()) })
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::{sync::Notify, time::timeout};

    use super::*;

    const SOON: Duration = Duration::from_secs(5);

    fn from(last: u8) -> SocketAddr {
        ([100, 64, 0, last], 4500).into()
    }

    /// Alice is at .1, whose lookup waits for `answer`, and at .2. Nobody else is known.
    fn door(answer: Arc<Notify>) -> (Arc<Door>, Receiver<Datagram>) {
        let gate = Gate::new(
            Box::new(move |ip| {
                let answer = answer.clone();
                Box::pin(async move {
                    if ip == from(1).ip() {
                        answer.notified().await;
                    }
                    let known = ip == from(1).ip() || ip == from(2).ip();
                    Ok(known.then(|| "alice@example.com".to_owned()))
                })
            }),
            vec!["alice@example.com".to_owned()],
        );
        let (received, incoming) = channel(64);
        (Door::new(gate, received), incoming)
    }

    #[tokio::test]
    async fn a_slow_lookup_holds_up_nobody_else_and_loses_nothing() {
        let answer = Arc::new(Notify::new());
        let (door, mut incoming) = door(answer.clone());
        for number in 0..3 {
            assert!(door.pass((from(1), vec![number].into())).await);
        }
        assert!(door.pass((from(3), vec![9].into())).await);
        assert!(door.pass((from(2), vec![7].into())).await);
        let next = timeout(SOON, incoming.recv()).await.unwrap();
        assert_eq!(next, Some((from(2), vec![7].into())));
        answer.notify_one();
        for number in 0..3 {
            let next = timeout(SOON, incoming.recv()).await.unwrap();
            assert_eq!(next, Some((from(1), vec![number].into())));
        }
        assert_eq!(door.gate.known(from(3).ip()), Known::Yes(false));
        assert!(incoming.try_recv().is_err());
    }

    #[tokio::test]
    async fn strangers_cannot_fill_the_memory() {
        let (door, _incoming) = door(Arc::new(Notify::new()));
        for number in 0..100 {
            assert!(door.pass((from(1), vec![number].into())).await);
        }
        assert_eq!(door.held()[&from(1).ip()].len(), HELD);
    }

    #[tokio::test]
    async fn a_slow_reader_loses_nothing() {
        let (door, mut incoming) = door(Arc::new(Notify::new()));
        door.gate.look_up(from(2).ip()).await;
        let reader = async {
            for number in 0..200 {
                let next = timeout(SOON, incoming.recv()).await.unwrap();
                assert_eq!(next, Some((from(2), vec![number].into())));
            }
        };
        let sender = async {
            // More than there is room for.
            for number in 0..200 {
                assert!(door.pass((from(2), vec![number].into())).await);
            }
        };
        tokio::join!(sender, reader);
        drop(incoming);
        assert!(!door.pass((from(2), vec![0].into())).await);
    }

    /// Two of them with a perfect network in between.
    fn pair(queue: usize) -> [TailnetSocket; 2] {
        let (here, from_here, to_here) = TailnetSocket::with(from(1), queue);
        let (there, from_there, to_there) = TailnetSocket::with(from(2), queue);
        for (mut outgoing, received, sender) in [
            (from_here, to_there, from(1)),
            (from_there, to_here, from(2)),
        ] {
            tokio::spawn(async move {
                while let Some(batch) = outgoing.recv().await {
                    for datagram in batch.datagrams() {
                        let datagram = Bytes::copy_from_slice(datagram);
                        if received.send((sender, datagram)).await.is_err() {
                            return;
                        }
                    }
                }
            });
        }
        [here, there]
    }

    /// Real QUIC, with as much as a big picture needs.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn quic_loses_nothing_on_the_way() {
        const LENGTH: usize = 32 << 20;
        let folder = std::env::temp_dir().join(format!("tailnet-socket-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let keys = |side| mux::Keys::open(&folder, side).unwrap();
        let transport = serde_saphyr::from_str("mtu: 1252\nidle_timeout_ms: 10000\n").unwrap();
        let expected = keys(mux::Side::Host).identity();
        let server = mux::host_config(keys(mux::Side::Host), &transport).unwrap();
        let viewer = keys(mux::Side::Viewer);
        let client = mux::viewer_config(&viewer, Some(expected), &transport).unwrap();
        std::fs::remove_dir_all(&folder).unwrap();

        let endpoint = |server, socket| {
            let (config, runtime) = (quinn::EndpointConfig::default(), quinn::TokioRuntime);
            quinn::Endpoint::new_with_abstract_socket(config, server, socket, Arc::new(runtime))
        };
        let [here, there] = pair(64).map(Arc::new);
        let host = endpoint(Some(server), there).unwrap();
        let mac = endpoint(None, here).unwrap();
        let connecting = mac.connect_with(client, from(2), mux::HOST_NAME).unwrap();
        let accepting = async { host.accept().await.unwrap().await.unwrap() };
        let (connection, visit) = tokio::join!(connecting, accepting);
        let connection = connection.unwrap();
        let started = std::time::Instant::now();
        let send = async {
            let mut stream = visit.open_uni().await.unwrap();
            stream.write_all(&vec![7; LENGTH]).await.unwrap();
            stream.finish().unwrap();
        };
        let receive = async {
            let mut stream = connection.accept_uni().await.unwrap();
            stream.read_to_end(LENGTH).await.unwrap()
        };
        let ((), received) = tokio::join!(send, receive);
        let stats = visit.stats();
        println!(
            "{:?}, {} datagrams in {} batches",
            started.elapsed(),
            stats.udp_tx.datagrams,
            stats.udp_tx.ios
        );
        assert!(received.len() == LENGTH && received.iter().all(|byte| *byte == 7));
        assert_eq!(stats.path.lost_packets, 0);
        assert!(stats.udp_tx.ios < stats.udp_tx.datagrams / 2);
    }

    /// What waits here cannot be overtaken, so it must not become more when each batch does.
    #[tokio::test]
    async fn little_waits_for_the_node() {
        let (socket, _to_send, _received) = TailnetSocket::with(from(1), 64);
        let contents = [0; AT_ONCE * 1252];
        let transmit = Transmit {
            destination: from(2),
            ecn: None,
            contents: &contents,
            segment_size: Some(1252),
            src_ip: None,
        };
        let sent = (0..100).take_while(|_| socket.try_send(&transmit).is_ok());
        assert_eq!(sent.count() * AT_ONCE, 60);
    }
}
