//! Connects each viewer to the agent.

use std::{
    convert::Infallible,
    fmt, mem,
    net::IpAddr,
    pin::Pin,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use mac_sys::password;
use mux::Identity;
use proto::{
    Bulk, Clipboard, FromAgent, FromViewer, OLDEST, Secret, Size, ToAgent, ToViewer,
    UNLOCKS_WITHIN, VERSION, WITH_CURSOR,
};
use quinn::{Connection, ConnectionError, Endpoint, RecvStream, SendStream};
use tokio::{
    sync::{
        Notify,
        mpsc::{channel, unbounded_channel},
    },
    task::{JoinSet, spawn_blocking},
    time::timeout,
};
use tracing::{debug, info, warn};

use tailnet::Visitor;

use crate::{
    agent::Agents,
    devices::{Devices, NeedsCode},
    guest::{Guest, Who},
};

/// For the viewer's first message, and for the last one to arrive there.
const PATIENCE: Duration = Duration::from_secs(5);
/// An agent needs a moment to connect again after a session, and to create the screen.
const AGENT_PATIENCE: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 10 });

/// Tailscale knows who is at an address at once, so a lookup that takes longer is not waited for.
const WHO_PATIENCE: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 3 });

/// How many bytes may wait for the viewer's network: far more than it may ask for at a time, even in many small pieces.
const MAX_BULK: usize = 64 << 20;
/// Messages that wait for the agent.
const WAITING: usize = 64;

/// Who is at an address now, or that nobody is who may connect.
pub type WhoIs = Box<
    dyn Fn(IpAddr) -> Pin<Box<dyn Future<Output = Result<Option<Visitor>>> + Send>> + Send + Sync,
>;
/// Who is connected now, or that nobody is any more.
pub type Seen = Box<dyn Fn(Option<&str>) + Send + Sync>;

/// Who connects, for the menu bar on the host. See ADR 0015.
pub struct Visits {
    pub who: WhoIs,
    pub seen: Seen,
}

/// Serves viewers until the endpoint closes. A new viewer replaces the one before. The screen locks `lock_after` seconds
/// after a viewer is lost.
/// `key` is what viewers know this Mac by.
pub async fn serve(
    (endpoint, key): (Endpoint, Identity),
    agents: Arc<Agents>,
    devices: Devices,
    lock_after: u16,
    visits: Visits,
) -> Result<Infallible> {
    let host = Arc::new(Host {
        key,
        agents,
        devices,
        lock_after,
        visits,
        shown: Mutex::default(),
        current: Mutex::default(),
        guest: Mutex::new(Guest::new(Duration::from_secs(lock_after.into()))),
    });
    while let Some(incoming) = endpoint.accept().await {
        let from = incoming.remote_address();
        let host = host.clone();
        tokio::spawn(async move {
            let connection = match incoming.await {
                Ok(connection) => connection,
                Err(e) => return warn!(%from, "a viewer did not get in: {e}"),
            };
            info!(%from, "a viewer connected");
            match session(&connection, &host).await {
                Ok(()) => info!(%from, "the session ended"),
                Err(e) => info!(%from, "the session ended: {e:#}"),
            }
            connection.close(0_u8.into(), b"the session ended");
        });
    }
    bail!("the tailnet connection has closed")
}

struct Host {
    key: Identity,
    agents: Arc<Agents>,
    devices: Devices,
    /// The viewer that is shown something.
    current: Mutex<Option<(Connection, Who)>>,
    lock_after: u16,
    guest: Mutex<Guest>,
    visits: Visits,
    /// The number of the session that is shown, as [`Guest::arrive`] gives it.
    shown: Mutex<Option<u64>>,
}

impl Host {
    /// Says who is connected in session `number`, or that it has ended. A session that was replaced says nothing any more.
    fn visited(&self, number: u64, visitor: Option<&str>) {
        let mut shown = self.shown.lock().unwrap_or_else(PoisonError::into_inner);
        match visitor {
            Some(_) => *shown = Some(number),
            None if *shown == Some(number) => *shown = None,
            None => return,
        }
        (self.visits.seen)(visitor);
    }

    fn guest(&self) -> MutexGuard<'_, Guest> {
        // Every change is complete before anything can panic.
        self.guest.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Makes room for `viewer`.
    fn take_over(&self, viewer: &Connection, who: &Who) -> Result<()> {
        let mut current = self.current.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((before, whose)) = &*current
            && whose != who
            && before.close_reason().is_none()
        {
            self.devices.may_take_over(who.device, &who.user)?;
        }
        if let Some((before, _)) = current.replace((viewer.clone(), who.clone())) {
            before.close(mux::REPLACED.into(), b"another viewer connected");
        }
        Ok(())
    }
}

/// Asks who the viewer is, for each connection: the address may have changed hands since its packets were let in.
async fn identify(connection: &Connection, host: &Host) -> Result<Visitor> {
    let lookup = (host.visits.who)(connection.remote_address().ip());
    let Ok(found) = timeout(WHO_PATIENCE, lookup).await else {
        bail!("Tailscale did not tell the host in time who you are; try again");
    };
    found?.context("you are not on the host's list of people who can connect")
}

/// Whether the viewer's user has closed the window.
fn has_left(connection: &Connection) -> bool {
    matches!(connection.close_reason(), Some(ConnectionError::ApplicationClosed(reason))
        if reason.error_code == mux::LEFT.into())
}

