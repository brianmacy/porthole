//! The host: our own Tailscale node, answering only users on the allowlist.

use std::{
    collections::HashMap,
    fs::{self, Permissions},
    net::{IpAddr, SocketAddr},
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use serde::Deserialize;
use tailscale::{
    Device,
    netstack::{TcpStream, UdpSocket},
};
use tokio::io::AsyncWriteExt;

use crate::{
    Failure, log,
    wire::{Blast, MAX_DATAGRAM, Message},
};

/// How often a blast catches up with its rate.
const PACE: Duration = Duration::from_millis(1);
/// Look the user up again after this long, because an address can change hands.
const RECHECK: Duration = Duration::from_secs(5);
/// The end of a blast is repeated, because it can get lost too.
const DONE_REPEATS: usize = 10;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    auth_key_file: PathBuf,
    state_file: PathBuf,
    allowed_users: Vec<String>,
    hostname: String,
    tags: Vec<String>,
    port: u16,
    forward: Option<Forward>,
    udp_buffer_size: usize,
    udp_message_count: usize,
}

/// Passes a tailnet port on to a server on this machine, such as SSH, which still does its own login.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Forward {
    port: u16,
    to: SocketAddr,
}

/// Our node on the tailnet, with the list of users it answers.
pub struct Node {
    pub address: SocketAddr,
    pub gate: Arc<Gate>,
}

pub async fn run(config: Config) -> Result<(), Failure> {
    let (node, forward) = join(config).await?;
    serve(&node, forward).await
}

pub async fn join(config: Config) -> Result<(Node, Option<Forward>), Failure> {
    let started = Instant::now();
    let auth_key = match fs::read_to_string(&config.auth_key_file) {
        Ok(key) => Some(key.trim().to_owned()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("{}: {e}", config.auth_key_file.display()).into()),
    };
    let mut settings = tailscale::Config::default_with_key_file(&config.state_file).await?;
    // tailscale-rs creates it readable by everyone.
    fs::set_permissions(&config.state_file, Permissions::from_mode(0o600))?;
    settings.client_name = Some(env!("CARGO_PKG_NAME").to_owned());
    settings.requested_hostname = Some(config.hostname.clone());
    settings.requested_tags = config.tags.clone();
    settings.udp_buffer_size = config.udp_buffer_size;
    settings.udp_message_count = config.udp_message_count;

    log(format!("joining, auth key present: {}", auth_key.is_some()));
    let device = Arc::new(Device::new(&settings, auth_key).await?);
    if let tailscale::AuthState::NotAuthorized(_) = device.is_authorized().await? {
        return Err("not authorized: the auth key is missing, used up or expired".into());
    }
    let address = SocketAddr::from((device.ipv4_addr().await?, config.port));
    let took = started.elapsed().as_millis();
    log(format!("joined as {address} after {took} ms"));
    let gate = Arc::new(Gate {
        device,
        allowed: config.allowed_users,
    });
    Ok((Node { address, gate }, config.forward))
}

pub async fn serve(node: &Node, forward: Option<Forward>) -> Result<(), Failure> {
    let Node { address, gate } = node;
    let udp = Arc::new(gate.device.udp_bind(*address).await?);
    let tcp = gate.device.tcp_listen(*address).await?;
    log(format!("listening on {address}"));
    let tcp_gate = gate.clone();
    let streams = async move {
        loop {
            let stream = tcp.accept().await?;
            let gate = tcp_gate.clone();
            tokio::spawn(async move {
                if let Err(e) = flood(&gate, stream).await {
                    log(format!("tcp ended: {e}"));
                }
            });
        }
    };
    tokio::select! {
        result = datagrams(gate, udp) => result,
        result = streams => result,
        result = forwards(gate, address.ip(), forward) => result,
    }
}

pub struct Gate {
    pub device: Arc<Device>,
    allowed: Vec<String>,
}

impl Gate {
    /// Who is at `ip`, or why they are refused. Anything unknown is refused.
    pub async fn admit(&self, ip: IpAddr) -> Result<String, String> {
        let user = self.device.user_by_tailnet_ip(ip).await;
        let node = self.device.peer_by_tailnet_ip(ip).await;
        let node = match &node {
            Ok(Some(node)) => format!("node={} tags={:?}", node.hostname, node.tags),
            other => format!("node unknown: {other:?}"),
        };
        match user {
            Ok(Some(user)) if is_allowed(&self.allowed, &user.login_name) => {
                Ok(format!("user={} {node}", user.login_name))
            }
            Ok(Some(user)) => Err(format!("user={} not on the list, {node}", user.login_name)),
            Ok(None) => Err(format!("no user, {node}")),
            Err(e) => Err(format!("lookup failed: {e}, {node}")),
        }
    }
}

/// Login names are email addresses, so case does not matter.
fn is_allowed(allowed: &[String], login_name: &str) -> bool {
    !login_name.is_empty() && allowed.iter().any(|a| a.eq_ignore_ascii_case(login_name))
}

