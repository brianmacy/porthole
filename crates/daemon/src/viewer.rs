//! Connects each viewer to the agent.

use std::{
    convert::Infallible,
    fmt,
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
use mux::{Arrived, Buffered, Identity, Lanes, Outbox, Packed, Socket};
use proto::{
    Bulk, First, FromAgent, FromViewer, Lane, OLDEST, Passed, Secret, Size, ToAgent, ToViewer,
    UNLOCKS_WITHIN, VERSION, WITH_CURSOR,
};
use quinn::{Connection, ConnectionError, Endpoint, RecvStream, SendStream};
use tokio::{sync::Notify, task::spawn_blocking, time::timeout};
use tracing::{debug, info, warn};

use tailnet::Visitor;

use crate::{
    agent::Agents,
    devices::{Devices, NeedsCode},
    guest::{Guest, Who},
    waiting::{Place, Places},
};

/// For the viewer's first message, and for the last one to arrive there.
const PATIENCE: Duration = Duration::from_secs(5);
/// An agent needs a moment to connect again after a session, and to create the screen.
const AGENT_PATIENCE: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 10 });

/// Tailscale knows who is at an address at once, so a lookup that takes longer is not waited for.
const WHO_PATIENCE: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 3 });

/// Who is at an address now, or that nobody is who may connect.
pub type WhoIs = Box<
    dyn Fn(IpAddr) -> Pin<Box<dyn Future<Output = Result<Option<Visitor>>> + Send>> + Send + Sync,
>;
/// Who is connected now, or that nobody is any more.
pub type Seen = Box<dyn Fn(Option<&str>) + Send + Sync>;