async fn session(connection: &Connection, host: &Host) -> Result<()> {
    let device = Identity::of_peer(connection)?;
    let (mut to_viewer, mut from_viewer) = timeout(PATIENCE, connection.accept_bi()).await??;
    let hello = greet(&mut from_viewer).await;
    // Not before the hello, because a new device connects once only to learn who we are.
    let admitted = async {
        let (proof, hello) = hello?;
        let visitor = identify(connection, host).await?;
        let user = visitor.login.clone();
        let who = Who { device, user };
        host.devices.check(device, &who.user, |code| match &proof {
            Some(proof) => code.is_proven(proof, connection, host.key, device),
            None => Ok(false),
        })?;
        host.take_over(connection, &who)?;
        anyhow::Ok((hello, who, visitor.name))
    };
    let result = match admitted.await {
        Ok((hello, who, name)) => {
            let number = host.guest().arrive(who.clone());
            let streams = (&mut to_viewer, &mut from_viewer);
            let result = pictures(connection, host, (who, name, number), hello, streams).await;
            host.visited(number, None);
            host.guest().leave(number, has_left(connection));
            result
        }
        Err(e) => Err(e),
    };
    if let Err(e) = &result
        && connection.close_reason().is_none()
    {
        if e.is::<LoggedIn>() {
            connection.close(mux::LOGGED_IN.into(), b"logged in");
            return result;
        }
        let reason = e.to_string();
        mux::write(&mut to_viewer, &ToViewer::Goodbye { reason }).await?;
        to_viewer.finish()?;
        timeout(PATIENCE, to_viewer.stopped()).await??;
        if e.is::<NeedsCode>() {
            connection.close(mux::NEEDS_CODE.into(), b"a code is needed");
        }
    }
    result
}

/// Only how much was copied, never what.
fn log_text(direction: &str, clipboard: &Clipboard) {
    if let Clipboard::Text { text, .. } = clipboard
        && !text.is_empty()
    {
        info!(direction, bytes = text.len(), "copied text");
    }
}

/// Large contents of the clipboard, for the log.
struct Large {
    direction: &'static str,
    bytes: usize,
}

impl Large {
    fn new(direction: &'static str) -> Self {
        Self {
            direction,
            bytes: 0,
        }
    }

    /// Only how much was copied, never what.
    fn log(&mut self, bulk: &Bulk) {
        match bulk {
            Bulk::Piece { bytes, .. } => self.bytes += bytes.len(),
            Bulk::Done { whole, .. } => {
                let (direction, bytes) = (self.direction, mem::take(&mut self.bytes));
                info!(direction, bytes, whole, "copied a picture or files");
            }
        }
    }
}

/// What shows that the viewer knows the code for new devices, if it has sent that.
type Proof = Option<[u8; 32]>;

/// Returns also the viewer's version and the screen it would like.
async fn greet(from_viewer: &mut RecvStream) -> Result<(Proof, (u16, Size))> {
    let mut first = timeout(PATIENCE, mux::read(from_viewer)).await??;
    let mut shown = None;
    if let FromViewer::Code { proof } = first {
        shown = Some(proof);
        first = timeout(PATIENCE, mux::read(from_viewer)).await??;
    }
    match first {
        FromViewer::Hello { version, size } => {
            ensure!(
                (OLDEST..=VERSION).contains(&version),
                "the host speaks version {VERSION}, the viewer {version}"
            );
            Ok((shown, (version, size)))
        }
        other => bail!("expected a hello, not {other:?}"),
    }
}

