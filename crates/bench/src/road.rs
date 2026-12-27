//! A network between viewer and host that has a speed, a delay and losses. It forwards datagrams on this Mac.

use std::{
    net::{Ipv4Addr, SocketAddr},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use anyhow::Result;
use tokio::{
    net::UdpSocket,
    sync::mpsc::{UnboundedSender, unbounded_channel},
    time::{Instant, sleep_until},
};

/// The longest that a datagram waits in the queue of a router. What would wait longer is lost.
const QUEUE: Duration = Duration::from_millis(100);
/// Larger than any datagram on a tailnet.
const LARGEST: usize = 2048;

/// What the network is like, in both directions.
#[derive(Debug, Clone, Copy)]
pub struct Road {
    /// Bytes per second.
    pub speed: f64,
    /// For each direction.
    pub delay: Duration,
    /// Every so many-th datagram is lost. 0 loses none.
    pub loses_every: u64,
}

/// Bytes per second, which can change while it is used.
#[derive(Clone)]
pub(crate) struct Speed(Arc<AtomicU64>);

impl Speed {
    pub(crate) fn set(&self, speed: f64) {
        self.0.store(speed as u64, Ordering::Relaxed);
    }
}

/// One direction.
struct Lane {
    road: Road,
    speed: Speed,
    /// When everything has left that arrived until now.
    free: Instant,
    count: u64,
    send: UnboundedSender<(Instant, Vec<u8>)>,
}

impl Lane {
    fn drive(&mut self, datagram: &[u8]) {
        self.count += 1;
        let now = Instant::now();
        let starts = self.free.max(now);
        // Not at a fixed distance, which could always hit the same kind of datagram.
        let shifted = self.count + self.count / 7;
        let lost = self.road.loses_every > 0 && shifted.is_multiple_of(self.road.loses_every);
        if lost || starts - now > QUEUE {
            return;
        }
        let speed = self.speed.0.load(Ordering::Relaxed);
        self.free = starts + Duration::from_secs_f64(datagram.len() as f64 / speed as f64);
        // Nobody listens only when the measurement is over.
        let _ = self
            .send
            .send((self.free + self.road.delay, datagram.to_vec()));
    }
}

impl Road {
    fn lane(self, speed: Speed, socket: Arc<UdpSocket>, to: Arc<OnceLock<SocketAddr>>) -> Lane {
        let (send, mut arriving) = unbounded_channel::<(Instant, Vec<u8>)>();
        tokio::spawn(async move {
            while let Some((at, datagram)) = arriving.recv().await {
                sleep_until(at).await;
                if let Some(to) = to.get() {
                    // As on a real network, nobody hears if it does not arrive.
                    let _ = socket.send_to(&datagram, *to).await;
                }
            }
        });
        Lane {
            road: self,
            speed,
            free: Instant::now(),
            count: 0,
            send,
        }
    }

    /// Leads to `host`. Returns the address for the viewer, and what sets the speed.
    pub(crate) async fn open(self, host: SocketAddr) -> Result<(SocketAddr, Speed)> {
        let speed = Speed(Arc::new(AtomicU64::new(self.speed as u64)));
        let here = (Ipv4Addr::LOCALHOST, 0);
        let (near, far) = (UdpSocket::bind(here).await?, UdpSocket::bind(here).await?);
        let (near, far) = (Arc::new(near), Arc::new(far));
        let address = near.local_addr()?;
        let viewer = Arc::new(OnceLock::new());
        let mut up = self.lane(speed.clone(), far.clone(), Arc::new(OnceLock::from(host)));
        let mut down = self.lane(speed.clone(), near.clone(), viewer.clone());
        tokio::spawn(async move {
            let mut buffer = [0; LARGEST];
            while let Ok((length, from)) = near.recv_from(&mut buffer).await {
                viewer.get_or_init(|| from);
                up.drive(&buffer[..length]);
            }
        });
        tokio::spawn(async move {
            let mut buffer = [0; LARGEST];
            while let Ok((length, _)) = far.recv_from(&mut buffer).await {
                down.drive(&buffer[..length]);
            }
        });
        Ok((address, speed))
    }
}