/// Who connects, for the menu bar on the host. See ADR 0015.
pub struct Visits {
    /// Asked for each connection.
    pub who: WhoIs,
    /// Told whenever it changes.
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
    let places = Arc::new(Places::default());
    while let Some(incoming) = endpoint.accept().await {
        let from = incoming.remote_address();
        let host = host.clone();
        let place = places.take(from.ip());
        tokio::spawn(async move {
            let served = async {
                let connection = match incoming.await {
                    Ok(connection) => connection,
                    Err(e) => return warn!(%from, "a viewer did not get in: {e}"),
                };
                info!(%from, "a viewer connected");
                match session(&connection, &host, &place).await {
                    Ok(()) => info!(%from, "the session ended"),
                    Err(e) => info!(%from, "the session ended: {e:#}"),
                }
                connection.close(0_u8.into(), b"the session ended");
            };
            tokio::select! {
                () = served => {}
                // Only before it was let in. Dropping the connection closes it.
                () = place.lost() => {}
            }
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

async fn session(connection: &Connection, host: &Host, place: &Place) -> Result<()> {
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
        ensure!(place.leave(), "newer connections took its place");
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

/// Logs what is passed on in one direction: only how much was copied, never what.
struct Copied {
    direction: &'static str,
    /// Of the picture or files that are on their way.
    bytes: AtomicUsize,
}

impl Copied {
    fn new(direction: &'static str) -> Self {
        let bytes = AtomicUsize::new(0);
        Self { direction, bytes }
    }

    fn log(&self, message: &Packed) {
        let direction = self.direction;
        match message.tell() {
            Some(Passed::Text(bytes)) if bytes > 0 => info!(direction, bytes, "copied text"),
            Some(Passed::Piece(bytes)) => {
                self.bytes.fetch_add(bytes, Ordering::Relaxed);
            }
            Some(Passed::Done { whole }) => {
                let bytes = self.bytes.swap(0, Ordering::Relaxed);
                info!(direction, bytes, whole, "copied a picture or files");
            }
            Some(Passed::Text(_)) | None => {}
        }
    }
}

/// Passes on what comes from the viewer.
struct ToHost {
    agent: Lanes,
    copied: Copied,
}

impl ToHost {
    /// Everything from a stream that may hold anything but [`Bulk`]. Waits while the agent does not keep up in that lane.
    async fn pass(&self, from: &mut RecvStream) -> Result<()> {
        loop {
            match mux::read_to_pass(from).await? {
                Arrived::Unopened(message) => self.pass_unopened(message).await?,
                Arrived::Message(FromViewer::Input(input)) => {
                    let input = Packed::new(&ToAgent::Input(input));
                    self.agent.send(input).await?;
                }
                Arrived::Message(FromViewer::Clipboard(clipboard)) => {
                    let clipboard = Packed::new(&ToAgent::Clipboard(clipboard));
                    self.agent.send(clipboard).await?;
                }
                Arrived::Message(FromViewer::Hello { .. } | FromViewer::Code { .. }) => {
                    bail!("the viewer said hello twice")
                }
                Arrived::Message(FromViewer::Shown { .. } | FromViewer::NoVideo) => {
                    bail!("it is never opened")
                }
            }
        }
    }

    async fn pass_unopened(&self, message: Packed) -> Result<()> {
        self.copied.log(&message);
        self.agent.send(message).await
    }

    /// The next stream that the viewer opens.
    async fn pass_another(&self, connection: &Connection) -> Result<()> {
        let (lane, mut from) = mux::accept(connection).await?;
        if lane != Lane::Bulk {
            return self.pass(&mut from).await;
        }
        loop {
            match mux::read_to_pass::<Bulk>(&mut from).await? {
                Arrived::Unopened(message) => self.pass_unopened(message).await?,
                Arrived::Message(_) => bail!("it is never opened"),
            }
        }
    }
}

/// What shows that the viewer knows the code for new devices, if it has sent that.
type Proof = Option<[u8; 32]>;

/// Returns also the viewer's version and the screen it would like. Anything but these two is refused before it is read.
async fn greet(from_viewer: &mut RecvStream) -> Result<(Proof, (u16, Size))> {
    let First(mut first) = timeout(PATIENCE, mux::read(from_viewer)).await??;
    let mut shown = None;
    if let FromViewer::Code { proof } = first {
        shown = Some(proof);
        First(first) = timeout(PATIENCE, mux::read(from_viewer)).await??;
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
    mux::widen(&agent)?;
    let (from_agent, to_agent) = agent.into_split();
    let (mut from_agent, mut to_agent) = (Buffered::new(from_agent), Socket::new(to_agent));
    let start = ToAgent::Start {
        size,
        guarded,
        lock_after: host.lock_after,
        visitor: visitor.clone(),
    };
    to_agent.write(&start).await?;
    let size = match timeout(AGENT_PATIENCE, mux::read(&mut from_agent)).await?? {
        FromAgent::Started { size } => size,
        FromAgent::Failed { reason } => bail!(reason),
        _ => bail!("the agent sent something else before it started"),
    };
    info!(width = size.width(), height = size.height(), "showing");
    host.visited(number, Some(&visitor));
    mux::write(to_viewer, &ToViewer::Welcome { size }).await?;

    let typed = LastLine::default();
    let (viewer, mut to_network) = Lanes::on(connection);
    let (agent, mut to_agent) = Outbox::new(to_agent);
    // Never waits for the network, or a new pointer would wait behind a picture. The agent sends only as many pictures as the
    // viewer shows, and a viewer asks only for what it has room for.
    let updates = async {
        let copied = Copied::new("from the host");
        loop {
            let message = match mux::read_to_pass(&mut from_agent).await? {
                Arrived::Message(message) => message,
                Arrived::Unopened(message) => {
                    copied.log(&message);
                    viewer.push(message)?;
                    continue;
                }
            };
            match message {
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
                    viewer.push(Packed::new(&ToViewer::Cursor(cursor)))?;
                }
                FromAgent::ClipboardReady => {
                    viewer.push(Packed::new(&ToViewer::ClipboardReady))?;
                }
                FromAgent::Clipboard(clipboard) => {
                    if let Some(clipboard) = clipboard.for_version(version) {
                        viewer.push(Packed::new(&ToViewer::Clipboard(clipboard)))?;
                    }
                }
                FromAgent::Typed(line) if at_login_page => typed.keep(line),
                // Only the login page's agent has a reason to send it.
                FromAgent::Typed(_) => {}
                FromAgent::Failed { reason } => bail!(reason),
                FromAgent::Started { .. } => bail!("the agent started twice"),
                FromAgent::Update(_) | FromAgent::Video(_) | FromAgent::Bulk(_) => {
                    bail!("it is never opened")
                }
            }
        }
    };
    let to_host = ToHost {
        agent,
        copied: Copied::new("to the host"),
    };
    let telling = async {
        if let Err(e) = to_agent.send().await {
            debug!("could not tell the agent: {e:#}");
        }
        // What it has said last is why the session ends.
        std::future::pending().await
    };
    let [main, others @ ..] = &mut to_network;
    let result = tokio::select! {
        result = updates => result,
        result = main.send(to_viewer) => result,
        result = mux::send_others(connection, others) => result.map(|never| match never {}),
        result = to_host.pass(from_viewer) => result,
        // One for each lane.
        result = to_host.pass_another(connection) => result,
        result = to_host.pass_another(connection) => result,
        result = to_host.pass_another(connection) => result,
        result = telling => result,
        result = typed.forget_old() => result,
    };
    let left = has_left(connection);
    let tell = async {
        if left {
            // Whatever the viewer still had waiting there is not done any more, and cannot hold this up.
            to_agent.finish_with(&ToAgent::Lock).await
        } else {
            to_agent.finish().await
        }
    };
    // Nothing here may end this early: who logged in still has to be known.
    match timeout(PATIENCE, tell).await {
        Ok(Ok(())) => {}
        // It still locks by itself, but only after its grace time.
        Ok(Err(e)) if left => warn!("could not tell the agent to lock: {e:#}"),
        // If the agent is gone, that is what ended the session, and it locks by itself.
        Ok(Err(e)) => debug!("could not tell the agent everything: {e:#}"),
        Err(_) => warn!(left, "the agent was not told everything in time"),
    }
    // Or the reason for the end would come in the middle of a message.
    drop(viewer);
    if connection.close_reason().is_none()
        && let Ok(Err(e)) | Err(e) = timeout(PATIENCE, main.send(to_viewer))
            .await
            .map_err(anyhow::Error::from)
    {
        debug!("could not tell the viewer everything: {e:#}");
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
    /// Nothing doesn't take the place of something: maybe another Return while the Mac still logs in.
    fn keep(&self, line: Secret) {
        let mut last = self.line.lock().unwrap_or_else(PoisonError::into_inner);
        if line.expose().is_empty() && last.is_some() {
            return;
        }
        *last = Some((tokio::time::Instant::now(), line));
        drop(last);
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

#[cfg(test)]
mod tests {
    use std::{fs, net::SocketAddr, path::PathBuf};

    use engine::{Frame, Picture, Receiver, Sender};
    use mux::{Code, HOST_NAME, Keys, Side, Transport};
    use proto::{Clipboard, Contents, Cursor, HEADER, Message, Update, WITH_FULL, WITH_LANES};
    use tokio::net::UnixStream;

    use super::*;
    use crate::{agent, devices, waiting::PER_ADDRESS};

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
            let agents = agent::listen(&agent::Config {
                console,
                ..agent::tests::config(&folder)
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
            let connection = self.connect(version).await;
            let (mut send, receive) = connection.open_bi().await.unwrap();
            if let Some(code) = code {
                let host = Keys::open(&self.folder, Side::Host).unwrap().identity();
                let viewer = Keys::open(&self.folder, Side::Viewer).unwrap().identity();
                let proof = code.proof(&connection, host, viewer).unwrap();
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

        /// Says nothing yet.
        async fn connect(&self, version: u16) -> Connection {
            let mut endpoint = Endpoint::client(([127, 0, 0, 1], 0).into()).unwrap();
            let keys = Keys::open(&self.folder, Side::Viewer).unwrap();
            let host = Keys::open(&self.folder, Side::Host).unwrap().identity();
            // As the viewers of that version do.
            let config =
                mux::older_viewer_config(version, &keys, Some(host), &self.transport).unwrap();
            endpoint.set_default_client_config(config);
            let connection = endpoint.connect(self.address, HOST_NAME).unwrap();
            connection.await.unwrap()
        }
    }

    impl Drop for Daemon {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.folder).unwrap();
        }
    }

    /// The next stream that the daemon opens, which has to be this lane's.
    async fn accept(connection: &Connection, expected: Lane) -> RecvStream {
        let (lane, stream) = mux::accept(connection).await.unwrap();
        assert_eq!(lane, expected);
        stream
    }

    /// Opens a stream for a lane, as viewers of this `version` do.
    async fn open(connection: &Connection, version: u16, lane: Lane) -> SendStream {
        let mut stream = connection.open_uni().await.unwrap();
        if version >= WITH_LANES {
            stream.write_all(&[lane.number()]).await.unwrap();
        }
        stream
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
            let update = FromAgent::Update(Update {
                sequence,
                body: body.into(),
            });
            mux::write(&mut stream, &update).await?;
            let ToAgent::Shown { sequence, .. } = mux::read(&mut stream).await? else {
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
        let (connection, mut send, mut receive) = daemon.viewer(VERSION).await;
        let welcome = mux::read::<ToViewer>(&mut receive).await.unwrap();
        assert_eq!(welcome, ToViewer::Welcome { size: size() });
        let mut pictures = accept(&connection, Lane::Pictures).await;
        let mut viewer = Receiver::new(size()).unwrap();
        for number in 0..20 {
            let ToViewer::Update(update) = mux::read(&mut pictures).await.unwrap() else {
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
            mux::write(&mut send, &FromViewer::Shown { sequence, speed: 0 })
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

    /// Before a viewer is let in, it can make the host read no more than a hello takes.
    #[tokio::test]
    async fn nothing_but_a_hello_is_read_at_first() {
        let daemon = Daemon::start("first", None);
        let message = FromViewer::Clipboard(Clipboard::Fetch { number: 1 }).encode();
        let connection = daemon.connect(VERSION).await;
        let (mut send, mut receive) = connection.open_bi().await.unwrap();
        // The rest never comes, and the host doesn't wait for it.
        send.write_all(&message[..HEADER]).await.unwrap();
        let goodbye = timeout(PATIENCE / 2, mux::read(&mut receive)).await;
        let goodbye = goodbye.expect("the host waits for the rest").unwrap();
        assert!(matches!(goodbye, ToViewer::Goodbye { reason } if reason.contains("kind")));
    }

    #[tokio::test]
    async fn connections_that_say_nothing_keep_nobody_out() {
        let daemon = Daemon::start("waiting", None);
        let mut agent = daemon.agent().await;
        let (viewer, _send, _receive) = daemon.viewer(VERSION).await;
        mux::read::<ToAgent>(&mut agent).await.unwrap();
        let mut silent = Vec::new();
        for _ in 0..PER_ADDRESS + 2 {
            silent.push(daemon.connect(VERSION).await);
        }
        // The oldest make room for the others, long before the host has lost its patience with them.
        for connection in &silent[..2] {
            let closed = timeout(PATIENCE / 2, connection.closed()).await;
            closed.expect("it is still there");
        }
        assert!(silent[2..].iter().all(|it| it.close_reason().is_none()));
        // Whoever has been let in stays, and the same device gets in again.
        assert!(viewer.close_reason().is_none());
        let mut agent = daemon.agent().await;
        let (_again, _send, _receive) = daemon.viewer(VERSION).await;
        mux::read::<ToAgent>(&mut agent).await.unwrap();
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
        let mut pictures = accept(&first, Lane::Pictures).await;
        mux::read::<ToViewer>(&mut pictures).await.unwrap();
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
            mux::write(&mut agent, &FromAgent::ClipboardReady)
                .await
                .unwrap();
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

    /// Also for the viewers before [`WITH_LANES`], who get everything but files on one stream.
    #[tokio::test]
    async fn passes_the_clipboard_on_in_both_directions() {
        for version in [WITH_LANES - 1, WITH_LANES, VERSION] {
            let daemon = Daemon::start(&format!("clipboard-{version}"), None);
            let mut agent = daemon.agent().await;
            let (connection, mut send, mut receive) = daemon.viewer(version).await;
            mux::read::<ToAgent>(&mut agent).await.unwrap();
            let started = FromAgent::Started { size: size() };
            mux::write(&mut agent, &started).await.unwrap();
            mux::read::<ToViewer>(&mut receive).await.unwrap();

            let ready = FromAgent::ClipboardReady;
            mux::write(&mut agent, &ready).await.unwrap();
            let ready = mux::read::<ToViewer>(&mut receive).await.unwrap();
            assert_eq!(ready, ToViewer::ClipboardReady);
            for message in [offer(true, 2), Clipboard::Fetch { number: 3 }] {
                let up = FromAgent::Clipboard(message.clone());
                mux::write(&mut agent, &up).await.unwrap();
                let there = mux::read::<ToViewer>(&mut receive).await.unwrap();
                assert_eq!(there, ToViewer::Clipboard(message.clone()));
                let down = FromViewer::Clipboard(message.clone());
                mux::write(&mut send, &down).await.unwrap();
                let there = mux::read::<ToAgent>(&mut agent).await.unwrap();
                assert_eq!(there, ToAgent::Clipboard(message));
            }

            // Large things have streams of their own, which do not exist before.
            let text = Secret::new("x".repeat(Clipboard::MAX_TEXT));
            let text = Clipboard::Text { number: 3, text };
            let up = FromAgent::Clipboard(text.clone());
            let there = async {
                if version < WITH_LANES {
                    return mux::read::<ToViewer>(&mut receive).await;
                }
                mux::read(&mut accept(&connection, Lane::Text).await).await
            };
            let (sent, there) = tokio::join!(mux::write(&mut agent, &up), there);
            sent.unwrap();
            assert!(there.unwrap() == ToViewer::Clipboard(text.clone()));
            let down = FromViewer::Clipboard(text.clone());
            // Stays open, as the viewer's does.
            let mut lane = match version {
                WITH_LANES.. => Some(open(&connection, version, Lane::Text).await),
                _ => None,
            };
            let sent = mux::write(lane.as_mut().unwrap_or(&mut send), &down);
            let (sent, there) = tokio::join!(sent, mux::read::<ToAgent>(&mut agent));
            sent.unwrap();
            assert!(there.unwrap() == ToAgent::Clipboard(text));

            let mut up = open(&connection, version, Lane::Bulk).await;
            let mut down = None;
            for number in 0..100 {
                let piece = Bulk::Piece {
                    transfer: 1,
                    bytes: vec![number; Bulk::MAX_PIECE].into(),
                };
                let sent = FromAgent::Bulk(piece.clone());
                mux::write(&mut agent, &sent).await.unwrap();
                if down.is_none() {
                    down = Some(accept(&connection, Lane::Bulk).await);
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
    }

    /// Keys pass a text that is still on its way, and so does a new pointer.
    #[tokio::test]
    async fn nothing_small_waits_behind_text() {
        let daemon = Daemon::start("lanes", None);
        let mut agent = daemon.agent().await;
        let (connection, mut send, mut receive) = daemon.viewer(VERSION).await;
        mux::read::<ToAgent>(&mut agent).await.unwrap();
        let started = FromAgent::Started { size: size() };
        mux::write(&mut agent, &started).await.unwrap();
        mux::read::<ToViewer>(&mut receive).await.unwrap();

        // Only the first half of a text.
        let mut lane = open(&connection, VERSION, Lane::Text).await;
        let text = Secret::new("x".repeat(100_000));
        let text = FromViewer::Clipboard(Clipboard::Text { number: 1, text }).encode();
        lane.write_all(&text[..50_000]).await.unwrap();
        let input = proto::Input::Release;
        mux::write(&mut send, &FromViewer::Input(input))
            .await
            .unwrap();
        let there = mux::read::<ToAgent>(&mut agent).await.unwrap();
        assert_eq!(there, ToAgent::Input(input));

        // Far more than the network takes while the viewer does not read it.
        let text = Secret::new("x".repeat(Clipboard::MAX_TEXT));
        let text = FromAgent::Clipboard(Clipboard::Text { number: 1, text });
        mux::write(&mut agent, &text).await.unwrap();
        mux::write(&mut agent, &FromAgent::ClipboardReady)
            .await
            .unwrap();
        let there = mux::read::<ToViewer>(&mut receive).await.unwrap();
        assert_eq!(there, ToViewer::ClipboardReady);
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
            let bytes = number.to_le_bytes().to_vec().into();
            let piece = FromAgent::Bulk(Bulk::Piece { transfer: 1, bytes });
            mux::write(&mut agent, &piece).await.unwrap();
        }
        // Not held up by them.
        mux::write(&mut agent, &FromAgent::ClipboardReady)
            .await
            .unwrap();
        let ready = mux::read::<ToViewer>(&mut receive).await.unwrap();
        assert_eq!(ready, ToViewer::ClipboardReady);
        let mut down = accept(&connection, Lane::Bulk).await;
        for number in 0..COUNT {
            let bytes = number.to_le_bytes().to_vec().into();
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
        // Another Return, once with something before it and once without.
        last.keep(line("wrong"));
        last.keep(line("right"));
        last.keep(line(""));
        assert_eq!(last.take(), Some(line("right")));
        last.keep(line(""));
        assert_eq!(last.take(), Some(line("")));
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
        let mut up = open(&connection, VERSION, Lane::Bulk).await;
        let piece = Bulk::Piece {
            transfer: 1,
            bytes: vec![0; Bulk::MAX_PIECE].into(),
        };
        // The agent does not read yet, so that the socket is full.
        for _ in 0..64 {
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
        // It does not wait for the others, which nobody needs any more.
        assert!(pieces < 64, "{pieces}");
    }

    /// However much the viewer has sent before in the lane of keys and clicks, while the agent's hands were busy.
    #[tokio::test]
    async fn leaving_locks_the_host_even_when_the_main_lane_is_full() {
        let daemon = Daemon::start("full", None);
        let mut agent = daemon.agent().await;
        let (connection, mut send, mut receive) = daemon.viewer(VERSION).await;
        mux::read::<ToAgent>(&mut agent).await.unwrap();
        let started = FromAgent::Started { size: size() };
        mux::write(&mut agent, &started).await.unwrap();
        mux::read::<ToViewer>(&mut receive).await.unwrap();
        // The largest message of that lane.
        let item = proto::Item::new("x".repeat(255), false).unwrap();
        let items = vec![item; Contents::MAX_FILES.into()];
        let drag = Clipboard::Drag { number: 1, items };
        let message = FromViewer::Clipboard(drag.clone());
        // The agent does not read, so at some point nobody takes any more.
        let mut sent = 0;
        while timeout(Duration::from_secs(1), mux::write(&mut send, &message))
            .await
            .is_ok_and(|sent| sent.is_ok())
        {
            sent += 1;
        }
        let bytes = sent * message.encode().len();
        assert!(bytes > 70 << 20, "it was not full: {bytes}");
        connection.close(mux::LEFT.into(), b"");
        tokio::time::sleep(Duration::from_millis(300)).await;
        let mut before = 0;
        loop {
            match mux::read::<ToAgent>(&mut agent).await.unwrap() {
                ToAgent::Clipboard(there) => assert!(there == drag),
                last => break assert_eq!(last, ToAgent::Lock),
            }
            before += 1;
        }
        // Only what the socket had already.
        assert!(before < sent / 10, "{before} of {sent}");
        assert!(mux::read::<ToAgent>(&mut agent).await.is_err());
        // The end of the session was handled as always.
        let gone = async {
            while daemon.seen().last() != Some(&None) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        timeout(PATIENCE, gone).await.unwrap();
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
    async fn only_new_viewers_hear_of_a_full_disk() {
        let daemon = Daemon::start("full-disk", None);
        let (full, stop) = (
            Clipboard::Full { transfer: 7 },
            Clipboard::Stop { transfer: 7 },
        );
        for (version, expected) in [(WITH_FULL - 1, stop), (VERSION, full.clone())] {
            let mut agent = daemon.agent().await;
            let (_connection, _send, mut receive) = daemon.viewer(version).await;
            mux::read::<ToAgent>(&mut agent).await.unwrap();
            let started = FromAgent::Started { size: size() };
            for message in [started, FromAgent::Clipboard(full.clone())] {
                mux::write(&mut agent, &message).await.unwrap();
            }
            mux::read::<ToViewer>(&mut receive).await.unwrap();
            let next = mux::read::<ToViewer>(&mut receive).await.unwrap();
            assert_eq!(next, ToViewer::Clipboard(expected));
        }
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
        mux::write(&mut agent, &FromAgent::ClipboardReady)
            .await
            .unwrap();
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