async fn pictures(
    connection: &Connection,
    host: &Host,
    (who, visitor, number): (Who, String, u64),
    (version, size): (u16, Size),
    (to_viewer, from_viewer): (&mut SendStream, &mut RecvStream),
) -> Result<()> {
    let Ok(agent) = timeout(AGENT_PATIENCE, host.agents.next()).await else {
        bail!("the agent is not running on the host");
    };
    // Whose desktop this agent shows: root's agents show the login page.
    let on_screen = agent.peer_cred()?.uid();
    let at_login_page = on_screen == 0;
    let guarded = {
        let mut guest = host.guest();
        // Whoever logs in from here has to have typed the password here, whatever came before.
        if at_login_page {
            guest.log_out(number);
        }
        guest.is_guarded(on_screen)
    };
    let (mut from_agent, mut to_agent) = agent.into_split();
    let start = ToAgent::Start {
        size,
        guarded,
        lock_after: host.lock_after,
        visitor: visitor.clone(),
    };
    mux::write(&mut to_agent, &start).await?;
    let size = match timeout(AGENT_PATIENCE, mux::read(&mut from_agent)).await?? {
        FromAgent::Started { size } => size,
        FromAgent::Failed { reason } => bail!(reason),
        _ => bail!("the agent sent something else before it started"),
    };
    info!(width = size.width(), height = size.height(), "showing");
    host.visited(number, Some(&visitor));
    mux::write(to_viewer, &ToViewer::Welcome { size }).await?;

    let (send_bulk, bulk) = channel(1);
    let (waiting_bulk, mut bulk_queue) = unbounded_channel();
    let queued = AtomicUsize::new(0);
    let to_network = async {
        while let Some(bulk) = bulk_queue.recv().await {
            let weight = weight(&bulk);
            send_bulk.send(bulk).await?;
            queued.fetch_sub(weight, Ordering::Relaxed);
        }
        // Others decide when the session ends.
        std::future::pending().await
    };
    let typed = LastLine::default();
    let (tell_agent, mut messages) = channel(WAITING);
    // On its own, so that whatever ends the session never leaves half a message before the last one.
    let mut writer = JoinSet::new();
    writer.spawn(async move {
        while let Some(message) = messages.recv().await {
            mux::write(&mut to_agent, &message).await?;
        }
        anyhow::Ok(())
    });
    let updates = async {
        let mut large = Large::new("from the host");
        loop {
            match mux::read(&mut from_agent).await? {
                FromAgent::Update(update) => {
                    mux::write(to_viewer, &ToViewer::Update(update)).await?;
                }
                // Everyone gets to see the login page, but only who knows the password gets to see a user's desktop. The agent has
                // made sure of that.
                FromAgent::Open if at_login_page => {}
                FromAgent::Open => {
                    host.guest().log_in(number, on_screen);
                    let address = connection.remote_address().ip();
                    host.devices.pair(who.device, &who.user, address)?;
                }
                // An older viewer would not know what that is.
                FromAgent::Cursor(_) if version < WITH_CURSOR => {}
                FromAgent::Cursor(cursor) => {
                    mux::write(to_viewer, &ToViewer::Cursor(cursor)).await?;
                }
                FromAgent::ClipboardReady => {
                    mux::write(to_viewer, &ToViewer::ClipboardReady).await?;
                }
                FromAgent::Clipboard(clipboard) => {
                    log_text("from the host", &clipboard);
                    if let Some(clipboard) = clipboard.for_version(version) {
                        mux::write(to_viewer, &ToViewer::Clipboard(clipboard)).await?;
                    }
                }
                FromAgent::Bulk(bulk) => {
                    large.log(&bulk);
                    // Waiting here would hold up the pictures. A viewer asks only for what it has room for, so this much
                    // waits only for one that does not keep to that.
                    let waiting = queued.fetch_add(weight(&bulk), Ordering::Relaxed);
                    ensure!(
                        waiting < MAX_BULK,
                        "the viewer asked for more than it takes"
                    );
                    let _ = waiting_bulk.send(bulk);
                }
                FromAgent::Typed(line) if at_login_page => typed.keep(line),
                // Only the login page's agent has a reason to send it.
                FromAgent::Typed(_) => {}
                FromAgent::Failed { reason } => bail!(reason),
                FromAgent::Started { .. } => bail!("the agent started twice"),
            }
        }
    };
    let confirmations = async {
        loop {
            match mux::read(from_viewer).await? {
                FromViewer::Shown { sequence } => {
                    tell_agent.send(ToAgent::Shown { sequence }).await?;
                }
                FromViewer::Input(input) => {
                    tell_agent.send(ToAgent::Input(input)).await?;
                }
                FromViewer::Clipboard(clipboard) => {
                    log_text("to the host", &clipboard);
                    tell_agent.send(ToAgent::Clipboard(clipboard)).await?;
                }
                FromViewer::Hello { .. } | FromViewer::Code { .. } => {
                    bail!("the viewer said hello twice")
                }
            }
        }
    };
    let mut large = Large::new("to the host");
    let pieces = async {
        let mut from_viewer = connection.accept_uni().await?;
        loop {
            let bulk = mux::read(&mut from_viewer).await?;
            large.log(&bulk);
            tell_agent.send(ToAgent::Bulk(bulk)).await?;
        }
    };
    let result = tokio::select! {
        result = updates => result,
        result = confirmations => result,
        result = mux::send_bulk(connection, bulk) => result,
        result = to_network => result,
        result = pieces => result,
        result = typed.forget_old() => result,
    };
    if has_left(connection) {
        // If it is gone already, it locks by itself, and the rest still has to happen.
        if tell_agent.send(ToAgent::Lock).await.is_err() {
            debug!("the agent was gone before the viewer left");
        }
    }
    drop(tell_agent);
    // Nothing here may end this early: who logged in still has to be known.
    match timeout(PATIENCE, writer.join_next()).await {
        // If the agent is gone, that is what ended the session.
        Ok(Some(Ok(Err(e)))) => debug!("could not tell the agent everything: {e:#}"),
        Ok(Some(Err(e))) => warn!("telling the agent failed: {e}"),
        Ok(Some(Ok(Ok(())))) | Ok(None) => {}
        Err(_) => warn!("the agent was not told everything in time"),
    }
    let user = if result.is_err() {
        host.agents.on_screen().unwrap_or_else(|e| {
            warn!("could not tell who is on the screen: {e:#}");
            0
        })
    } else {
        0
    };
    if result.is_err() && logged_in(at_login_page, user) {
        // Otherwise somebody logged in at the Mac itself, and the next session starts at the lock screen.
        if let Some(line) = typed.take() {
            let checked = spawn_blocking(move || password::verify(user, line.expose())).await?;
            match checked {
                Ok(true) => host.guest().log_in(number, user),
                Ok(false) => info!("somebody logged in at the Mac itself"),
                Err(e) => warn!("could not check who logged in: {e:#}"),
            }
        }
        return Err(LoggedIn.into());
    }
    result
}

/// The session at the login page ended because somebody logged in. The viewer's next one shows their desktop.
#[derive(Debug)]
struct LoggedIn;

impl fmt::Display for LoggedIn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("somebody logged in")
    }
}

impl std::error::Error for LoggedIn {}

/// Whether a session that ended was at the login page, which root has left for a user.
fn logged_in(at_login_page: bool, on_screen: u32) -> bool {
    at_login_page && on_screen != 0
}

/// What the viewer's user ended last at the login page, and when: maybe the password of whoever logs in. Kept only as long as
/// it counts.
#[derive(Default)]
struct LastLine {
    line: Mutex<Option<(tokio::time::Instant, Secret)>>,
    kept: Notify,
}

impl LastLine {
    fn keep(&self, line: Secret) {
        *self.line.lock().unwrap_or_else(PoisonError::into_inner) =
            Some((tokio::time::Instant::now(), line));
        self.kept.notify_one();
    }

