//! Lets quinn use a UDP socket of our Tailscale node, and drops what others than the allowed users send.

use std::{
    collections::HashMap,
    io::{self, IoSliceMut},
    net::{IpAddr, SocketAddr},
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    task::{Context, Poll, ready},
};

use quinn::{
    AsyncUdpSocket, UdpPoller,
    udp::{RecvMeta, Transmit},
};
use tailscale::netstack::UdpSocket;
use tokio::sync::mpsc::{Receiver, Sender, channel, error::TrySendError};
use tracing::error;

use crate::gate::{Gate, Known};

type Datagram = (SocketAddr, Vec<u8>);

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

    /// Passes on what an allowed user sends. Returns false when nobody reads any more. Never waits.
    fn pass(self: &Arc<Self>, datagram: Datagram) -> bool {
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
        // If quinn is slow, what it has no room for is dropped, as a network would. QUIC sends it again.
        !admitted
            || !matches!(
                self.received.try_send(datagram),
                Err(TrySendError::Closed(_))
            )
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
    outgoing: Sender<Datagram>,
    incoming: Mutex<Receiver<Datagram>>,
}

impl TailnetSocket {
    pub(crate) fn new(socket: UdpSocket, gate: Gate, queue: usize) -> Self {
        let address = socket.local_addr();
        let socket = Arc::new(socket);
        let (outgoing, mut to_send) = channel::<Datagram>(queue);
        let (received, incoming) = channel(queue);
        let sender = socket.clone();
        tokio::spawn(async move {
            while let Some((to, datagram)) = to_send.recv().await {
                if let Err(e) = sender.send_to(to, &datagram).await {
                    return error!(%address, "sending failed: {e}");
                }
            }
        });
        let door = Door::new(gate, received);
        tokio::spawn(async move {
            loop {
                match socket.recv_from_bytes().await {
                    Ok((from, datagram)) => {
                        if !door.pass((from, datagram.to_vec())) {
                            return;
                        }
                    }
                    Err(e) => return error!(%address, "receiving failed: {e}"),
                }
            }
        });
        Self {
            address,
            outgoing,
            incoming: Mutex::new(incoming),
        }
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
        let datagram = (transmit.destination, transmit.contents.to_vec());
        self.outgoing.try_send(datagram).map_err(|e| match e {
            TrySendError::Full(_) => io::ErrorKind::WouldBlock.into(),
            TrySendError::Closed(_) => closed(),
        })
    }

    fn poll_recv(
        &self,
        cx: &mut Context,
        buffers: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        let mut incoming = self.incoming.lock().unwrap_or_else(PoisonError::into_inner);
        let Some((addr, datagram)) = ready!(incoming.poll_recv(cx)) else {
            return Poll::Ready(Err(closed()));
        };
        // QUIC agrees on a packet size, so a longer one is not for us; quinn drops what is cut off.
        let len = datagram.len().min(buffers[0].len());
        buffers[0][..len].copy_from_slice(&datagram[..len]);
        meta[0] = RecvMeta {
            addr,
            len,
            stride: len,
            ecn: None,
            dst_ip: None,
        };
        Poll::Ready(Ok(1))
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        Ok(self.address)
    }
}

type Waiting = Pin<Box<dyn Future<Output = bool> + Send>>;

/// Wakes quinn when the outgoing queue has room again.
struct Room {
    outgoing: Sender<Datagram>,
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
            assert!(door.pass((from(1), vec![number])));
        }
        assert!(door.pass((from(3), vec![9])));
        assert!(door.pass((from(2), vec![7])));
        let next = timeout(SOON, incoming.recv()).await.unwrap();
        assert_eq!(next, Some((from(2), vec![7])));
        answer.notify_one();
        for number in 0..3 {
            let next = timeout(SOON, incoming.recv()).await.unwrap();
            assert_eq!(next, Some((from(1), vec![number])));
        }
        assert_eq!(door.gate.known(from(3).ip()), Known::Yes(false));
        assert!(incoming.try_recv().is_err());
    }

    #[tokio::test]
    async fn strangers_cannot_fill_the_memory() {
        let (door, _incoming) = door(Arc::new(Notify::new()));
        for number in 0..100 {
            assert!(door.pass((from(1), vec![number])));
        }
        assert_eq!(door.held()[&from(1).ip()].len(), HELD);
    }

    #[tokio::test]
    async fn a_slow_reader_holds_up_nothing() {
        let (door, mut incoming) = door(Arc::new(Notify::new()));
        door.gate.look_up(from(2).ip()).await;
        // Nobody reads, so the queue fills up, and the rest is dropped at once.
        for number in 0..100 {
            assert!(door.pass((from(2), vec![number])));
        }
        for number in 0..64 {
            assert_eq!(incoming.try_recv().unwrap(), (from(2), vec![number]));
        }
        assert!(incoming.try_recv().is_err());
        drop(incoming);
        assert!(!door.pass((from(2), vec![0])));
    }
}