async fn datagrams(gate: &Gate, socket: Arc<UdpSocket>) -> Result<(), Failure> {
    let mut known: HashMap<IpAddr, (Instant, Result<String, String>)> = HashMap::new();
    loop {
        let (from, datagram) = socket.recv_from_bytes().await?;
        let before = known.remove(&from.ip());
        let (checked, verdict) = match before {
            Some((checked, verdict)) if checked.elapsed() < RECHECK => (checked, verdict),
            before => {
                let verdict = gate.admit(from.ip()).await;
                if before.is_none_or(|(_, old)| old != verdict) {
                    log(format!("udp from {}: {verdict:?}", from.ip()));
                }
                (Instant::now(), verdict)
            }
        };
        let (_, verdict) = known.entry(from.ip()).or_insert((checked, verdict));
        let Ok(identity) = verdict else {
            continue;
        };
        match Message::decode(&datagram) {
            Some(Message::Echo { .. }) => socket.send_to(from, &datagram).await?,
            Some(Message::WhoAmI) => socket.send_to(from, identity.as_bytes()).await?,
            Some(Message::Blast(blast)) => {
                let link = (socket.clone(), from);
                tokio::spawn(async move {
                    if let Err(e) = send_blast(&link, blast).await {
                        log(format!("blast ended: {e}"));
                    }
                });
            }
            Some(Message::Data { .. } | Message::Done { .. }) | None => {}
        }
    }
}

/// Somewhere to send a datagram.
pub trait Link: Sync {
    fn send(&self, datagram: Vec<u8>) -> impl Future<Output = Result<(), Failure>> + Send;
}

impl Link for (Arc<UdpSocket>, SocketAddr) {
    async fn send(&self, datagram: Vec<u8>) -> Result<(), Failure> {
        Ok(self.0.send_to(self.1, &datagram).await?)
    }
}

pub async fn send_blast(link: &impl Link, blast: Blast) -> Result<(), Failure> {
    let size = usize::try_from(blast.datagram_bytes)?;
    let length = Duration::from_millis(blast.millis.into());
    let started = Instant::now();
    let mut sent = 0;
    let mut tick = tokio::time::interval(PACE);
    while started.elapsed() < length {
        tick.tick().await;
        while sent < blast.due(u64::try_from(started.elapsed().as_millis())?) {
            let mut datagram = Message::Data { sequence: sent }.encode();
            datagram.resize(size, 0);
            link.send(datagram).await?;
            sent += 1;
        }
    }
    let due = blast.due(blast.millis.into());
    log(format!(
        "blast {} kbit/s: sent {sent} of {due} due",
        blast.kbits
    ));
    for _ in 0..DONE_REPEATS {
        tokio::time::sleep(Duration::from_millis(100)).await;
        link.send(Message::Done { sent }.encode()).await?;
    }
    Ok(())
}

/// Sends zeros until the viewer hangs up.
async fn flood(gate: &Gate, mut stream: TcpStream) -> Result<(), Failure> {
    let from = stream.remote_addr();
    let verdict = gate.admit(from.ip()).await;
    log(format!("tcp from {}: {verdict:?}", from.ip()));
    verdict?;
    let chunk = [0; 16 * MAX_DATAGRAM];
    loop {
        stream.write_all(&chunk).await?;
    }
}

async fn forwards(gate: &Arc<Gate>, ip: IpAddr, forward: Option<Forward>) -> Result<(), Failure> {
    let Some(Forward { port, to }) = forward else {
        return std::future::pending().await;
    };
    let listener = gate.device.tcp_listen((ip, port).into()).await?;
    log(format!("forwarding port {port} to {to}"));
    loop {
        let stream = listener.accept().await?;
        let gate = gate.clone();
        tokio::spawn(async move {
            if let Err(e) = forward_one(&gate, stream, to).await {
                log(format!("forward ended: {e}"));
            }
        });
    }
}

async fn forward_one(gate: &Gate, mut stream: TcpStream, to: SocketAddr) -> Result<(), Failure> {
    let from = stream.remote_addr();
    let verdict = gate.admit(from.ip()).await;
    log(format!("forward from {}: {verdict:?}", from.ip()));
    verdict?;
    let mut server = tokio::net::TcpStream::connect(to).await?;
    tokio::io::copy_bidirectional(&mut stream, &mut server).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_listed_users_are_allowed() {
        let allowed = ["Alice@example.com".to_owned()];
        assert!(is_allowed(&allowed, "alice@example.com"));
        assert!(!is_allowed(&allowed, "mallory@example.com"));
        assert!(!is_allowed(&allowed, "alice@example.com.evil.test"));
        assert!(!is_allowed(&[], "alice@example.com"));
        assert!(!is_allowed(&[String::new()], ""));
    }
}