    /// What the viewer's user ended just before a login, if they did: maybe the password that logged in.
    fn take(&self) -> Option<Secret> {
        let line = self
            .line
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        line.and_then(|(at, line)| (at.elapsed() < UNLOCKS_WITHIN).then_some(line))
    }

    /// Forgets each line once it no longer counts, so that it is wiped then. Never ends.
    async fn forget_old(&self) -> Result<()> {
        loop {
            let until = {
                let mut line = self.line.lock().unwrap_or_else(PoisonError::into_inner);
                match &*line {
                    Some((at, _)) if at.elapsed() >= UNLOCKS_WITHIN => {
                        *line = None;
                        None
                    }
                    Some((at, _)) => Some(*at + UNLOCKS_WITHIN),
                    None => None,
                }
            };
            match until {
                // A newer one only comes later.
                Some(until) => tokio::time::sleep_until(until).await,
                None => self.kept.notified().await,
            }
        }
    }
}

/// What a piece needs while it waits, also if it is very small.
fn weight(bulk: &Bulk) -> usize {
    let contents = match bulk {
        Bulk::Piece { bytes, .. } => bytes.len(),
        Bulk::Done { .. } => 0,
    };
    contents + size_of::<Bulk>()
}

#[cfg(test)]
mod tests {
    use std::{fs, net::SocketAddr, path::PathBuf};

    use engine::{Frame, Picture, Receiver, Sender};
    use mux::{Code, HOST_NAME, Keys, Side, Transport};
    use proto::{Contents, Cursor, Update};
    use tokio::net::UnixStream;

    use super::*;
    use crate::{agent, devices};

    const VISITOR: &str = "alice@example.com on alices-macbook";

    fn alice() -> Visitor {
        Visitor {
            login: "alice@example.com".to_owned(),
            name: VISITOR.to_owned(),
        }
    }

    /// A daemon on this Mac's own network, with keys for both sides.
    struct Daemon {
        folder: PathBuf,
        address: SocketAddr,
        transport: Transport,
        /// What it said about who is connected, in order.
        seen: Arc<Mutex<Vec<Option<String>>>>,
    }

    impl Daemon {
        /// `console` belongs to whoever is on the screen, by default us.
        fn start(test: &str, console: Option<&str>) -> Self {
            let who: WhoIs = Box::new(|_| Box::pin(async { Ok(Some(alice())) }));
            Self::with_who(test, console, who)
        }

        fn with_who(test: &str, console: Option<&str>, who: WhoIs) -> Self {
            let folder = std::env::temp_dir().join(format!("rdd-{}-{test}", std::process::id()));
            let example = concat!(env!("CARGO_MANIFEST_DIR"), "/../../config/daemon.yaml");
            let transport = mux::load::<crate::Config>(example.as_ref())
                .unwrap()
                .transport;
            let keys = Keys::open(&folder, Side::Host).unwrap();
            let devices = Devices::load(devices::tests::config(&folder)).unwrap();
            let viewer = Keys::open(&folder, Side::Viewer).unwrap().identity();
            let address = [127, 0, 0, 1].into();
            devices.pair(viewer, &alice().login, address).unwrap();
            let console = console.map_or_else(|| folder.clone(), PathBuf::from);
            let socket = folder.join("agent.sock");
            let agents = agent::listen(&agent::Config {
                socket,
                console,
                identifier: "com.example.agent".into(),
            })
            .unwrap();
            let key = keys.identity();
            let server = mux::host_config(keys, &transport).unwrap();
            let endpoint = Endpoint::server(server, ([127, 0, 0, 1], 0).into()).unwrap();
            let address = endpoint.local_addr().unwrap();
            let seen = Arc::new(Mutex::new(Vec::new()));
            let visits = Visits {
                who,
                seen: Box::new({
                    let seen = seen.clone();
                    move |visitor| seen.lock().unwrap().push(visitor.map(str::to_owned))
                }),
            };
            tokio::spawn(serve((endpoint, key), agents, devices, 30, visits));
            Self {
                folder,
                address,
                transport,
                seen,
            }
        }

        fn seen(&self) -> Vec<Option<String>> {
            self.seen.lock().unwrap().clone()
        }

        async fn agent(&self) -> UnixStream {
            let socket = self.folder.join("agent.sock");
            UnixStream::connect(socket).await.unwrap()
        }

        /// Makes a code, and uses it to let the viewer in.
        async fn let_in(&self) {
            let (code, _) = devices::tests::config(&self.folder).new_code().unwrap();
            let (connection, _send, _receive) = self.viewer_with(VERSION, Some(&code)).await;
            assert!(!wants_code(&connection).await);
        }

        async fn viewer(&self, version: u16) -> (Connection, SendStream, RecvStream) {
            self.viewer_with(version, None).await
        }

        async fn viewer_with(
            &self,
            version: u16,
            code: Option<&Code>,
        ) -> (Connection, SendStream, RecvStream) {
            let mut endpoint = Endpoint::client(([127, 0, 0, 1], 0).into()).unwrap();
            let keys = Keys::open(&self.folder, Side::Viewer).unwrap();
            let host = Keys::open(&self.folder, Side::Host).unwrap().identity();
            let config = mux::viewer_config(&keys, Some(host), &self.transport).unwrap();
            endpoint.set_default_client_config(config);
            let connection = endpoint.connect(self.address, HOST_NAME).unwrap();
            let connection = connection.await.unwrap();
            let (mut send, receive) = connection.open_bi().await.unwrap();
            if let Some(code) = code {
                let proof = code.proof(&connection, host, keys.identity()).unwrap();
                mux::write(&mut send, &FromViewer::Code { proof })
                    .await
                    .unwrap();
            }
            let size = size();
            mux::write(&mut send, &FromViewer::Hello { version, size })
                .await
                .unwrap();
            (connection, send, receive)
        }
    }

