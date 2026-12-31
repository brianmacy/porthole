//! TCP connections to our Tailscale node.

use std::{future::pending, net::SocketAddr, pin::Pin};

use anyhow::Result;
use tailscale::netstack::{Error, TcpListener, TcpStream};
use tracing::{error, warn};

use crate::{gate::Gate, is_gone};

/// Accepts connections from allowed users only, on the node's IPv4 address and, once it has one, its IPv6 address. A Mac that
/// looks up the node's name gets both, and may try IPv6 first.
pub struct TailnetListener {
    ipv4: TcpListener,
    ipv6: Ipv6,
    listen: Listen,
    gate: Gate,
}

/// Listens, or tells why not.
pub(crate) type Listening = Pin<Box<dyn Future<Output = Result<TcpListener>> + Send>>;

/// Listens on the node's address of this family.
pub(crate) type Listen = Box<dyn Fn(Family) -> Listening + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Family {
    Ipv4,
    /// Waits until the node has such an address, if need be forever.
    Ipv6,
}

/// The node may never have such an address, and IPv4 does not wait for it.
enum Ipv6 {
    Waiting(Listening),
    Listening(TcpListener),
    Failed,
}

impl Ipv6 {
    /// Like the listener's own, but waits forever without one. Loses nothing if it is dropped.
    async fn accept(&mut self) -> Result<TcpStream, Error> {
        if let Self::Waiting(listening) = self {
            *self = match listening.await {
                Ok(listener) => Self::Listening(listener),
                Err(e) => {
                    warn!("only IPv4: {e:#}");
                    Self::Failed
                }
            };
        }
        match self {
            Self::Listening(listener) => listener.accept().await,
            _ => pending().await,
        }
    }
}

impl TailnetListener {
    /// Fails if it cannot listen over IPv4.
    pub(crate) async fn new(listen: Listen, gate: Gate) -> Result<Self> {
        Ok(Self {
            ipv4: listen(Family::Ipv4).await?,
            ipv6: Ipv6::Waiting(listen(Family::Ipv6)),
            listen,
            gate,
        })
    }

