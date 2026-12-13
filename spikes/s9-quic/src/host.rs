//! The host: the S1 host, plus QUIC on the same node for the same users.

use std::{path::PathBuf, sync::Arc};

use quinn::{Connection, Endpoint, EndpointConfig, Incoming, TokioRuntime};
use s1_transport::{
    Failure,
    host::{self, Gate, Link, Node},
    log,
    wire::Message,
};
use serde::Deserialize;

use crate::{
    session::{self, Keys, Side, Transport},
    socket::TailnetSocket,
};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    listeners: Vec<Listener>,
    socket_queue: usize,
    transport: Transport,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Listener {
    port: u16,
    keys: PathBuf,
}

pub async fn run(node: host::Config, config: Config) -> Result<(), Failure> {
    let (node, forward) = host::join(node).await?;
    for listener in &config.listeners {
        listen(&node, listener, &config).await?;
    }
    host::serve(&node, forward).await
}

async fn listen(node: &Node, listener: &Listener, config: &Config) -> Result<(), Failure> {
    let keys = Keys::load(&listener.keys, Side::Host)?;
    let address = (node.address.ip(), listener.port).into();
    let socket = node.gate.device.udp_bind(address).await?;
    let endpoint = Endpoint::new_with_abstract_socket(
        EndpointConfig::default(),
        Some(session::host_config(keys, &config.transport)?),
        Arc::new(TailnetSocket::new(socket, config.socket_queue)),
        Arc::new(TokioRuntime),
    )?;
    log(format!("quic on {address}, {}", listener.keys.display()));
    let gate = node.gate.clone();
    tokio::spawn(async move {
        while let Some(incoming) = endpoint.accept().await {
            let gate = gate.clone();
            tokio::spawn(async move {
                let from = incoming.remote_address();
                if let Err(e) = admit(&gate, incoming).await {
                    log(format!("quic from {from} ended: {e}"));
                }
            });
        }
        log(format!("quic on {address} stopped"));
    });
    Ok(())
}

/// Users who are not on the list are turned away before any cryptography.
async fn admit(gate: &Gate, incoming: Incoming) -> Result<(), Failure> {
    if let Err(reason) = gate.admit(incoming.remote_address().ip()).await {
        incoming.refuse();
        return Err(reason.into());
    }
    serve(incoming.await?).await
}

pub async fn serve(connection: Connection) -> Result<(), Failure> {
    let datagrams = datagrams(&connection);
    let streams = async {
        loop {
            let (send, receive) = connection.accept_bi().await?;
            tokio::spawn(async move {
                if let Err(e) = transfer(send, receive).await {
                    log(format!("transfer ended: {e}"));
                }
            });
        }
    };
    tokio::select! {
        result = datagrams => result,
        result = streams => result,
    }
}

pub struct Quic(pub Connection);

impl Link for Quic {
    /// Waits for room, so nothing is thrown away before it is sent.
    async fn send(&self, datagram: Vec<u8>) -> Result<(), Failure> {
        Ok(self.0.send_datagram_wait(datagram.into()).await?)
    }
}

async fn datagrams(connection: &Connection) -> Result<(), Failure> {
    let link = Arc::new(Quic(connection.clone()));
    loop {
        let datagram = connection.read_datagram().await?;
        match Message::decode(&datagram) {
            Some(Message::Echo { .. }) => link.send(datagram.to_vec()).await?,
            Some(Message::Blast(blast)) => {
                let link = link.clone();
                tokio::spawn(async move {
                    let lost = || link.0.stats().path.lost_packets;
                    let before = lost();
                    if let Err(e) = host::send_blast(&*link, blast).await {
                        log(format!("blast ended: {e}"));
                    }
                    let path = link.0.stats().path;
                    log(format!(
                        "quic: {} packets lost, window {} bytes, rtt {:?}",
                        lost() - before,
                        path.cwnd,
                        path.rtt
                    ));
                });
            }
            _ => {}
        }
    }
}

/// The viewer asks for a number of zeros, then sends its own data. The host answers with the zeros,
/// then with how much it received.
async fn transfer(
    mut send: quinn::SendStream,
    mut receive: quinn::RecvStream,
) -> Result<(), Failure> {
    let mut wanted = [0; 8];
    receive.read_exact(&mut wanted).await?;
    let mut wanted = u64::from_le_bytes(wanted);
    let chunk = [0; 16 * 1024];
    while wanted > 0 {
        let size = chunk.len().min(wanted.try_into().unwrap_or(usize::MAX));
        send.write_all(&chunk[..size]).await?;
        wanted -= size as u64;
    }
    let mut received = 0_u64;
    while let Some(chunk) = receive.read_chunk(usize::MAX, false).await? {
        received += chunk.bytes.len() as u64;
    }
    send.write_all(&received.to_le_bytes()).await?;
    send.finish()?;
    Ok(())
}