    impl Drop for Daemon {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.folder).unwrap();
        }
    }

    fn size() -> Size {
        Size::new(800, 600).unwrap()
    }

    /// A different picture every time.
    fn pixels(number: usize) -> Vec<u8> {
        (0..800 * 600 * 4)
            .map(|i| (i / 999 * (number + 1) % 251) as u8)
            .collect()
    }

    /// Sends `count` pictures, and returns what the viewer confirmed.
    async fn serve_pictures(mut stream: UnixStream, count: usize) -> Result<Vec<u64>> {
        let ToAgent::Start { size, .. } = mux::read(&mut stream).await? else {
            bail!("no start");
        };
        mux::write(&mut stream, &FromAgent::Started { size }).await?;
        let mut sender = Sender::new(size)?;
        let mut confirmed = Vec::new();
        for number in 0..count {
            let pixels = pixels(number);
            let frame = Frame::new(&pixels, 800 * 4, 800, 600).unwrap();
            let body = sender.update(&frame, usize::MAX)?.unwrap().body;
            let sequence = number as u64;
            let update = FromAgent::Update(Update { sequence, body });
            mux::write(&mut stream, &update).await?;
            let ToAgent::Shown { sequence } = mux::read(&mut stream).await? else {
                bail!("started twice");
            };
            confirmed.push(sequence);
        }
        let reason = "that was all".to_owned();
        mux::write(&mut stream, &FromAgent::Failed { reason }).await?;
        Ok(confirmed)
    }

    #[tokio::test]
    async fn pictures_arrive_exactly_and_the_reason_for_the_end_too() {
        let daemon = Daemon::start("pictures", None);
        let agent = tokio::spawn(serve_pictures(daemon.agent().await, 20));
        let (_connection, mut send, mut receive) = daemon.viewer(VERSION).await;
        let welcome = mux::read::<ToViewer>(&mut receive).await.unwrap();
        assert_eq!(welcome, ToViewer::Welcome { size: size() });
        let mut viewer = Receiver::new(size()).unwrap();
        for number in 0..20 {
            let ToViewer::Update(update) = mux::read(&mut receive).await.unwrap() else {
                panic!("not an update");
            };
            viewer.apply(&update.body).unwrap();
            let whole = engine::Rect {
                x: 0,
                y: 0,
                width: 800,
                height: 600,
            };
            let picture: &Picture = viewer.picture();
            assert!(picture.from(&whole) == pixels(number));
            let sequence = update.sequence;
            mux::write(&mut send, &FromViewer::Shown { sequence })
                .await
                .unwrap();
        }
        let reason = "that was all".into();
        let goodbye = mux::read::<ToViewer>(&mut receive).await.unwrap();
        assert_eq!(goodbye, ToViewer::Goodbye { reason });
        let confirmed = agent.await.unwrap().unwrap();
        assert_eq!(confirmed, (0..20).collect::<Vec<_>>());
    }

    #[tokio::test]
    async fn the_agent_and_the_status_learn_who_connects() {
        let daemon = Daemon::start("visitor", None);
        let mut agent = daemon.agent().await;
        let (connection, _send, mut receive) = daemon.viewer(VERSION).await;
        let ToAgent::Start { size, visitor, .. } = mux::read(&mut agent).await.unwrap() else {
            panic!("no start");
        };
        assert_eq!(visitor, VISITOR);
        mux::write(&mut agent, &FromAgent::Started { size })
            .await
            .unwrap();
        let welcome = mux::read::<ToViewer>(&mut receive).await.unwrap();
        assert_eq!(welcome, ToViewer::Welcome { size });
        assert_eq!(daemon.seen(), [Some(VISITOR.to_owned())]);
        connection.close(mux::LEFT.into(), b"left");
        assert!(matches!(mux::read(&mut agent).await, Ok(ToAgent::Lock)));
        let gone = async {
            while daemon.seen().len() < 2 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        timeout(PATIENCE, gone).await.unwrap();
        assert_eq!(daemon.seen(), [Some(VISITOR.to_owned()), None]);
    }

    #[tokio::test]
    async fn whoever_is_not_known_to_be_allowed_is_turned_away() {
        let hangs: WhoIs = Box::new(|_| Box::pin(std::future::pending()));
        let nobody: WhoIs = Box::new(|_| Box::pin(async { Ok(None) }));
        let fails: WhoIs = Box::new(|_| Box::pin(async { bail!("no netmap") }));
        for (test, who, expected) in [
            ("hangs", hangs, "in time"),
            ("nobody", nobody, "not on the host's list"),
            ("fails", fails, "no netmap"),
        ] {
            let daemon = Daemon::with_who(test, None, who);
            let _agent = daemon.agent().await;
            let (_connection, _send, mut receive) = daemon.viewer(VERSION).await;
            let goodbye = timeout(PATIENCE, mux::read(&mut receive)).await.unwrap();
            let Ok(ToViewer::Goodbye { reason }) = goodbye else {
                panic!("let in: {goodbye:?}");
            };
            assert!(reason.contains(expected), "{reason}");
            assert!(daemon.seen().is_empty());
        }
    }

    /// The device's key alone does not let another user go on with the desktop that is open.
    #[tokio::test]
    async fn another_user_with_the_same_key_has_to_log_in() {
        let login = Arc::new(Mutex::new("alice@example.com"));
        let who: WhoIs = Box::new({
            let login = login.clone();
            move |_| {
                let login = login.lock().unwrap().to_owned();
                let name = login.clone();
                Box::pin(async move { Ok(Some(Visitor { login, name })) })
            }
        });
        let daemon = Daemon::with_who("users", None, who);
        let guarded = async || {
            let mut agent = daemon.agent().await;
            let (connection, _send, mut receive) = daemon.viewer(VERSION).await;
            let ToAgent::Start { size, guarded, .. } = mux::read(&mut agent).await.unwrap() else {
                panic!("no start");
            };
            // The last one arrives after the daemon has handled what came before.
            for message in [
                FromAgent::Started { size },
                FromAgent::Open,
                FromAgent::ClipboardReady,
            ] {
                mux::write(&mut agent, &message).await.unwrap();
            }
            for _ in 0..2 {
                mux::read::<ToViewer>(&mut receive).await.unwrap();
            }
            connection.close(0_u8.into(), b"");
            assert!(mux::read::<ToAgent>(&mut agent).await.is_err());
            guarded
        };
        assert!(guarded().await);
        assert!(!guarded().await);
        // Somebody has to let them in.
        *login.lock().unwrap() = "bob@example.com";
        daemon.let_in().await;
        assert!(guarded().await);
    }

    /// How the connection ends, when there is no agent.
    async fn wants_code(connection: &Connection) -> bool {
        matches!(connection.closed().await, ConnectionError::ApplicationClosed(reason)
            if reason.error_code == mux::NEEDS_CODE.into())
    }

    #[tokio::test]
    async fn a_new_device_needs_a_code() {
        let who: WhoIs = Box::new(|_| {
            let (login, name) = ("bob@example.com".to_owned(), String::new());
            Box::pin(async { Ok(Some(Visitor { login, name })) })
        });
        let daemon = Daemon::with_who("new", None, who);
        let (connection, _send, mut receive) = daemon.viewer(VERSION).await;
        let goodbye = mux::read(&mut receive).await.unwrap();
        // For viewers that know nothing of codes.
        assert!(matches!(goodbye, ToViewer::Goodbye { reason } if reason.contains("Update")));
        assert!(wants_code(&connection).await);

        let (code, _) = devices::tests::config(&daemon.folder).new_code().unwrap();
        let wrong = Code::random().unwrap();
        let (connection, _send, _receive) = daemon.viewer_with(VERSION, Some(&wrong)).await;
        assert!(wants_code(&connection).await);
        // Logging in may take more than one connection.
        for _ in 0..2 {
            let (connection, _send, _receive) = daemon.viewer_with(VERSION, Some(&code)).await;
            assert!(!wants_code(&connection).await);
        }
        assert!(!daemon.folder.join("new-code.yaml").exists());
    }

    #[tokio::test]
    async fn a_new_viewer_replaces_the_old_one() {
        let daemon = Daemon::start("replace", None);
        let _agent = tokio::spawn(serve_pictures(daemon.agent().await, 1));
        let (first, _send, mut receive) = daemon.viewer(VERSION).await;
        mux::read::<ToViewer>(&mut receive).await.unwrap();
        // The whole picture, because quinn 0.11.19 holds even the reason for closing back while too much is on its way, and
        // the viewer then only learns that the connection is gone.
        mux::read::<ToViewer>(&mut receive).await.unwrap();
        // The agent has not noticed yet and connects later.
        let (_second, _send, mut receive) = daemon.viewer(VERSION).await;
        let reason = first.closed().await;
        let is_replaced = matches!(&reason, ConnectionError::ApplicationClosed(why)
            if why.error_code == mux::REPLACED.into());
        assert!(is_replaced, "{reason}");
        let _agent = tokio::spawn(serve_pictures(daemon.agent().await, 1));
        let welcome = mux::read::<ToViewer>(&mut receive).await.unwrap();
        assert_eq!(welcome, ToViewer::Welcome { size: size() });
    }

    #[tokio::test]
    async fn hides_the_desktop_until_the_user_has_logged_in() {
        let daemon = Daemon::start("guard", None);
        // One session: returns whether it was guarded, and says that the user has logged in if `log_in`.
        let session = async |log_in, left: u8| {
            let mut agent = daemon.agent().await;
            let (connection, _send, mut receive) = daemon.viewer(VERSION).await;
            let ToAgent::Start { size, guarded, .. } = mux::read(&mut agent).await.unwrap() else {
                panic!("no start");
            };
            let started = FromAgent::Started { size };
            mux::write(&mut agent, &started).await.unwrap();
            if log_in {
                mux::write(&mut agent, &FromAgent::Open).await.unwrap();
            }
            // Arrives after the daemon has handled what came before.
            let body = Vec::new();
            let update = FromAgent::Update(Update { sequence: 0, body });
            mux::write(&mut agent, &update).await.unwrap();
            for _ in 0..2 {
                mux::read::<ToViewer>(&mut receive).await.unwrap();
            }
            connection.close(left.into(), b"");
            let locks = matches!(mux::read(&mut agent).await, Ok(ToAgent::Lock));
            (guarded, locks)
        };
        assert_eq!(session(false, 0).await, (true, false));
        assert_eq!(session(true, 0).await, (true, false));
        assert_eq!(session(false, mux::LEFT).await, (false, true));
        assert_eq!(session(false, 0).await, (true, false));
    }

    #[tokio::test]
    async fn passes_the_clipboard_on_in_both_directions() {
        let daemon = Daemon::start("clipboard", None);
        let mut agent = daemon.agent().await;
        let (connection, mut send, mut receive) = daemon.viewer(VERSION).await;
        mux::read::<ToAgent>(&mut agent).await.unwrap();
        let started = FromAgent::Started { size: size() };
        mux::write(&mut agent, &started).await.unwrap();
        mux::read::<ToViewer>(&mut receive).await.unwrap();

        let ready = FromAgent::ClipboardReady;
        mux::write(&mut agent, &ready).await.unwrap();
        let ready = mux::read::<ToViewer>(&mut receive).await.unwrap();
        assert_eq!(ready, ToViewer::ClipboardReady);
        let text = "x".repeat(Clipboard::MAX_TEXT);
        for message in [
            offer(true, 2),
            Clipboard::Fetch { number: 3 },
            Clipboard::Text { number: 3, text },
        ] {
            let up = FromAgent::Clipboard(message.clone());
            let (sent, there) = tokio::join!(
                mux::write(&mut agent, &up),
                mux::read::<ToViewer>(&mut receive)
            );
            sent.unwrap();
            assert!(there.unwrap() == ToViewer::Clipboard(message.clone()));
            let down = FromViewer::Clipboard(message.clone());
            let (sent, there) = tokio::join!(
                mux::write(&mut send, &down),
                mux::read::<ToAgent>(&mut agent)
            );
            sent.unwrap();
            assert!(there.unwrap() == ToAgent::Clipboard(message));
        }

        // Large things have streams of their own, which do not exist before.
        let mut up = connection.open_uni().await.unwrap();
        let mut down = None;
        for number in 0..100 {
            let piece = Bulk::Piece {
                transfer: 1,
                bytes: vec![number; Bulk::MAX_PIECE],
            };
            let sent = FromAgent::Bulk(piece.clone());
            mux::write(&mut agent, &sent).await.unwrap();
            if down.is_none() {
                down = Some(connection.accept_uni().await.unwrap());
            }
            let there = mux::read::<Bulk>(down.as_mut().unwrap()).await.unwrap();
            assert!(there == piece);
            let (sent, there) = tokio::join!(
                mux::write(&mut up, &piece),
                mux::read::<ToAgent>(&mut agent)
            );
            sent.unwrap();
            assert!(there.unwrap() == ToAgent::Bulk(piece));
        }
    }

    /// Many small files are many small pieces, which arrive faster than the network takes them.
    #[tokio::test]
    async fn a_flood_of_small_pieces_does_not_end_the_session() {
        const COUNT: u32 = 20_000;
        let daemon = Daemon::start("flood", None);
        let mut agent = daemon.agent().await;
        let (connection, _send, mut receive) = daemon.viewer(VERSION).await;
        mux::read::<ToAgent>(&mut agent).await.unwrap();
        let started = FromAgent::Started { size: size() };
        mux::write(&mut agent, &started).await.unwrap();
        mux::read::<ToViewer>(&mut receive).await.unwrap();
        for number in 0..COUNT {
            let bytes = number.to_le_bytes().to_vec();
            let piece = FromAgent::Bulk(Bulk::Piece { transfer: 1, bytes });
            mux::write(&mut agent, &piece).await.unwrap();
        }
        // Not held up by them.
        mux::write(&mut agent, &FromAgent::ClipboardReady)
            .await
            .unwrap();
        let ready = mux::read::<ToViewer>(&mut receive).await.unwrap();
        assert_eq!(ready, ToViewer::ClipboardReady);
        let mut down = connection.accept_uni().await.unwrap();
        for number in 0..COUNT {
            let bytes = number.to_le_bytes().to_vec();
            let there = mux::read::<Bulk>(&mut down).await.unwrap();
            assert!(there == Bulk::Piece { transfer: 1, bytes });
        }
    }

    #[tokio::test(start_paused = true)]
    async fn only_what_was_typed_just_before_counts() {
        let line = |text: &str| Secret::new(text.into());
        let last = LastLine::default();
        assert!(last.take().is_none());
        last.keep(line("first"));
        assert_eq!(last.take(), Some(line("first")));
        assert!(last.take().is_none());
        last.keep(line("old"));
        tokio::time::advance(UNLOCKS_WITHIN).await;
        assert!(last.take().is_none());
    }

    /// A line is not kept for longer than it counts, even when nobody asks for it.
    #[tokio::test(start_paused = true)]
    async fn an_old_line_is_forgotten() {
        let last = LastLine::default();
        let kept = |last: &LastLine| last.line.lock().unwrap().is_some();
        let forget = last.forget_old();
        tokio::pin!(forget);
        let run = async |forget: &mut std::pin::Pin<&mut _>, how_long| {
            tokio::select! {
                result = forget => panic!("it ended: {result:?}"),
                () = tokio::time::sleep(how_long) => {}
            }
        };
        last.keep(Secret::new("first".into()));
        run(&mut forget, UNLOCKS_WITHIN / 2).await;
        // A newer one counts from when it came.
        last.keep(Secret::new("second".into()));
        run(&mut forget, UNLOCKS_WITHIN / 2 + Duration::from_secs(1)).await;
        assert!(kept(&last));
        run(&mut forget, UNLOCKS_WITHIN / 2).await;
        assert!(!kept(&last));
    }

    fn offer(text: bool, files: u16) -> Clipboard {
        Clipboard::Offer {
            number: 3,
            private: true,
            contents: Contents {
                text,
                image: false,
                files,
            },
        }
    }

    /// Whoever leaves while something large is on its way still locks the host.
    #[tokio::test]
    async fn the_last_message_to_the_agent_is_never_cut_off() {
        let daemon = Daemon::start("cut", None);
        let mut agent = daemon.agent().await;
        let (connection, _send, mut receive) = daemon.viewer(VERSION).await;
        mux::read::<ToAgent>(&mut agent).await.unwrap();
        let started = FromAgent::Started { size: size() };
        mux::write(&mut agent, &started).await.unwrap();
        mux::read::<ToViewer>(&mut receive).await.unwrap();
        let mut up = connection.open_uni().await.unwrap();
        let piece = Bulk::Piece {
            transfer: 1,
            bytes: vec![0; Bulk::MAX_PIECE],
        };
        // The agent does not read yet, so that the socket is full.
        for _ in 0..12 {
            mux::write(&mut up, &piece).await.unwrap();
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        connection.close(mux::LEFT.into(), b"");
        tokio::time::sleep(Duration::from_millis(300)).await;
        let mut pieces = 0;
        loop {
            match mux::read::<ToAgent>(&mut agent).await.unwrap() {
                ToAgent::Bulk(bulk) => assert!(bulk == piece),
                last => break assert_eq!(last, ToAgent::Lock),
            }
            pieces += 1;
        }
        assert_eq!(pieces, 12);
    }

    #[tokio::test]
    async fn older_viewers_hear_only_of_copied_text() {
        let daemon = Daemon::start("older", None);
        let mut agent = daemon.agent().await;
        let (_connection, _send, mut receive) = daemon.viewer(WITH_CURSOR).await;
        mux::read::<ToAgent>(&mut agent).await.unwrap();
        mux::write(&mut agent, &FromAgent::Started { size: size() })
            .await
            .unwrap();
        mux::read::<ToViewer>(&mut receive).await.unwrap();
        // Files alone, and then both.
        for files in [offer(false, 2), offer(true, 2)] {
            let message = FromAgent::Clipboard(files);
            mux::write(&mut agent, &message).await.unwrap();
        }
        let there = mux::read::<ToViewer>(&mut receive).await.unwrap();
        assert_eq!(there, ToViewer::Clipboard(offer(true, 0)));
    }

    #[tokio::test]
    async fn only_new_viewers_hear_about_the_pointer() {
        let daemon = Daemon::start("pointer", None);
        let cursor = Cursor {
            width: 2,
            height: 1,
            x: 1,
            y: 0,
            body: vec![1, 2, 3],
        };
        for (version, expected) in [
            (OLDEST, ToViewer::ClipboardReady),
            (VERSION, ToViewer::Cursor(cursor.clone())),
        ] {
            let mut agent = daemon.agent().await;
            let (_connection, _send, mut receive) = daemon.viewer(version).await;
            mux::read::<ToAgent>(&mut agent).await.unwrap();
            let started = FromAgent::Started { size: size() };
            let pointer = FromAgent::Cursor(cursor.clone());
            for message in [started, pointer, FromAgent::ClipboardReady] {
                mux::write(&mut agent, &message).await.unwrap();
            }
            mux::read::<ToViewer>(&mut receive).await.unwrap();
            let next = mux::read::<ToViewer>(&mut receive).await.unwrap();
            assert_eq!(next, expected);
        }
    }

    #[tokio::test]
    async fn remembers_a_device_only_after_its_user_has_logged_in() {
        const NEW: &str = "bob@example.com";
        let who: WhoIs = Box::new(|_| {
            let (login, name) = (NEW.to_owned(), NEW.to_owned());
            Box::pin(async { Ok(Some(Visitor { login, name })) })
        });
        let daemon = Daemon::with_who("pair", None, who);
        let devices = || fs::read_to_string(daemon.folder.join("devices.yaml")).unwrap();
        daemon.let_in().await;
        let mut agent = daemon.agent().await;
        let (_connection, _send, mut receive) = daemon.viewer(VERSION).await;
        let ToAgent::Start { size, .. } = mux::read(&mut agent).await.unwrap() else {
            panic!("no start");
        };
        let started = FromAgent::Started { size };
        mux::write(&mut agent, &started).await.unwrap();
        mux::read::<ToViewer>(&mut receive).await.unwrap();
        assert!(!devices().contains(NEW));
        mux::write(&mut agent, &FromAgent::Open).await.unwrap();
        // Arrives after the daemon has handled what came before.
        let body = Vec::new();
        let update = FromAgent::Update(Update { sequence: 0, body });
        mux::write(&mut agent, &update).await.unwrap();
        mux::read::<ToViewer>(&mut receive).await.unwrap();
        let paired = devices();
        assert!(paired.contains(NEW), "{paired}");
        let viewer = Keys::open(&daemon.folder, Side::Viewer).unwrap().identity();
        assert!(paired.contains(&viewer.to_string()), "{paired}");
    }

    #[tokio::test]
    async fn says_why_it_refuses() {
        let goodbye = async |daemon: &Daemon, version| {
            let (_connection, _send, mut receive) = daemon.viewer(version).await;
            match mux::read(&mut receive).await.unwrap() {
                ToViewer::Goodbye { reason } => reason,
                other => panic!("{other:?}"),
            }
        };
        // The root folder is not ours, so somebody else is on the screen.
        let daemon = Daemon::start("refuse", Some("/"));
        let mut agent = daemon.agent().await;
        assert!(mux::read::<ToAgent>(&mut agent).await.is_err());
        let reason = goodbye(&daemon, VERSION).await;
        assert!(reason.contains("agent is not running"), "{reason}");
        let reason = goodbye(&daemon, VERSION + 1).await;
        assert!(reason.contains("version"), "{reason}");
    }

    #[test]
    fn only_the_login_page_ends_with_a_login() {
        assert!(logged_in(true, 502));
        assert!(!logged_in(true, 0));
        assert!(!logged_in(false, 502));
    }
}
