//! Lets keys and clicks go one datagram over QUIC's congestion window. Priorities only decide what is sent next: once text or
//! pictures fill the window, even the most urgent stream waits for a confirmation, which takes a round trip.
//!
//! quinn sends as long as what is on its way and one more datagram fit the window, and what went over it is on its way too. So
//! however often [`Urgent::open`] is called, there is never more than one datagram over, and nothing else goes until there is room.

use std::{
    any::Any,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use quinn::{
    Connection,
    congestion::{Controller, ControllerFactory, ControllerMetrics, CubicConfig},
};

/// A connection is full when answers take this much longer than the quickest one.
const FULL: Duration = Duration::from_millis(40);
/// Or when more than one of so many bytes is lost.
const ONE_OF: u64 = 33;
/// What was lost longer ago than this many confirmed bytes counts half, and so on.
const MEMORY: u64 = 1 << 20;

/// Whether losses mean that the connection is full. On wireless networks a few are lost anyway, and going slower does not help.
#[derive(Clone, Default)]
struct Losses {
    arrived: u64,
    lost: u64,
    /// Whether datagrams wait somewhere in the network.
    waits: bool,
}

impl Losses {
    fn arrived(&mut self, bytes: u64, waits: bool) {
        self.arrived += bytes;
        self.waits = waits;
        if self.arrived > MEMORY {
            self.arrived /= 2;
            self.lost /= 2;
        }
    }

    /// `true` if the connection has to slow down because of these.
    fn lost(&mut self, bytes: u64) -> bool {
        self.lost += bytes;
        // As if a part of the memory had arrived before, so that the first loss does not count for much.
        self.waits || self.lost > (self.arrived + MEMORY / 4) / ONE_OF
    }
}

/// Says that something urgent is about to be written.
#[derive(Clone, Default)]
pub struct Urgent(Arc<AtomicBool>);

impl Urgent {
    /// That of `connection`, if it was set up with [`WithRoom`].
    pub fn on(connection: &Connection) -> Option<Self> {
        Self::of(connection.congestion_state())
    }

    fn of(controller: Box<dyn Controller>) -> Option<Self> {
        let stretched = controller.into_any().downcast::<Stretched>();
        stretched.ok().map(|it| it.urgent)
    }

    /// Makes room for one more datagram until the next confirmation arrives.
    pub fn open(&self) {
        // The connection's lock, which the write that follows takes, puts them in order.
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Makes quinn use its usual controller, but with room for what is urgent.
#[derive(Default)]
pub struct WithRoom(Arc<CubicConfig>);

impl ControllerFactory for WithRoom {
    fn build(self: Arc<Self>, now: Instant, mtu: u16) -> Box<dyn Controller> {
        Box::new(Stretched {
            inner: self.0.clone().build(now, mtu),
            mtu: mtu.into(),
            urgent: Urgent::default(),
            losses: Losses::default(),
        })
    }
}

struct Stretched {
    inner: Box<dyn Controller>,
    losses: Losses,
    mtu: u64,
    urgent: Urgent,
}

impl Controller for Stretched {
    fn on_sent(&mut self, now: Instant, bytes: u64, last_packet_number: u64) {
        self.inner.on_sent(now, bytes, last_packet_number);
    }

    fn on_ack(
        &mut self,
        now: Instant,
        sent: Instant,
        bytes: u64,
        app_limited: bool,
        rtt: &quinn_proto::RttEstimator,
    ) {
        self.losses.arrived(bytes, rtt.get() > rtt.min() + FULL);
        self.inner.on_ack(now, sent, bytes, app_limited, rtt);
    }

    fn on_end_acks(
        &mut self,
        now: Instant,
        in_flight: u64,
        app_limited: bool,
        largest: Option<u64>,
    ) {
        self.urgent.0.store(false, Ordering::Relaxed);
        self.inner.on_end_acks(now, in_flight, app_limited, largest);
    }

    fn on_congestion_event(
        &mut self,
        now: Instant,
        sent: Instant,
        is_persistent_congestion: bool,
        lost_bytes: u64,
    ) {
        // Without lost bytes, a router says that it is full.
        let full = lost_bytes == 0 || self.losses.lost(lost_bytes);
        if full || is_persistent_congestion {
            self.inner
                .on_congestion_event(now, sent, is_persistent_congestion, lost_bytes);
        }
    }

    fn on_mtu_update(&mut self, mtu: u16) {
        self.mtu = mtu.into();
        self.inner.on_mtu_update(mtu);
    }

    fn window(&self) -> u64 {
        let whole = self.inner.window();
        if self.urgent.0.load(Ordering::Relaxed) {
            whole + self.mtu
        } else {
            whole
        }
    }

    fn metrics(&self) -> ControllerMetrics {
        self.inner.metrics()
    }

    fn clone_box(&self) -> Box<dyn Controller> {
        Box::new(Self {
            inner: self.inner.clone_box(),
            mtu: self.mtu,
            urgent: self.urgent.clone(),
            losses: self.losses.clone(),
        })
    }

    fn initial_window(&self) -> u64 {
        self.inner.initial_window()
    }

    fn into_any(self: Box<Self>) -> Box<dyn Any> {
        self
    }
}

#[cfg(test)]
mod tests {
    use std::{env, fs, iter, net::SocketAddr, process};

    use quinn_proto::{ConnectionHandle, DatagramEvent, Dir, Endpoint, EndpointConfig, StreamId};

    use super::*;
    use crate::{HOST_NAME, Keys, Side, Transport, host_config, viewer_config};

    const MTU: usize = 1252;
    const VIEWER: SocketAddr =
        SocketAddr::new(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), 1);
    const HOST: SocketAddr =
        SocketAddr::new(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), 2);
    /// From one side to the other.
    const WAY: Duration = Duration::from_millis(10);

    type Datagram = Vec<u8>;

    /// quinn's part of one side, without a network and with a clock of ours.
    struct End {
        endpoint: Endpoint,
        connection: Option<(ConnectionHandle, quinn_proto::Connection)>,
        peer: SocketAddr,
    }

    impl End {
        fn connection(&mut self) -> &mut quinn_proto::Connection {
            &mut self.connection.as_mut().unwrap().1
        }

        fn sends(&mut self, now: Instant) -> Vec<Datagram> {
            let Some((handle, connection)) = &mut self.connection else {
                return Vec::new();
            };
            connection.handle_timeout(now);
            let mut all = Vec::new();
            loop {
                let mut datagrams = Vec::new();
                let Some(batch) = connection.poll_transmit(now, 10, &mut datagrams) else {
                    break;
                };
                let each = batch.segment_size.unwrap_or(batch.size);
                all.extend(datagrams.chunks(each).map(<[u8]>::to_vec));
            }
            while let Some(event) = connection.poll_endpoint_events() {
                if let Some(event) = self.endpoint.handle_event(*handle, event) {
                    connection.handle_event(event);
                }
            }
            all
        }

        fn gets(&mut self, now: Instant, datagram: &[u8]) {
            let mut answer = Vec::new();
            let event =
                self.endpoint
                    .handle(now, self.peer, None, None, datagram.into(), &mut answer);
            match event {
                Some(DatagramEvent::ConnectionEvent(_, event)) => {
                    self.connection().handle_event(event);
                }
                Some(DatagramEvent::NewConnection(incoming)) => {
                    let accepted = self.endpoint.accept(incoming, now, &mut answer, None);
                    self.connection = Some(accepted.ok().unwrap());
                }
                Some(DatagramEvent::Response(_)) | None => panic!("unexpected"),
            }
        }
    }

    /// A viewer that sends text and keys to its host.
    struct Link {
        now: Instant,
        viewer: End,
        host: End,
        text: StreamId,
        keys: StreamId,
        urgent: Urgent,
        /// What the viewer has sent, as long as the test keeps it from the host.
        on_its_way: Vec<Datagram>,
    }

    impl Link {
        /// With a window that has grown, and is full of text.
        fn full(test: &str) -> Self {
            let folder = env::temp_dir().join(format!("mux-window-{}-{test}", process::id()));
            let transport: Transport =
                serde_saphyr::from_str(&format!("mtu: {MTU}\nidle_timeout_ms: 10000\n")).unwrap();
            let host = host_config(Keys::open(&folder, Side::Host).unwrap(), &transport).unwrap();
            let keys = Keys::open(&folder, Side::Viewer).unwrap();
            fs::remove_dir_all(&folder).unwrap();

            let now = Instant::now();
            let end = |server, peer| End {
                endpoint: Endpoint::new(Arc::new(EndpointConfig::default()), server, false, None),
                connection: None,
                peer,
            };
            let mut viewer = end(None, HOST);
            let host = end(Some(Arc::new(host)), VIEWER);
            let config = viewer_config(&keys, None, &transport).unwrap();
            let connected = viewer
                .endpoint
                .connect(now, config, HOST, HOST_NAME)
                .unwrap();
            let urgent = Urgent::of(connected.1.congestion_state().clone_box()).unwrap();
            viewer.connection = Some(connected);
            let mut link = Self {
                now,
                viewer,
                host,
                text: StreamId::new(quinn_proto::Side::Client, Dir::Uni, 0),
                keys: StreamId::new(quinn_proto::Side::Client, Dir::Bi, 0),
                urgent,
                on_its_way: Vec::new(),
            };
            link.settle();
            let connection = link.viewer.connection();
            assert_eq!(connection.streams().open(Dir::Uni), Some(link.text));
            assert_eq!(connection.streams().open(Dir::Bi), Some(link.keys));
            connection.send_stream(link.text).set_priority(-2).unwrap();
            link.write_text(200_000);
            link.settle();
            link.write_text(1_000_000);
            // quinn spreads it over a round trip.
            link.sends(25);
            let (window, sent) = (link.window(), link.bytes());
            assert!(sent < window && window <= sent + MTU, "{sent} of {window}");
            assert!(window > 50 * MTU);
            link
        }

        fn write_text(&mut self, length: usize) {
            let mut stream = self.viewer.connection().send_stream(self.text);
            assert_eq!(stream.write(&vec![7; length]).unwrap(), length);
        }

        /// As the main lane does it.
        fn press_key(&mut self) {
            self.urgent.open();
            let mut stream = self.viewer.connection().send_stream(self.keys);
            assert_eq!(stream.write(b"key").unwrap(), 3);
        }

        /// How many keys the host has got.
        fn keys_arrived(&mut self) -> usize {
            let mut stream = self.host.connection().recv_stream(self.keys);
            let Ok(mut chunks) = stream.read(true) else {
                return 0;
            };
            let read = iter::from_fn(|| chunks.next(usize::MAX).ok().flatten());
            let length: usize = read.map(|it| it.bytes.len()).sum();
            let _ = chunks.finalize();
            length / 3
        }

        /// quinn's own, whatever is urgent.
        fn window(&mut self) -> usize {
            let metrics = self.viewer.connection().congestion_state().metrics();
            metrics.congestion_window as usize
        }

        fn bytes(&self) -> usize {
            self.on_its_way.iter().map(Vec::len).sum()
        }

        /// Everything the viewer may send within some milliseconds. Returns how many datagrams that is. After three round trips
        /// without an answer, quinn sends more to find out what was lost, whatever the window is.
        fn sends(&mut self, milliseconds: u32) -> usize {
            let before = self.on_its_way.len();
            for _ in 0..milliseconds {
                self.now += Duration::from_millis(1);
                self.on_its_way.extend(self.viewer.sends(self.now));
            }
            self.on_its_way.len() - before
        }

        /// The host gets these and confirms them, and the viewer hears of it, but sends nothing yet.
        fn arrive(&mut self, datagrams: &[Datagram]) {
            for datagram in datagrams {
                self.host.gets(self.now, datagram);
            }
            for answer in self.host.sends(self.now) {
                self.viewer.gets(self.now, &answer);
            }
        }

        /// Lets both sides talk until they have nothing more to say.
        fn settle(&mut self) {
            for _ in 0..200 {
                let mut sent = std::mem::take(&mut self.on_its_way);
                sent.extend(self.viewer.sends(self.now));
                let answers = self.host.sends(self.now);
                self.now += WAY;
                for datagram in sent {
                    self.host.gets(self.now, &datagram);
                }
                for datagram in answers {
                    self.viewer.gets(self.now, &datagram);
                }
            }
        }
    }

    #[test]
    fn a_key_goes_at_once_and_only_one_datagram_over_the_window() {
        let mut link = Link::full("over");
        let window = link.window();
        assert_eq!(link.sends(2), 0);
        link.press_key();
        assert_eq!(link.sends(2), 1);
        // More keys in the same round trip wait, and so does the text.
        for _ in 0..5 {
            link.press_key();
            assert_eq!(link.sends(2), 0);
        }
        assert_eq!(link.window(), window);
        assert!(link.bytes() > window && link.bytes() <= window + MTU);
        // It was the key that went.
        let over = link.on_its_way.pop().unwrap();
        link.arrive(&[over]);
        assert_eq!(link.keys_arrived(), 1);

        // From the next confirmation on, the window is quinn's again.
        assert_eq!(
            link.viewer.connection().congestion_state().window(),
            link.window() as u64
        );
        link.settle();
        assert_eq!(link.keys_arrived(), 5);
    }

    #[test]
    fn what_went_over_the_window_counts() {
        let mut link = Link::full("counts");
        link.press_key();
        assert_eq!(link.sends(2), 1);
        // The window grows by what is confirmed and fills up again, but no further.
        let two: Vec<_> = link.on_its_way.drain(..2).collect();
        link.arrive(&two);
        assert!(link.sends(25) > 0);
        let (window, sent) = (link.window(), link.bytes());
        assert!(sent < window && window <= sent + MTU, "{sent} of {window}");
    }

    #[test]
    fn a_single_loss_does_not_shrink_the_window() {
        let mut link = Link::full("single");
        let before = link.window();
        link.on_its_way.remove(0);
        let later: Vec<_> = link.on_its_way.drain(3..5).collect();
        link.arrive(&later);
        assert!(link.viewer.connection().stats().path.lost_packets > 0);
        assert!(link.window() >= before);
    }

    #[test]
    fn few_losses_count_only_while_something_waits() {
        const DATAGRAM: u64 = 1200;
        let mut losses = Losses::default();
        let mut slows = |every, waits| {
            (1..=10_000_u64).any(|number| {
                losses.arrived(DATAGRAM, waits);
                number.is_multiple_of(every) && losses.lost(DATAGRAM)
            })
        };
        assert!(!slows(100, false));
        assert!(slows(100, true));
        assert!(slows(20, false));
        // It forgets them.
        assert!(!slows(20_000, false));
        assert!(!slows(100, false));
    }

    #[test]
    fn a_key_waits_while_the_window_has_shrunk_below_what_is_on_its_way() {
        let mut link = Link::full("loss");
        let before = link.window();
        // The first ones are lost, which quinn sees once a later one is confirmed.
        link.on_its_way.drain(..10);
        let later: Vec<_> = link.on_its_way.drain(3..5).collect();
        link.arrive(&later);
        let window = link.window();
        assert!(window < before && link.bytes() > window + MTU);
        link.press_key();
        assert_eq!(link.sends(2), 0);

        // Once enough has arrived, the smaller window fills up, and a key goes over it as before.
        while link.bytes() + 5 * MTU > link.window() {
            let next: Vec<_> = link.on_its_way.drain(..2).collect();
            link.arrive(&next);
        }
        link.sends(25);
        let window = link.window();
        assert!(window < before && link.bytes() < window);
        link.press_key();
        assert_eq!(link.sends(2), 1);
        link.press_key();
        assert_eq!(link.sends(2), 0);
        assert!(link.bytes() > window && link.bytes() <= window + MTU);
        link.settle();
        assert_eq!(link.keys_arrived(), 3);
    }

    #[test]
    fn the_room_stays_when_the_connection_moves() {
        let now = Instant::now();
        let window = Arc::new(WithRoom::default()).build(now, 1200);
        let whole = window.window();
        let mut moved = window.clone_box();
        Urgent::of(moved.clone_box()).unwrap().open();
        assert_eq!(moved.window(), whole + 1200);
        moved.on_mtu_update(1000);
        assert_eq!(moved.window(), moved.metrics().congestion_window + 1000);
        moved.on_end_acks(now, 0, false, None);
        assert_eq!(moved.window(), moved.metrics().congestion_window);
    }
}
