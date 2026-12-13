//! Lets quinn use a UDP socket of our Tailscale node, and drops what others than the allowed users send.

use std::{
    io::{self, IoSliceMut},
    net::SocketAddr,
    pin::Pin,
    sync::{Arc, Mutex, PoisonError},
    task::{Context, Poll, ready},
};

use quinn::{
    AsyncUdpSocket, UdpPoller,
    udp::{RecvMeta, Transmit},
};
use tailscale::netstack::UdpSocket;
use tokio::sync::mpsc::{Receiver, Sender, channel, error::TrySendError};
use tracing::error;

use crate::gate::Gate;

type Datagram = (SocketAddr, Vec<u8>);

/// Two tasks carry datagrams to and from the node, so quinn never waits for it.
#[derive(Debug)]
pub struct TailnetSocket {
    address: SocketAddr,
    outgoing: Sender<Datagram>,
    incoming: Mutex<Receiver<Datagram>>,
}

impl TailnetSocket {
    pub(crate) fn new(socket: UdpSocket, mut gate: Gate, queue: usize) -> Self {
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
        tokio::spawn(async move {
            loop {
                match socket.recv_from_bytes().await {
                    Ok((from, datagram)) => {
                        if !gate.admits(from.ip()).await {
                            continue;
                        }
                        if received.send((from, datagram.to_vec())).await.is_err() {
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