    /// Waits for the next connection. Closes those from anybody else. If the node's network stack ends, and all connections with
    /// it, this listens on the new one.
    pub async fn accept(&mut self) -> Result<(TcpStream, SocketAddr)> {
        loop {
            let stream = tokio::select! {
                stream = self.ipv4.accept() => stream,
                stream = self.ipv6.accept() => stream,
            };
            let stream = match stream {
                Ok(stream) => stream,
                Err(e) if is_gone(&e) => {
                    error!("the node's network stack has ended; listening on a new one");
                    self.ipv4 = (self.listen)(Family::Ipv4).await?;
                    self.ipv6 = Ipv6::Waiting((self.listen)(Family::Ipv6));
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            let from = stream.remote_addr();
            if self.gate.look_up(from.ip()).await {
                return Ok((stream, from));
            }
            // The gate says why, but only when that changes.
            warn!(%from, "refused a connection");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{net::Ipv4Addr, time::Duration};

    use tokio::time::timeout;
    use ts_netstack_smoltcp::{
        WakingPipe,
        netcore::{Config, HasChannel, NetstackControl},
        netsock::CreateSocket,
        piped,
        smoltcp::{
            phy::ChecksumCapabilities,
            wire::{
                IpProtocol, Ipv4Packet, Ipv4Repr, TcpControl, TcpPacket, TcpRepr, TcpSeqNumber,
            },
        },
    };

    use super::*;

    const SOON: Duration = Duration::from_secs(5);
    const HOST: Ipv4Addr = Ipv4Addr::new(100, 64, 0, 9);
    const PEER: Ipv4Addr = Ipv4Addr::new(100, 64, 0, 2);
    const SSH: u16 = 22;

    /// The next segment of a device that writes its packets itself.
    fn segment(port: u16, control: TcpControl, ack: Option<TcpSeqNumber>) -> TcpRepr<'static> {
        TcpRepr {
            src_port: port,
            dst_port: SSH,
            control,
            // Opening the connection takes up one number.
            seq_number: TcpSeqNumber(if ack.is_some() { 1001 } else { 1000 }),
            ack_number: ack,
            window_len: 60_000,
            window_scale: None,
            max_seg_size: None,
            sack_permitted: control == TcpControl::Syn,
            sack_ranges: [None; 3],
            timestamp: None,
            payload: &[],
        }
    }

    async fn send(network: &WakingPipe, tcp: &TcpRepr<'_>) {
        let ip = Ipv4Repr {
            src_addr: PEER,
            dst_addr: HOST,
            next_header: IpProtocol::Tcp,
            payload_len: tcp.buffer_len(),
            hop_limit: 64,
        };
        let checksums = ChecksumCapabilities::default();
        let mut packet = vec![0; ip.buffer_len() + tcp.buffer_len()];
        ip.emit(&mut Ipv4Packet::new_unchecked(&mut packet), &checksums);
        tcp.emit(
            &mut TcpPacket::new_unchecked(&mut packet[ip.buffer_len()..]),
            &PEER.into(),
            &HOST.into(),
            &checksums,
        );
        network.tx.send_async(&packet).await;
    }

    /// Connects from `port`, and returns the number that the host has to hear of next.
    async fn connect(network: &mut WakingPipe, port: u16) -> TcpSeqNumber {
        send(network, &segment(port, TcpControl::Syn, None)).await;
        let next = loop {
            let packet = network.rx.recv_async().await.unwrap();
            let ip = Ipv4Packet::new_checked(packet.as_ref()).unwrap();
            let tcp = TcpPacket::new_checked(ip.payload()).unwrap();
            if tcp.dst_port() == port && tcp.syn() && tcp.ack() {
                break tcp.seq_number() + 1;
            }
        };
        send(network, &segment(port, TcpControl::None, Some(next))).await;
        next
    }

    /// Somebody connects, and says that they have what lies from `start` to `end` after all that the host has sent, which is
    /// nothing. The next one has to be able to connect all the same.
    async fn others_connect_after(start: u32, end: u32) {
        let (mut stack, mut network) = piped(Config::default());
        let channel = stack.command_channel();
        let stack = tokio::spawn(async move { stack.run_tokio().await });
        channel.set_ips([HOST.into()]).await.unwrap();
        let listen: Listen = Box::new(move |family| {
            let channel = channel.clone();
            Box::pin(async move {
                match family {
                    Family::Ipv4 => Ok(channel.tcp_listen((HOST, SSH).into()).await?),
                    Family::Ipv6 => pending().await,
                }
            })
        });
        let gate = Gate::new(
            Box::new(|_| Box::pin(async { Ok(Some("alice@example.com".to_owned())) })),
            vec!["alice@example.com".to_owned()],
        );
        let mut listener = TailnetListener::new(listen, gate).await.unwrap();
        let serve = async {
            let next = connect(&mut network, 5000).await;
            let _first = listener.accept().await.unwrap();
            let after = |distance| next.0.cast_unsigned().wrapping_add(distance);
            let mut crafted = segment(5000, TcpControl::None, Some(next));
            crafted.sack_ranges[0] = Some((after(start), after(end)));
            send(&network, &crafted).await;
            connect(&mut network, 5001).await;
            let (_second, from) = listener.accept().await.unwrap();
            assert_eq!(from, (PEER, 5001).into());
        };
        tokio::select! {
            ended = stack => panic!("the node's network stack has ended: {ended:?}"),
            served = timeout(SOON, serve) => served.expect("nobody can connect any more"),
        }
    }

    /// Each end is less than half of all sequence numbers after the one before, as it should be. Together they go around once.
    #[tokio::test]
    async fn a_long_range_around_all_sequence_numbers_stops_nobody() {
        others_connect_after(0x7fff_ffff, 0xffff_fffe).await;
    }

    /// The same, but it goes on only just beyond the half.
    #[tokio::test]
    async fn a_short_range_far_beyond_what_was_sent_stops_nobody() {
        others_connect_after(0x7fff_ffff, 0x8000_0001).await;
    }
}
