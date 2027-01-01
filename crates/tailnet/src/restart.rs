//! Tests with real nodes that the service outlasts a crash of the node's network stack.

use std::{
    fmt::Debug,
    net::{IpAddr, SocketAddr},
    process::Command,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::bail;
use serde_json::{Value, json};
use tailscale::{
    keys::NodeState,
    testing::{TestControl, TestNode, free_port},
};
use tokio::{sync::mpsc, time::timeout};
use tracing::{
    Event, Metadata, Subscriber,
    field::{Field, Visit},
    span,
};
use ts_netstack_smoltcp::CreateSocket;

use crate::{Tailnet, TailnetSocket, enter, gate::Gate, tests::configured};

const SOON: Duration = Duration::from_secs(30);
const PORT: u16 = 4500;
const SSH: u16 = 22;

/// The network stack panics when it is asked for this port.
const PANICS: u16 = 4242;

/// Panics in the middle of the network stack's own code, where that tells which command it handles.
struct PanicInStack;

impl Subscriber for PanicInStack {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.target().starts_with("ts_netstack_smoltcp")
    }

    fn new_span(&self, span: &span::Attributes<'_>) -> span::Id {
        struct Port;
        impl Visit for Port {
            fn record_debug(&mut self, _: &Field, value: &dyn Debug) {
                let port = format!(":{PANICS}");
                assert!(!format!("{value:?}").contains(&port), "on purpose");
            }
        }
        span.record(&mut Port);
        span::Id::from_u64(1)
    }

    fn record(&self, _: &span::Id, _: &span::Record<'_>) {}
    fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}
    fn event(&self, _: &Event<'_>) {}
    fn enter(&self, _: &span::Id) {}
    fn exit(&self, _: &span::Id) {}
}

const ALICE: (u8, &str) = (1, "alice@example.com");
const MALLORY: (u8, &str) = (2, "mallory@example.com");

/// The service's node, which control tells of the others.
async fn host(others: &[(&TestNode, u8)]) -> (Tailnet, Value, TestControl) {
    let control = TestControl::start().await;
    let (config, mut settings) = configured();
    settings.control_server_url = control.url.clone();
    settings.udp_port = free_port().await;
    settings.tailnet_lock_dir = None;
    let keys = NodeState::from(&settings.key_state);
    let addresses = ["100.64.0.9/32", "fd7a:115c:a1e0::9/128"];
    let mut us = json!({
        "ID": 9,
        "StableID": "n9",
        "Name": "mini.example.ts.net.",
        "User": ALICE.0,
        "Cap": 152,
        "Key": keys.node_keys.public,
        "Addresses": addresses,
        "AllowedIPs": addresses,
        "Endpoints": [format!("127.0.0.1:{}", settings.udp_port)],
    });
    let peers: Vec<_> = others
        .iter()
        .map(|(node, user)| {
            let mut peer = node.describe();
            peer["User"] = (*user).into();
            peer
        })
        .collect();
    let users = [ALICE, MALLORY].map(|(id, login)| json!({"ID": id, "LoginName": login}));
    let node = us.clone();
    let tell = async {
        control.wait_for(|requests| requests.streams == 1).await;
        control.send(&json!({
            "Node": node,
            "Peers": peers,
            "UserProfiles": users,
            "PacketFilter": [{"SrcIPs": ["*"], "DstPorts": [{"IP": "*", "Ports": {"First": 0, "Last": 65535}}]}],
        }));
    };
    let joining = async { tokio::join!(enter(&settings, None, |_| {}, |_| {}), tell).0 };
    let device = timeout(SOON, joining).await.unwrap().unwrap();
    // The disco key is made anew at each start, and only control hears of it.
    us["DiscoKey"] = control.disco_key();
    let tailnet = Tailnet {
        device,
        config,
        allowed_users: settings.allowed_users.unwrap(),
    };
    (tailnet, us, control)
}

fn endpoint(server: Option<quinn::ServerConfig>, socket: TailnetSocket) -> quinn::Endpoint {
    let (config, runtime) = (quinn::EndpointConfig::default(), quinn::TokioRuntime);
    quinn::Endpoint::new_with_abstract_socket(config, server, Arc::new(socket), Arc::new(runtime))
        .unwrap()
}

/// In a process of its own, because all of it has only one subscriber.
#[test]
fn a_visitor_stays_connected_when_the_network_stack_crashes() {
    let mut command = Command::new(std::env::current_exe().unwrap());
    let test = "restart::crashes_while_somebody_visits";
    let status = command.args(["--ignored", "--exact", "--nocapture", test]);
    assert!(status.status().unwrap().success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs a process of its own, and is started by the test above"]
async fn crashes_while_somebody_visits() {
    tracing::subscriber::set_global_default(PanicInStack).unwrap();
    let mac = TestNode::start_alone(2, NodeState::generate(), free_port().await).await;
    let stranger = TestNode::start_alone(3, NodeState::generate(), free_port().await).await;
    let (host, described, _control) = host(&[(&mac, ALICE.0), (&stranger, MALLORY.0)]).await;
    for node in [&mac, &stranger] {
        node.knows_described(described.clone(), 0..=u16::MAX);
    }
    let ip = host.address().await.unwrap();

    let folder = std::env::temp_dir().join(format!("tailnet-restart-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let keys = |side| mux::Keys::open(&folder, side).unwrap();
    let transport = serde_saphyr::from_str("mtu: 1252\nidle_timeout_ms: 10000\n").unwrap();
    let expected = keys(mux::Side::Host).identity();
    let server = mux::host_config(keys(mux::Side::Host), &transport).unwrap();
    let client = mux::viewer_config(&keys(mux::Side::Viewer), Some(expected), &transport).unwrap();
    std::fs::remove_dir_all(&folder).unwrap();
    let there = endpoint(Some(server), host.datagrams().await.unwrap());
    let everybody = Gate::new(
        Box::new(|_: IpAddr| Box::pin(async { Ok(Some(ALICE.1.to_owned())) })),
        vec![ALICE.1.to_owned()],
    );
    let rebind = Box::new(|| -> std::pin::Pin<Box<dyn Future<Output = _> + Send>> {
        Box::pin(async { bail!("only the host's crashes") })
    });
    let here = endpoint(
        None,
        TailnetSocket::new(mac.bind(PORT).await, rebind, everybody, 64),
    );
    let connecting = here.connect_with(client, (ip, PORT).into(), mux::HOST_NAME);
    let connecting = connecting.unwrap();
    let accepting = async { there.accept().await.unwrap().await.unwrap() };
    let both = timeout(SOON, async { tokio::join!(connecting, accepting) });
    let (connection, visit) = both.await.unwrap();
    let connection = connection.unwrap();
    // Answers with what it gets.
    let answering = visit.clone();
    tokio::spawn(async move {
        let (mut answers, mut questions) = answering.accept_bi().await.unwrap();
        let mut question = [0; 4];
        while questions.read_exact(&mut question).await.is_ok() {
            answers.write_all(&question).await.unwrap();
        }
    });
    let (mut questions, mut answers) = connection.open_bi().await.unwrap();
    let mut ask = async |number: u32| {
        questions.write_all(&number.to_be_bytes()).await.unwrap();
        let mut answer = [0; 4];
        let answered = timeout(SOON, answers.read_exact(&mut answer)).await;
        answered.expect("an answer").unwrap();
        assert_eq!(answer, number.to_be_bytes());
    };
    ask(0).await;

    let mut ssh = host.connections(SSH).await.unwrap();
    let (accepted, mut accepts) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((_, from)) = ssh.accept().await {
            accepted.send(from).unwrap();
        }
    });
    let to = [
        SocketAddr::from((ip, SSH)),
        "[fd7a:115c:a1e0::9]:22".parse().unwrap(),
    ];
    let mut port = 5000;
    let mut connects = async || {
        for to in to {
            let start = Instant::now();
            // The one over IPv6 may begin a little later.
            loop {
                port += 1;
                let from = if to.is_ipv4() {
                    IpAddr::from(mac.address())
                } else {
                    mac.address_v6().into()
                };
                if connect(&mac, (from, port).into(), to).await {
                    // Before the next crash, which would take it along.
                    let visitor = timeout(SOON, accepts.recv()).await;
                    assert_eq!(visitor.expect("accepted").unwrap().ip(), from);
                    break;
                }
                assert!(start.elapsed() < SOON, "nobody listens at {to}");
            }
        }
    };
    connects().await;
    let refused = connect(&stranger, (stranger.address(), 5000).into(), to[0]).await;
    assert!(!refused, "not even the network stack hears a stranger");

    for number in 1..=3 {
        let crash = timeout(SOON, host.device.udp_bind((ip, PANICS).into())).await;
        assert!(crash.unwrap().is_err());
        let start = Instant::now();
        ask(number).await;
        println!("crash {number}: an answer after {:?}", start.elapsed());
        connects().await;
    }
    assert!(connection.close_reason().is_none() && visit.close_reason().is_none());

    // The node ends with the fourth, and so does what it served.
    let crash = timeout(SOON, host.device.udp_bind((ip, PANICS).into())).await;
    assert!(crash.unwrap().is_err());
    timeout(SOON, visit.closed()).await.unwrap();
    assert!(host.address().await.is_err());
}

/// Whether somebody listens at `to`.
async fn connect(node: &TestNode, from: SocketAddr, to: SocketAddr) -> bool {
    let (channel,) = node.runtime.ask(ts_runtime::GetChannel).await.unwrap();
    let connecting = timeout(Duration::from_secs(2), channel.tcp_connect(from, to));
    connecting.await.is_ok_and(|connected| connected.is_ok())
}
