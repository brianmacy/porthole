//! Lets quinn use a UDP socket of our Tailscale node, and drops what others than the allowed users send.

use std::{
    collections::HashMap,
    io::{self, IoSliceMut},
    net::{IpAddr, SocketAddr},
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    task::{Context, Poll, ready},
};

use anyhow::Result;
use bytes::Bytes;
use quinn::{
    AsyncUdpSocket, UdpPoller,
    udp::{RecvMeta, Transmit},
};
use tailscale::netstack::{Error, UdpSocket};
use tokio::sync::{
    Mutex as AsyncMutex,
    mpsc::{Receiver, Sender, channel, error::TrySendError},
};
use tracing::{error, warn};

use crate::{
    gate::{Gate, Known},
    is_gone,
};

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

    #[cfg(test)]
    fn datagrams(&self) -> impl Iterator<Item = &[u8]> {
        self.contents.chunks(self.each.max(1))
    }
}

/// How many datagrams quinn may hand over at once, which is never more than this, and how many the node may.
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
        // Nobody can be answered there, and QUIC would try.
        if datagram.0.port() == 0 {
            return true;
        }
        let ip = datagram.0.ip();
        let admitted = match self.gate.known(ip) {
            Known::Yes(admitted) => admitted,
            Known::Outdated(admitted) => {
                self.look_up(ip, None);
                admitted
            }
            Known::No => {
                // It may wait for long, and would keep the memory of all that came with it.
                let datagram = (datagram.0, Bytes::copy_from_slice(&datagram.1));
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

/// Opens the socket again on the node's new network stack, or tells why not.
pub(crate) type Rebind =
    Box<dyn Fn() -> Pin<Box<dyn Future<Output = Result<UdpSocket>> + Send>> + Send + Sync>;

/// Sends until nobody has anything to send any more.
async fn send_all(socket: &UdpSocket, to_send: &AsyncMutex<Receiver<Batch>>) -> Result<(), Error> {
    let mut to_send = to_send.lock().await;
    while let Some(Batch { to, contents, each }) = to_send.recv().await {
        match socket.send_many(to, contents, each).await {
            Ok(()) => {}
            // Only this one cannot be sent. The others can.
            Err(e @ Error::BadRequest(_)) => warn!(%to, "not sent: {e}"),
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Receives until nobody reads any more.
async fn receive_all(socket: &UdpSocket, door: &Arc<Door>) -> Result<(), Error> {
    loop {
        for datagram in socket.recv_many(AT_ONCE).await? {
            if !door.pass(datagram).await {
                return Ok(());
            }
        }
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
    /// If the node's network stack ends, `rebind` opens the socket on the new one. QUIC takes what is lost meanwhile for a loss
    /// on the way.
    pub(crate) fn new(mut socket: UdpSocket, rebind: Rebind, gate: Gate, queue: usize) -> Self {
        let address = socket.local_addr();
        let (this, to_send, received) = Self::with(address, queue);
        let to_send = Arc::new(AsyncMutex::new(to_send));
        let door = Door::new(gate, received);
        tokio::spawn(async move {
            loop {
                let shared = Arc::new(socket);
                let (sender, batches) = (shared.clone(), to_send.clone());
                let mut sending = tokio::spawn(async move { send_all(&sender, &batches).await });
                let ended = tokio::select! {
                    ended = receive_all(&shared, &door) => {
                        sending.abort();
                        ended
                    }
                    ended = &mut sending => match ended {
                        Ok(ended) => ended,
                        Err(e) => return error!(%address, "sending failed: {e}"),
                    },
                };
                match ended {
                    Ok(()) => return,
                    Err(e) if is_gone(&e) => {
                        error!(%address, "the node's network stack has ended; opening the socket on a new one");
                    }
                    Err(e) => return error!(%address, "the socket failed: {e}"),
                }
                socket = match rebind().await {
                    Ok(socket) => socket,
                    Err(e) => return error!(%address, "no new socket: {e:#}"),
                };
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
    use std::{net::Ipv4Addr, time::Duration};

    use anyhow::bail;
    use tokio::{sync::Notify, time::timeout};
    use ts_netstack_smoltcp::{
        WakingPipe,
        netcore::{self, HasChannel, NetstackControl},
        netsock::CreateSocket,
        piped,
    };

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
    async fn what_waits_keeps_no_other_memory() {
        let (door, _incoming) = door(Arc::new(Notify::new()));
        let whole = Bytes::from(vec![7; 100]);
        assert!(door.pass((from(1), whole.slice(..10))).await);
        assert_eq!(door.held()[&from(1).ip()].len(), 1);
        assert!(whole.is_unique());
    }

    #[tokio::test]
    async fn what_cannot_be_answered_is_not_heard() {
        let (door, mut incoming) = door(Arc::new(Notify::new()));
        door.gate.look_up(from(2).ip()).await;
        for port in [0, 4500] {
            let from = (from(2).ip(), port).into();
            assert!(door.pass((from, vec![1].into())).await);
        }
        assert_eq!(incoming.try_recv().unwrap().0.port(), 4500);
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

    const HOST: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(100, 64, 0, 9)), 4433);

    /// An IPv4 packet with a UDP datagram for [`HOST`].
    fn packet(from: SocketAddr, contents: &[u8]) -> Vec<u8> {
        let (IpAddr::V4(source), IpAddr::V4(host)) = (from.ip(), HOST.ip()) else {
            panic!("not IPv4");
        };
        let length = |headers: usize| u16::try_from(headers + contents.len()).unwrap();
        let mut packet = vec![0x45, 0];
        packet.extend(length(28).to_be_bytes());
        // Not in parts, for 64 routers at most, and with UDP.
        packet.extend([0, 0, 0x40, 0, 64, 17, 0, 0]);
        packet.extend(source.octets());
        packet.extend(host.octets());
        let words = packet
            .chunks(2)
            .map(|it| u32::from(it[0]) << 8 | u32::from(it[1]));
        let sum: u32 = words.sum();
        let checksum = !u16::try_from((sum & 0xffff) + (sum >> 16)).unwrap();
        packet[10..12].copy_from_slice(&checksum.to_be_bytes());
        packet.extend(from.port().to_be_bytes());
        packet.extend(HOST.port().to_be_bytes());
        packet.extend(length(8).to_be_bytes());
        // Without a checksum, which IPv4 allows.
        packet.extend([0, 0]);
        packet.extend(contents);
        packet
    }

    /// Our socket at [`HOST`] on a real network stack, and what is at the other end of that.
    async fn on_a_stack() -> (TailnetSocket, WakingPipe) {
        // As in config/daemon.yaml.
        let config = netcore::Config {
            udp_buffer_size: 1 << 20,
            udp_message_count: 1024,
            ..netcore::Config::default()
        };
        let (mut stack, network) = piped(config);
        let channel = stack.command_channel();
        tokio::spawn(async move { stack.run_tokio().await });
        channel.set_ips([HOST.ip()]).await.unwrap();
        let socket = channel.udp_bind(HOST).await.unwrap();
        let door = door(Arc::new(Notify::new())).0;
        let gate = Arc::into_inner(door).unwrap().gate;
        let rebind: Rebind = Box::new(|| Box::pin(async { bail!("this stack does not end") }));
        (TailnetSocket::new(socket, rebind, gate, 64), network)
    }

    /// Whether something is sent to `port`.
    async fn hears(network: &mut WakingPipe, port: u16) -> bool {
        let heard = async {
            loop {
                let packet = network.rx.recv_async().await.unwrap();
                if packet.as_ref()[22..24] == port.to_be_bytes() {
                    return;
                }
            }
        };
        timeout(Duration::from_secs(1), heard).await.is_ok()
    }

    /// Nobody can be answered at port 0, though a datagram can come from there.
    #[tokio::test]
    async fn an_answer_that_cannot_be_sent_does_not_stop_the_others() {
        let (socket, mut network) = on_a_stack().await;
        for port in [0, 4500] {
            let transmit = Transmit {
                destination: (from(2).ip(), port).into(),
                ecn: None,
                contents: b"hello",
                segment_size: None,
                src_ip: None,
            };
            socket.try_send(&transmit).unwrap();
        }
        assert!(hears(&mut network, 4500).await);
    }

    /// More than the node's buffer has room for at a time, and each batch ends with a shorter one.
    #[tokio::test]
    async fn batches_pass_the_node_whole_and_in_order() {
        const BATCHES: u8 = 200;
        let (socket, network) = on_a_stack().await;
        let WakingPipe { mut rx, tx } = network;
        let send = async {
            for number in 0..BATCHES {
                let transmit = Transmit {
                    destination: from(2),
                    ecn: None,
                    contents: &[number; 1000 * (AT_ONCE - 1) + 10],
                    segment_size: Some(1000),
                    src_ip: None,
                };
                while let Err(e) = socket.try_send(&transmit) {
                    assert_eq!(e.kind(), io::ErrorKind::WouldBlock);
                    tokio::task::yield_now().await;
                }
            }
        };
        let hear = async {
            for number in 0..BATCHES {
                for place in 1..=AT_ONCE {
                    let packet = timeout(SOON, rx.recv_async()).await.unwrap().unwrap();
                    let length = if place == AT_ONCE { 10 } else { 1000 };
                    assert_eq!(packet.as_ref()[28..], vec![number; length]);
                }
            }
        };
        tokio::join!(send, hear);
        // The other way.
        let mut buffer = [0; 2000];
        let mut next = async || {
            let mut meta = [RecvMeta::default()];
            let next = std::future::poll_fn(|cx| {
                socket.poll_recv(cx, &mut [IoSliceMut::new(&mut buffer)], &mut meta)
            });
            assert_eq!(timeout(SOON, next).await.unwrap().unwrap(), 1);
            assert_eq!(meta[0].addr, from(2));
            buffer[..meta[0].len].to_vec()
        };
        // Few wait until it is known who may be heard.
        tx.send_async(&packet(from(2), b"hello")).await;
        assert_eq!(next().await, b"hello");
        for number in 0..BATCHES {
            tx.send_async(&packet(from(2), &[number; 1000])).await;
        }
        for number in 0..BATCHES {
            assert_eq!(next().await, [number; 1000]);
        }
    }

    /// The same from outside, with QUIC, which answers whoever speaks another version of it.
    #[tokio::test]
    async fn a_datagram_from_port_0_does_not_silence_the_host() {
        let (socket, mut network) = on_a_stack().await;
        let folder = std::env::temp_dir().join(format!("tailnet-port-0-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let keys = mux::Keys::open(&folder, mux::Side::Host).unwrap();
        std::fs::remove_dir_all(&folder).unwrap();
        let transport = serde_saphyr::from_str("mtu: 1252\nidle_timeout_ms: 10000\n").unwrap();
        let server = mux::host_config(keys, &transport).unwrap();
        let _host = quinn::Endpoint::new_with_abstract_socket(
            quinn::EndpointConfig::default(),
            Some(server),
            Arc::new(socket),
            Arc::new(quinn::TokioRuntime),
        )
        .unwrap();
        // A long header with a version that nobody has, and two connection ids of 8 bytes.
        let mut hello = vec![0xc0, 0x0a, 0x0a, 0x0a, 0x0a, 8, 1, 2, 3, 4, 5, 6, 7, 8, 8];
        hello.resize(1200, 0);
        for port in [0, 4500] {
            let packet = packet((from(2).ip(), port).into(), &hello);
            network.tx.send_async(&packet).await;
        }
        assert!(hears(&mut network, 4500).await);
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
