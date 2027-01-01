//! Connects to the host, again and again, and paints what arrives.

use std::{
    convert::Infallible,
    fmt,
    net::SocketAddr,
    pin::Pin,
    sync::{
        Arc, OnceLock, PoisonError, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use clipboard::{Clipboard, Progress, Shortcuts};
use engine::{Arrivals, Receiver};
use mac_sys::{
    app,
    clipboard::Clipboard as Board,
    cursor::Image,
    drag::{self, Offer},
    video::Decoder,
    window::{Answers, Event, Message, Painter, Question, Window},
};
use mux::{Code, HOST_NAME, Identity, Keys, Lanes, Packed, Transport};
use proto::{FromViewer, Input, Lane, Size, ToViewer, Update, Video, WITH_VIDEO};
use quinn::{Connection, ConnectionError, Endpoint, RecvStream, SendStream};
use tokio::{
    sync::{Mutex, mpsc, oneshot, watch},
    task::spawn_blocking,
    time::{sleep, sleep_until, timeout},
};
use tracing::{debug, enabled, info, warn};

use crate::{
    ssh::CodeGetter,
    tailnet::{self, Way},
};

/// For the first answer of a host.
const PATIENCE: Duration = Duration::from_secs(10);
const RETRY: Duration = Duration::from_secs(1);
/// The longest wait before the next try with a host that answers but cannot show anything. Each one is twice as long as the one
/// before.
const SLOWEST_RETRY: Duration = Duration::from_secs(30);
/// The window counts as resized when its size has not changed for this long.
const RESIZED: Duration = Duration::from_millis(300);
/// Connections that end sooner than this did not work, even if there was a picture.
const STABLE: Duration = Duration::from_secs(10);
/// So many of those in a row are no accident. Trying again forever would only disturb the host and whoever else uses it.
const MAX_FAILURES: u32 = 5;
/// For telling the host that we leave.
const FAREWELL: Duration = Duration::from_millis(500);
/// Updates between the network and the painter. The host waits for the painter long before this many.
const WAITING: usize = 64;
/// Smaller things are copied so quickly that the window's title would only flicker.
const WORTH_TELLING: u64 = 10_000_000;
/// How often the title changes while something is copied.
const TELL_EVERY: Duration = Duration::from_millis(500);
/// How long the title says that copying has failed.
const TELL_FAILURE: Duration = Duration::from_secs(10);
/// When to ask Tailscale how the host is reached, for the first time and after each new answer, since a direct way takes a moment
/// to find. Tailscale's app has to be asked by starting a program, so while the answer stays the same, each wait is twice as long
/// as the one before, up to [`ASK_WAY_AT_LEAST`].
const ASK_WAY: Duration = Duration::from_secs(5);
const ASK_WAY_AT_LEAST: Duration = Duration::from_secs(80);
/// Same as the host's.
const FINGERPRINT_EVERY: u64 = 100;

/// Lets go of what is dragged.
const DROP: Input = Input::Button {
    button: 0,
    down: false,
    clicks: 1,
};

/// What the user calls a host. They can change it at any time.
#[derive(Clone)]
pub struct Name(Arc<RwLock<String>>);

impl Name {
    pub fn new(name: String) -> Self {
        Self(Arc::new(RwLock::new(name)))
    }

    fn get(&self) -> String {
        self.0
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn set(&self, name: String) {
        *self.0.write().unwrap_or_else(PoisonError::into_inner) = name;
    }
}

/// The host to show.
pub struct Target {
    pub name: Name,
    pub address: SocketAddr,
    pub key: Identity,
    pub codes: Codes,
    /// The Tailscale apps to ask how the host is reached.
    pub tailnet: tailnet::Config,
}

/// How to get a code for this Mac there.
pub struct Codes {
    pub getter: CodeGetter,
    /// The user's name there, as far as it is known.
    pub user: String,
    /// Takes the name that worked.
    pub remember: Box<dyn Fn(String) + Send + Sync>,
}

/// This Mac's clipboard, for a host.
struct Sharing {
    clipboard: Arc<Clipboard>,
    /// Whether the user is in the host's window.
    in_use: Arc<AtomicBool>,
    /// Whether the user wants it.
    on: watch::Receiver<bool>,
}

/// What the user does with the window itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    Resized,
    Closed,
}

#[derive(Debug, Clone, Copy)]
enum End {
    Resized,
    Closed,
}

/// A host's window.
pub struct Session {
    window: Arc<Window>,
    name: Name,
    changes: watch::Sender<Change>,
}

impl Session {
    /// Opens the window. The returned future connects, and ends when the user closes the window.
    pub fn open(
        target: Target,
        keys: &Keys,
        transport: Transport,
        size: (f64, f64),
        shares_clipboard: watch::Receiver<bool>,
    ) -> Result<(Self, impl Future<Output = Result<()>> + Send + use<>)> {
        let mut endpoint = endpoint()?;
        endpoint.set_default_client_config(mux::viewer_config(keys, Some(target.key), &transport)?);
        let (changes, events) = watch::channel(Change::Resized);
        let (send_input, input) = mpsc::unbounded_channel();
        let in_use = Arc::new(AtomicBool::new(false));
        // Including passwords: whoever copies one here and goes to the host's window wants to use it there. Only while they
        // are there, though, so that the host cannot take one that was copied for something else.
        let clipboard = Clipboard::new(Board::general(), true);
        let handler = {
            let (changes, in_use, clipboard) = (changes.clone(), in_use.clone(), clipboard.clone());
            move |event| {
                let uses = |yes| {
                    // At once, as the user may paste right after they come back.
                    clipboard.in_use(yes);
                    in_use.store(yes, Ordering::Relaxed);
                };
                match event {
                    Event::Resized => return change(&changes, Change::Resized),
                    Event::Closed => return change(&changes, Change::Closed),
                    Event::Entered => uses(true),
                    Event::Left => uses(false),
                    _ => {}
                }
                // Nobody listens only after the window was closed.
                let _ = send_input.send(event);
            }
        };
        let (window, painter) = Window::open(&target.name.get(), size, handler)?;
        let window = Arc::new(window);
        let session = Self {
            window: window.clone(),
            name: target.name.clone(),
            changes,
        };
        Ok((
            session,
            run(
                target,
                (endpoint, keys.identity()),
                (window, painter),
                Sharing {
                    clipboard,
                    in_use,
                    on: shares_clipboard,
                },
                events,
                input,
            ),
        ))
    }

    /// Puts the window in front.
    pub fn show(&self) {
        self.window.show();
    }

    /// Changes what the window is called.
    pub fn rename(&self, name: &str) {
        self.name.set(name.to_owned());
        self.window.set_title(name);
    }

    /// As if the user had closed the window.
    pub fn close(&self) {
        change(&self.changes, Change::Closed);
    }
}

/// Closing is final.
fn change(changes: &watch::Sender<Change>, to: Change) {
    changes.send_if_modified(|last| {
        let open = *last != Change::Closed;
        if open {
            *last = to;
        }
        open
    });
}

fn endpoint() -> Result<Endpoint> {
    Ok(Endpoint::client(SocketAddr::from(([0, 0, 0, 0], 0)))?)
}

/// Asks the host only for its key. It neither shows anything nor locks its screen.
pub async fn meet(address: SocketAddr, keys: &Keys, transport: &Transport) -> Result<Identity> {
    let mut endpoint = endpoint()?;
    endpoint.set_default_client_config(mux::viewer_config(keys, None, transport)?);
    let connecting = endpoint.connect(address, HOST_NAME)?;
    let connection = timeout(PATIENCE, connecting)
        .await
        .context("there was no answer")??;
    let key = Identity::of_peer(&connection);
    connection.close(0_u8.into(), b"only asking");
    // The host notices by itself if this does not arrive.
    let _ = timeout(FAREWELL, endpoint.wait_idle()).await;
    key
}

async fn run(
    mut target: Target,
    (endpoint, key): (Endpoint, Identity),
    (window, painter): (Arc<Window>, Painter),
    sharing: Sharing,
    mut events: watch::Receiver<Change>,
    mut input: mpsc::UnboundedReceiver<Event>,
) -> Result<()> {
    let painter = Arc::new(Mutex::new(painter));
    let mut failures = Failures::default();
    let connecting = |name: &str| {
        window.set_message(Some(Message {
            is_cut_off: false,
            title: &format!("Connecting to {name}…"),
            text: "",
            working: true,
            button: None,
        }));
    };
    connecting(&target.name.get());
    let mut code = None;
    // Tries again in a row, after the last connection that worked.
    let mut retries = 0_u32;
    // How often in a row the host said why it shows nothing.
    let mut refusals = 0_u32;
    loop {
        events.mark_unchanged();
        let size = wanted(&window)?;
        window.set_title(&format!("{}: connecting", target.name.get()));
        let connected = OnceLock::new();
        let since = OnceLock::new();
        let session = async {
            let connection = endpoint.connect(target.address, HOST_NAME)?.await?;
            let connection = connected.get_or_init(|| connection);
            since.get_or_init(Instant::now);
            let proof = |code: &Code| code.proof(connection, target.key, key);
            let proof = code.as_ref().map(proof).transpose()?;
            let result = show(
                connection,
                (proof, size),
                (&window, &target),
                &painter,
                &sharing,
                &mut input,
            )
            .await;
            finish(connection);
            result
        };
        let end = race(&connected, session, changes(&window, size, events.clone())).await;
        // Nobody is there to take them.
        window.take_files(false);
        window.offer_files(None);
        match end {
            // Dropping the session has closed the connection.
            Ok(End::Resized) => {}
            Ok(End::Closed) => break,
            Err(e) => {
                warn!("{e:#}");
                if *events.borrow() == Change::Closed {
                    break;
                }
                let name = target.name.get();
                // Not a failure: the desktop follows at once.
                if closed_with(connected.get(), mux::LOGGED_IN) {
                    window.set_message(Some(Message {
                        is_cut_off: false,
                        title: &format!("Logged in to {name}"),
                        text: "Opening the desktop…",
                        working: true,
                        button: None,
                    }));
                    continue;
                }
                window.set_title(&format!("{name}: not connected"));
                if closed_with(connected.get(), mux::NEEDS_CODE) {
                    let was_wrong = code.is_some();
                    let codes = &mut target.codes;
                    code = ask_for_code(&window, &name, codes, was_wrong, &mut events, &mut input)
                        .await;
                    if code.is_none() {
                        break;
                    }
                    connecting(&name);
                    continue;
                }
                let lasted = since.get().map(Instant::elapsed);
                let next = failures.next(lasted, is_replaced(connected.get()));
                if lasted.is_some_and(|lasted| lasted >= STABLE) {
                    retries = 0;
                }
                if is_quiet(next, retries) {
                    connecting(&name);
                } else {
                    let (title, text, button) = ended(next, &e, &name, lasted.is_some());
                    window.set_message(Some(Message {
                        is_cut_off: true,
                        title: &title,
                        text: &text,
                        working: next == Next::Retry,
                        button,
                    }));
                }
                retries = if next == Next::Retry { retries + 1 } else { 0 };
                refusals = if e.is::<Goodbye>() { refusals + 1 } else { 0 };
                if next == Next::Retry {
                    let closed = async { !pressed(&mut events, &mut input).await };
                    if timeout(wait(refusals), closed).await == Ok(true) {
                        break;
                    }
                } else if pressed(&mut events, &mut input).await {
                    connecting(&name);
                } else {
                    break;
                }
            }
        }
    }
    // The host notices by itself if this does not arrive.
    let _ = timeout(FAREWELL, endpoint.wait_idle()).await;
    Ok(())
}

/// Why the host ended the session, in its own words.
#[derive(Debug)]
struct Goodbye(String);

impl fmt::Display for Goodbye {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Goodbye {}

/// Why there is no picture, as a sentence for the user. The log has the rest.
fn reason(error: &anyhow::Error, was_connected: bool) -> String {
    let Some(Goodbye(words)) = error.downcast_ref() else {
        let text = if was_connected {
            "The connection was lost."
        } else {
            "It does not answer."
        };
        return text.to_owned();
    };
    // Hosts before 0.1.5 do not send whole sentences.
    let mut letters = words.trim().trim_end_matches('.').chars();
    let first = letters.next().into_iter().flat_map(char::to_uppercase);
    format!("{}{}.", first.collect::<String>(), letters.as_str())
}

/// What the window says after a connection has ended: a title, a text, and the button that goes on.
fn ended(
    next: Next,
    error: &anyhow::Error,
    name: &str,
    was_connected: bool,
) -> (String, String, Option<&'static str>) {
    let not_connected = format!("{name} isn’t connected");
    let reason = reason(error, was_connected);
    match next {
        Next::Retry => (
            not_connected,
            format!("{reason} Porthole keeps trying."),
            None,
        ),
        Next::Replaced => (
            format!("{name} is in use in another window"),
            "Another Porthole has connected, maybe on another Mac.".to_owned(),
            Some("Use It Here"),
        ),
        // The network is fine, and the host has said what to do.
        Next::GiveUp if error.is::<Goodbye>() => (not_connected, reason, Some("Try Again")),
        Next::GiveUp => (
            format!("The connection to {name} keeps breaking"),
            "Porthole stopped trying. Check the network of both Macs.".to_owned(),
            Some("Try Again"),
        ),
    }
}

/// Closes the connection, unless the host has done that. Closing it again would replace the host's reason with ours.
fn finish(connection: &Connection) {
    if connection.close_reason().is_none() {
        connection.close(0_u8.into(), b"");
    }
}

/// Whether another viewer has taken our place.
fn is_replaced(connection: Option<&Connection>) -> bool {
    closed_with(connection, mux::REPLACED)
}

/// Whether the host closed the connection with this code.
fn closed_with(connection: Option<&Connection>, code: u8) -> bool {
    matches!(connection.and_then(Connection::close_reason), Some(ConnectionError::ApplicationClosed(reason))
        if reason.error_code == code.into())
}

/// What to do after a connection has ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Next {
    Retry,
    /// Only if the user wants it. Otherwise two viewers would replace each other forever.
    Replaced,
    /// Only if the user wants it, too.
    GiveUp,
}

/// Whether to say only that Porthole connects, after `retries` in a row. Once is often only a moment's trouble, which needs
/// no words.
fn is_quiet(next: Next, retries: u32) -> bool {
    next == Next::Retry && retries == 0
}

/// How long to wait before the next try, after a host has said so many times in a row why it shows nothing.
fn wait(refusals: u32) -> Duration {
    SLOWEST_RETRY.min(RETRY * (1 << refusals.saturating_sub(1).min(8)))
}

/// Connections in a row that ended soon.
#[derive(Default)]
struct Failures(u32);

impl Failures {
    /// `lasted` is how long the host was connected. `None` if it did not answer, which it may do for as long as it wants,
    /// for example because it restarts.
    fn next(&mut self, lasted: Option<Duration>, replaced: bool) -> Next {
        if replaced {
            self.0 = 0;
            return Next::Replaced;
        }
        match lasted {
            Some(lasted) if lasted < STABLE => self.0 += 1,
            Some(_) => self.0 = 0,
            None => {}
        }
        if self.0 < MAX_FAILURES {
            return Next::Retry;
        }
        self.0 = 0;
        Next::GiveUp
    }
}

/// Gets a code from the host over SSH, or asks for one that the user has got there. Returns `None` if they close the window.
async fn ask_for_code(
    window: &Window,
    name: &str,
    codes: &mut Codes,
    was_wrong: bool,
    events: &mut watch::Receiver<Change>,
    input: &mut mpsc::UnboundedReceiver<Event>,
) -> Option<Code> {
    let mut problem = was_wrong.then(|| "That code is wrong, already used or too old.".to_owned());
    loop {
        window.set_message(Some(Message {
            is_cut_off: true,
            title: &format!("{name} doesn’t know this Mac yet"),
            text: "It needs a code once.",
            working: false,
            button: Some("Get a Code…"),
        }));
        let wrong = problem.take().map(|it| it + "\n\n").unwrap_or_default();
        let text = format!(
            "{wrong}{name} lets in a new Mac with a code that works once. Porthole can get it: Terminal opens and asks for \
             your password there. This needs Allow Tailscale SSH on {name}, and a user who is an administrator.\n\n\
             Your user name on {name}:"
        );
        let title = format!("Get a code from {name}?");
        let question = Question::new(&title, &text, Answers::Usual("Get Code", "Enter a Code…"));
        let Some(user) = typed(window, question, &codes.user, events).await? else {
            match enter_code(window, name, events).await? {
                Some(code) => return Some(code),
                None if pressed(events, input).await => continue,
                None => return None,
            }
        };
        let user = user.trim();
        if let Err(e) = codes.getter.open(user) {
            warn!("{e:#}");
            problem = Some(format!("{e:#}."));
            continue;
        }
        window.set_message(Some(Message {
            is_cut_off: true,
            title: &format!("Waiting for a code from {name}…"),
            text: "Type your password there in Terminal. Nothing shows while you type.",
            working: true,
            button: Some("Try Again"),
        }));
        let code = tokio::select! {
            code = codes.getter.code() => code,
            again = pressed(events, input) => match again {
                true => continue,
                false => return None,
            },
        };
        match code {
            Ok(code) => {
                codes.user = user.to_owned();
                (codes.remember)(codes.user.clone());
                // Terminal is in front now.
                window.show();
                return Some(code);
            }
            Err(e) => {
                warn!("{e:#}");
                problem = Some("Porthole could not read the code.".to_owned());
            }
        }
    }
}

/// Lets the user type a code. The inner value is `None` if they cancel, and the outer one if they close the window.
async fn enter_code(
    window: &Window,
    name: &str,
    events: &mut watch::Receiver<Change>,
) -> Option<Option<Code>> {
    let title = format!("Enter the code from {name}");
    let mut hint = "";
    loop {
        let text = format!(
            "{hint}To get one, open Porthole on {name} and click Create Code… under Settings → This Mac. Then enter it here, on \
             this Mac."
        );
        let question = Question::new(&title, &text, Answers::Usual("Connect", "Cancel"));
        let Some(text) = typed(window, question, "", events).await? else {
            return Some(None);
        };
        match Code::parse(&text) {
            Some(code) => return Some(Some(code)),
            None => hint = "A code has eight letters and digits, such as ABCD 2345.\n\n",
        }
    }
}

/// What the user typed, or `None` if they chose the second button. The outer value is `None` if they close the window.
async fn typed(
    window: &Window,
    question: Question<'_>,
    value: &str,
    events: &mut watch::Receiver<Change>,
) -> Option<Option<String>> {
    let (send, typed) = oneshot::channel();
    // Nobody listens only after the window was closed.
    window.ask_text(question, value, move |text| drop(send.send(text)));
    tokio::select! {
        typed = typed => Some(typed.ok()),
        _ = events.wait_for(|it| *it == Change::Closed) => None,
    }
}

/// Waits until the user presses the button in the window. Returns false if they close it.
async fn pressed(
    events: &mut watch::Receiver<Change>,
    input: &mut mpsc::UnboundedReceiver<Event>,
) -> bool {
    // What they did before they could read the message.
    while input.try_recv().is_ok() {}
    loop {
        tokio::select! {
            event = input.recv() => match event {
                Some(Event::Pressed) => return true,
                Some(_) => {}
                None => return false,
            },
            changed = events.changed() => {
                if changed.is_err() || *events.borrow_and_update() == Change::Closed {
                    return false;
                }
            }
        }
    }
}

/// Shows the host until the `session` fails or the user does something. Tells the host if the user has left, so that it
/// locks at once.
async fn race(
    connected: &OnceLock<Connection>,
    session: impl Future<Output = Result<()>>,
    changes: impl Future<Output = End>,
) -> Result<End> {
    let changes = async {
        let end = changes.await;
        // Not after `select!`, which has dropped the session by then, and that closes the connection without a reason.
        // Closing the endpoint would come too late as well, because it only asks the connections to close.
        if matches!(end, End::Closed)
            && let Some(connection) = connected.get()
        {
            connection.close(mux::LEFT.into(), b"the user has left");
        }
        end
    };
    tokio::select! {
        result = session => Err(result.err().unwrap_or_else(|| anyhow!("the session ended"))),
        end = changes => Ok(end),
    }
}

/// The screen that fits the window exactly.
fn wanted(window: &Window) -> Result<Size> {
    let (width, height) = window.pixels();
    let even = |pixels: f64, min: u16, max: usize| {
        let max = u16::try_from(max).unwrap_or(u16::MAX);
        (pixels as u16).clamp(min, max) & !1
    };
    let size = Size::new(
        even(width, Size::MIN.width() as u16, Size::MAX.width()),
        even(height, Size::MIN.height() as u16, Size::MAX.height()),
    )?;
    Ok(size)
}

/// Waits until the user closes the window or gives it a lasting new size.
async fn changes(window: &Window, size: Size, mut events: watch::Receiver<Change>) -> End {
    loop {
        if *events.borrow_and_update() == Change::Closed || events.changed().await.is_err() {
            return End::Closed;
        }
        while let Ok(Ok(())) = timeout(RESIZED, events.changed()).await {
            if *events.borrow_and_update() == Change::Closed {
                return End::Closed;
            }
        }
        if wanted(window).is_ok_and(|now| now != size) {
            return End::Resized;
        }
    }
}

async fn show(
    connection: &Connection,
    (proof, size): (Option<[u8; 32]>, Size),
    (window, target): (&Window, &Target),
    painter: &Arc<Mutex<Painter>>,
    sharing: &Sharing,
    input: &mut mpsc::UnboundedReceiver<Event>,
) -> Result<()> {
    let (mut to_host, mut from_host) = connection.open_bi().await?;
    if let Some(proof) = proof {
        mux::write(&mut to_host, &FromViewer::Code { proof }).await?;
    }
    let hello = FromViewer::Hello {
        version: mux::version(connection),
        size,
    };
    mux::write(&mut to_host, &hello).await?;
    let size = match mux::read(&mut from_host).await? {
        ToViewer::Welcome { size } => size,
        ToViewer::Goodbye { reason } => {
            // The host closes the connection next, and may say with that what it needs.
            let _ = timeout(FAREWELL, connection.closed()).await;
            bail!(Goodbye(reason))
        }
        _ => bail!("the host sent something else before the picture"),
    };
    info!(width = size.width(), height = size.height(), rtt = ?connection.rtt(), "showing");
    window.set_title(&target.name.get());
    window.set_message(None);

    // Nothing typed before there was a picture may reach the host.
    while input.try_recv().is_ok() {}
    let progress = sharing.clipboard.progress();
    let (clipboard, copied, bulk) = sharing.clipboard.connect();
    let ready = &AtomicBool::new(false);
    let (send_way, way) = watch::channel(None);
    let set_title = |title: &str| window.set_title(title);
    let front = Front {
        window,
        sharing,
        clipboard: &clipboard,
        ready,
    };
    let streams = Streams {
        connection,
        to_host,
        from_host,
    };
    let desk = (&clipboard, copied, bulk);
    tokio::select! {
        result = streams.run(size, painter, &front, desk, input) => result,
        never = share(&clipboard, sharing, ready, window) => match never {},
        never = tell(set_title, &target.name, progress, way) => match never {},
        never = follow_way(target, send_way) => match never {},
    }
}

/// What the host says besides pictures.
pub trait Listener {
    /// The host's clipboard can be used from now on.
    fn clipboard_ready(&self);
    /// The user drags files on the host.
    fn dragged(&self, number: u64, items: &[proto::Item]);
    /// The host does not do what the user has just done.
    fn refused(&self);
    /// The mouse pointer looks like this from now on.
    fn pointer(&self, image: Image);
}

/// The window of a session, and what belongs to it.
struct Front<'a> {
    window: &'a Window,
    sharing: &'a Sharing,
    clipboard: &'a clipboard::Connection,
    ready: &'a AtomicBool,
}

impl Listener for Front<'_> {
    /// What the user copied before they logged in, too.
    fn clipboard_ready(&self) {
        self.ready.store(true, Ordering::Relaxed);
        if *self.sharing.on.borrow() {
            self.clipboard.open(true);
        }
    }

    fn dragged(&self, number: u64, items: &[proto::Item]) {
        if *self.sharing.on.borrow() {
            let offer = offer(&self.sharing.clipboard, number, items);
            self.window.offer_files(Some(offer));
        }
    }

    fn refused(&self) {
        app::beep();
    }

    fn pointer(&self, image: Image) {
        self.window.set_pointer(image);
    }
}

/// Where the pictures go.
pub trait Canvas: Send + 'static {
    /// See [`Painter::start`].
    fn start(&mut self, width: usize, height: usize) -> Result<()>;
    /// See [`Painter::upload`].
    fn upload(
        &mut self,
        at: (usize, usize),
        size: (usize, usize),
        bytes: &[u8],
        stride: usize,
    ) -> Result<()>;
    /// See [`Painter::present`].
    fn present(&mut self) -> Result<bool>;
}

impl Canvas for Painter {
    fn start(&mut self, width: usize, height: usize) -> Result<()> {
        self.start(width, height)
    }

    fn upload(
        &mut self,
        at: (usize, usize),
        size: (usize, usize),
        bytes: &[u8],
        stride: usize,
    ) -> Result<()> {
        self.upload(at, size, bytes, stride)
    }

    fn present(&mut self) -> Result<bool> {
        self.present()
    }
}

/// A connection after the host's welcome.
pub struct Streams<'a> {
    /// For what has streams of its own.
    pub connection: &'a Connection,
    /// On which the hello went.
    pub to_host: SendStream,
    /// On which the welcome came.
    pub from_host: RecvStream,
}

/// The clipboard during a connection, and what it sends.
type Desk<'a> = (
    &'a clipboard::Connection,
    mpsc::UnboundedReceiver<proto::Clipboard>,
    mpsc::Receiver<proto::Bulk>,
);

impl Streams<'_> {
    /// Paints what arrives, and sends what the user does, until something fails.
    pub async fn run<C: Canvas>(
        self,
        size: Size,
        painter: &Arc<Mutex<C>>,
        listener: &(impl Listener + Sync),
        (clipboard, copied, bulk): Desk<'_>,
        input: &mut mpsc::UnboundedReceiver<Event>,
    ) -> Result<()> {
        let Self {
            connection,
            mut to_host,
            mut from_host,
        } = self;
        let (to_painter, updates) = mpsc::channel(WAITING);
        let (shown, confirmations) = mpsc::unbounded_channel();
        let painting = spawn_blocking({
            let painter = painter.clone();
            move || paint(size, &mut *painter.blocking_lock(), updates, &shown)
        });
        let arrivals = Mutex::default();
        let incoming = Incoming {
            to_painter,
            arrivals: &arrivals,
            listener,
            clipboard,
        };
        let (lanes, [mut main, mut others @ ..]) = Lanes::on(connection);
        // An older host would not understand it.
        let arrivals = (mux::version(connection) >= WITH_VIDEO).then_some(&arrivals);
        let result: Result<()> = tokio::select! {
            result = incoming.take_all(&mut from_host) => result,
            // One for each lane.
            result = incoming.take_another(connection) => result,
            result = incoming.take_another(connection) => result,
            result = incoming.take_another(connection) => result,
            result = report((&lanes, mux::version(connection)), (confirmations, arrivals), input, (clipboard, copied), (size, listener)) => result,
            result = main.send(&mut to_host) => result,
            result = mux::send_others(connection, &mut others) => result.map(|never| match never {}),
            result = mux::send_bulk(connection, bulk) => result.map(|never| match never {}),
        };
        // The painter stops when there will be no more.
        drop(incoming);
        painting.await?.and(result)
    }
}

/// Takes what the host sends, from several streams at once.
struct Incoming<'a, L> {
    to_painter: mpsc::Sender<Step>,
    arrivals: &'a Mutex<Arrivals>,
    listener: &'a L,
    clipboard: &'a clipboard::Connection,
}

impl<L: Listener + Sync> Incoming<'_, L> {
    async fn take_all(&self, from: &mut RecvStream) -> Result<()> {
        loop {
            let (message, bytes, took) = mux::read_timed(from).await?;
            match message {
                ToViewer::Update(update) => {
                    self.arrivals.lock().await.add(bytes, took.as_secs_f64());
                    if self.to_painter.send(Step::Update(update)).await.is_err() {
                        // The painter says why.
                        return Ok(());
                    }
                }
                ToViewer::Video(video) => {
                    self.arrivals.lock().await.add(bytes, took.as_secs_f64());
                    if self.to_painter.send(Step::Video(video)).await.is_err() {
                        return Ok(());
                    }
                }
                ToViewer::ClipboardReady => self.listener.clipboard_ready(),
                ToViewer::Clipboard(proto::Clipboard::Drag { number, items }) => {
                    self.listener.dragged(number, &items);
                }
                ToViewer::Clipboard(message) => self.clipboard.receive(message),
                ToViewer::Cursor(cursor) => self.listener.pointer(Image {
                    width: cursor.width,
                    height: cursor.height,
                    x: cursor.x,
                    y: cursor.y,
                    pixels: engine::unpack(&cursor)?,
                }),
                ToViewer::Goodbye { reason } => bail!(Goodbye(reason)),
                ToViewer::Welcome { .. } => bail!("the host said welcome twice"),
            }
        }
    }

    /// The next stream that the host opens.
    async fn take_another(&self, connection: &Connection) -> Result<()> {
        let (lane, mut from) = mux::accept(connection).await?;
        if lane != Lane::Bulk {
            return self.take_all(&mut from).await;
        }
        loop {
            self.clipboard.receive_bulk(mux::read(&mut from).await?);
        }
    }
}

/// Files that the user drags on the host, for this Mac.
fn offer(clipboard: &Arc<Clipboard>, number: u64, items: &[proto::Item]) -> Offer {
    let (clipboard, files) = (clipboard.clone(), items.len());
    let name = |item: &proto::Item| (item.name().to_owned(), item.is_folder());
    Offer {
        items: items.iter().map(name).collect(),
        write: Arc::new(move |file, to| {
            clipboard.fetch_dragged(number, files, file, |from| drag::move_file(from, to))
        }),
    }
}

/// Tells the host about what the user copies, but only while they use its window, and not if they have switched it off.
async fn share(
    clipboard: &clipboard::Connection,
    sharing: &Sharing,
    ready: &AtomicBool,
    window: &Window,
) -> Infallible {
    let mut was_on = *sharing.on.borrow();
    let mut takes_files = false;
    loop {
        sleep(clipboard::POLL).await;
        let on = *sharing.on.borrow();
        if on != was_on {
            was_on = on;
            if !on {
                clipboard.close();
            } else if ready.load(Ordering::Relaxed) {
                clipboard.open(true);
            }
        }
        let takes = on && ready.load(Ordering::Relaxed);
        if takes != takes_files {
            takes_files = takes;
            window.take_files(takes);
            if !takes {
                window.offer_files(None);
            }
        }
        clipboard.poll(sharing.in_use.load(Ordering::Relaxed));
    }
}

fn next_wait(last: Duration, is_new: bool) -> Duration {
    if is_new {
        ASK_WAY
    } else {
        ASK_WAY_AT_LEAST.min(last * 2)
    }
}

/// Asks again and again how the host is reached. Sends every answer, also if it is the same.
async fn follow_way(target: &Target, send: watch::Sender<Option<Way>>) -> Infallible {
    let sources = tailnet::sources(&target.tailnet);
    let mut wait = ASK_WAY;
    loop {
        sleep(wait).await;
        let way = match tailnet::way(&sources, target.address.ip()).await {
            Ok(way) => way,
            Err(e) => {
                debug!("asking for the way: {e:#}");
                None
            }
        };
        let before = send.send_replace(way);
        wait = next_wait(wait, way != before);
        if way != before {
            info!(?way, "the way to the host");
        }
    }
}

/// Shows in the window's title how copying something large is doing, and whether a relay slows everything down.
async fn tell(
    set_title: impl Fn(&str),
    name: &Name,
    mut progress: watch::Receiver<Option<Progress>>,
    mut way: watch::Receiver<Option<Way>>,
) -> Infallible {
    let mut told = name.get();
    let mut copying = None;
    let mut forget_failure = None;
    loop {
        // The senders live as long as the window and the connection.
        tokio::select! {
            _ = progress.changed() => {
                let now = *progress.borrow_and_update();
                copying = now.and_then(describe);
                let failed = matches!(now, Some(Progress::Failed | Progress::NoSpace | Progress::NoSpaceThere));
                forget_failure = failed.then(|| Instant::now() + TELL_FAILURE);
            }
            _ = way.changed() => {}
            () = sleep_until(forget_failure.unwrap_or_else(Instant::now).into()), if forget_failure.is_some() => {
                copying = None;
                forget_failure = None;
            }
        }
        let now = title(&name.get(), copying.as_deref(), *way.borrow_and_update());
        if now != told {
            set_title(&now);
            told = now;
            sleep(TELL_EVERY).await;
        }
    }
}

fn title(name: &str, copying: Option<&str>, way: Option<Way>) -> String {
    let way = match way {
        Some(Way::Relay) => Some("through Tailscale’s relay"),
        Some(Way::PeerRelay) => Some("through a relay in your tailnet"),
        Some(Way::Direct) | None => None,
    };
    let words: Vec<_> = copying.into_iter().chain(way).collect();
    if words.is_empty() {
        name.to_owned()
    } else {
        format!("{name}: {}", words.join("; "))
    }
}

/// `None` if it is not worth telling.
fn describe(progress: Progress) -> Option<String> {
    Some(match progress {
        Progress::Moving { total, .. } if total < WORTH_TELLING => return None,
        Progress::Moving { done, total } => {
            let percent = done.saturating_mul(100) / total;
            let size = total as f64 / 1e6;
            if size < 1e3 {
                format!("copying, {percent}% of {size:.0} MB")
            } else {
                format!("copying, {percent}% of {:.1} GB", size / 1e3)
            }
        }
        Progress::Ready => "copied, now paste again".to_owned(),
        Progress::NoSpace => "not enough space on this Mac".to_owned(),
        Progress::NoSpaceThere => "not enough space on the other Mac".to_owned(),
        Progress::Failed => "copying failed".to_owned(),
    })
}

type Boxed<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What waits for something on this Mac, so that nothing else has to.
#[derive(Default)]
struct Held<'a> {
    /// Tells the host about files that are dragged over the window. That takes as long as their disk needs. Returns whether it
    /// worked.
    drag: Option<Boxed<'a, bool>>,
    /// They were dropped here meanwhile.
    dropped_at: Option<Input>,
    /// A key that may paste, and what has to be over before it. What the user does after that waits too.
    paste: Option<(Input, Boxed<'a, ()>)>,
}

/// What need not wait any more.
#[derive(Debug, PartialEq)]
enum Ready {
    /// The host knows what is dragged, or never will. If it was dropped already, this is where.
    Drag(bool, Option<Input>),
    Paste(Input),
}

impl Held<'_> {
    /// Waits forever if nothing is held. Nothing is lost if this stops halfway.
    async fn ready(&mut self) -> Ready {
        let drag = async {
            match &mut self.drag {
                Some(drag) => drag.await,
                None => std::future::pending().await,
            }
        };
        let paste = async {
            match &mut self.paste {
                Some((input, settled)) => {
                    settled.await;
                    *input
                }
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            told = drag => {
                self.drag = None;
                Ready::Drag(told, self.dropped_at.take())
            }
            input = paste => {
                self.paste = None;
                Ready::Paste(input)
            }
        }
    }
}

/// Sends what the user does and copies, and which updates are shown.
async fn report(
    (to_host, version): (&Lanes, u16),
    (mut shown, arrivals): (mpsc::UnboundedReceiver<Painted>, Option<&Mutex<Arrivals>>),
    input: &mut mpsc::UnboundedReceiver<Event>,
    (clipboard, mut copied): (
        &clipboard::Connection,
        mpsc::UnboundedReceiver<proto::Clipboard>,
    ),
    (size, listener): (Size, &impl Listener),
) -> Result<()> {
    let mut scrolled = Scrolled::default();
    let mut shortcuts = Shortcuts::default();
    let mut ahead = None;
    let mut held = Held::default();
    // Where the mouse is.
    let mut spot = None;
    // Never waits, so that text does not hold up the keys.
    let send = |message| to_host.push(Packed::new(&message));
    let tell = |message: proto::Clipboard| match message.for_version(version) {
        Some(message) => send(FromViewer::Clipboard(message)),
        None => Ok(()),
    };
    loop {
        tokio::select! {
            // The host has to know about new text before the user can paste it.
            biased;
            Some(message) = copied.recv() => tell(message)?,
            ready = held.ready() => {
                // It may have come just now.
                while let Ok(message) = copied.try_recv() {
                    tell(message)?;
                }
                match ready {
                    Ready::Paste(input) => send(FromViewer::Input(input))?,
                    Ready::Drag(true, Some(at)) => {
                        for input in [Some(at), Some(DROP), spot].into_iter().flatten() {
                            send(FromViewer::Input(input))?;
                        }
                    }
                    Ready::Drag(false, Some(_)) => listener.refused(),
                    Ready::Drag(_, None) => {}
                }
            }
            event = next(input, &mut ahead), if held.paste.is_none() => {
                let Some(event) = event else { continue };
                if waits_for_drop(&event) && clipboard.is_dropping() {
                    listener.refused();
                }
                match event {
                    Event::Entered => clipboard.look(),
                    Event::FilesEntered(files, x, y) => {
                        // The host takes them where the mouse is.
                        spot = translate(Event::Pointer(x, y), size, &mut scrolled);
                        if let Some(at) = spot {
                            send(FromViewer::Input(at))?;
                        }
                        held.dropped_at = None;
                        held.drag = Some(Box::pin(clipboard.drag(files)));
                    }
                    Event::FilesDropped if held.drag.is_some() => held.dropped_at = spot,
                    Event::FilesLeft | Event::DraggedOut => {
                        held.drag = None;
                        clipboard.end_drag();
                    }
                    event => {
                        let Some(input) = translate(event, size, &mut scrolled) else {
                            continue;
                        };
                        let pastes = match input {
                            Input::Key { code, down, .. } => shortcuts.key(code, down),
                            Input::Release => {
                                shortcuts.release();
                                false
                            }
                            Input::Pointer { .. } => {
                                spot = Some(input);
                                false
                            }
                            _ => false,
                        };
                        if pastes {
                            held.paste = Some((input, Box::pin(clipboard.settled())));
                        } else {
                            send(FromViewer::Input(input))?;
                        }
                    }
                }
            }
            sequence = shown.recv() => match sequence {
                Some(Painted::NoVideo) => send(FromViewer::NoVideo)?,
                Some(Painted::Shown(sequence)) => {
                    let speed = match arrivals {
                        Some(arrivals) => arrivals.lock().await.speed(),
                        None => 0,
                    };
                    send(FromViewer::Shown { sequence, speed })?;
                }
                // The painter has stopped and says why.
                None => return Ok(()),
            },
        }
    }
}

/// Whether the host does nothing for this while files that were dropped there are on their way.
fn waits_for_drop(event: &Event) -> bool {
    matches!(
        event,
        Event::Button { down: true, .. } | Event::FilesDropped
    )
}

/// The next event. Of several moves of the mouse in a row only the last one counts. `ahead` keeps what came after them.
async fn next(
    input: &mut mpsc::UnboundedReceiver<Event>,
    ahead: &mut Option<Event>,
) -> Option<Event> {
    let mut event = match ahead.take() {
        Some(event) => event,
        None => input.recv().await?,
    };
    while let Event::Pointer(..) = event {
        match input.try_recv() {
            Ok(newer @ Event::Pointer(..)) => event = newer,
            other => {
                *ahead = other.ok();
                break;
            }
        }
    }
    Some(event)
}

/// Parts of points that the host has not scrolled yet. Slow fingers move less than a whole one at a time.
#[derive(Default)]
struct Scrolled(f64, f64);

impl Scrolled {
    /// Returns whole points and keeps the rest.
    fn add(&mut self, x: f64, y: f64) -> (i16, i16) {
        let whole = |rest: &mut f64, more: f64| {
            let sum = *rest + more;
            let whole = sum.round();
            *rest = sum - whole;
            whole as i16
        };
        (whole(&mut self.0, x), whole(&mut self.1, y))
    }
}

/// `None` for what does not concern the host.
fn translate(event: Event, size: Size, scrolled: &mut Scrolled) -> Option<Input> {
    Some(match event {
        Event::Key {
            code,
            down,
            repeated,
        } => Input::Key {
            code,
            down,
            repeated,
        },
        Event::Pointer(x, y) => {
            // Casting cuts off at 0.
            let pixel = |part: f64, all: usize| (part * all as f64).min(all as f64 - 1.0) as u16;
            Input::Pointer {
                x: pixel(x, size.width()),
                y: pixel(y, size.height()),
            }
        }
        Event::Button {
            button,
            down,
            clicks,
        } => Input::Button {
            button,
            down,
            clicks,
        },
        Event::Scroll {
            x,
            y,
            phase,
            momentum,
        } => {
            let (x, y) = scrolled.add(x, y);
            Input::Scroll {
                x,
                y,
                phase,
                momentum,
            }
        }
        // As if they had been dragged there.
        Event::FilesDropped => DROP,
        Event::Left => Input::Release,
        Event::Resized
        | Event::Closed
        | Event::Entered
        | Event::FilesEntered(..)
        | Event::FilesLeft
        | Event::DraggedOut
        | Event::Pressed => return None,
    })
}

/// The next change of the picture.
enum Step {
    Update(Update),
    Video(Video),
}

/// What the host should know about the picture.
enum Painted {
    /// Everything up to this number is visible.
    Shown(u64),
    /// This Mac could not decode one.
    NoVideo,
}

/// Applies updates until there are no more. Skips ahead when several are waiting.
fn paint(
    size: Size,
    painter: &mut impl Canvas,
    mut changes: mpsc::Receiver<Step>,
    painted: &mpsc::UnboundedSender<Painted>,
) -> Result<()> {
    let mut receiver = Receiver::new(size)?;
    // None once it has failed, or everything would wait for each picture that is still on its way.
    let mut decoder = Some(Decoder::default());
    painter.start(size.width(), size.height())?;
    while let Some(first) = changes.blocking_recv() {
        let mut next = Some(first);
        let mut last = 0;
        while let Some(change) = next {
            last = match change {
                Step::Update(update) => {
                    let areas = receiver.apply(&update.body)?;
                    let picture = receiver.picture();
                    for area in &areas {
                        painter.upload(
                            (area.x, area.y),
                            (area.width, area.height),
                            picture.from(area),
                            picture.stride(),
                        )?;
                    }
                    let sequence = update.sequence;
                    if sequence.is_multiple_of(FINGERPRINT_EVERY) && enabled!(tracing::Level::DEBUG)
                    {
                        debug!(sequence, fingerprint = picture.fingerprint());
                    }
                    sequence
                }
                Step::Video(video) => {
                    let [x, y, width, height] = video.area.map(usize::from);
                    ensure!(
                        x + width <= size.width() && y + height <= size.height(),
                        "the host sent a video outside its screen"
                    );
                    // The receiver's picture stays as it was, since the host sends all of this area once the video is over.
                    let decoded = decoder
                        .as_mut()
                        .map(|it| it.decode(&video.body, (width, height)));
                    match decoded {
                        None => {}
                        Some(Ok(decoded)) => decoded.read(|pixels| {
                            painter.upload((x, y), (width, height), pixels.bytes, pixels.stride)
                        })??,
                        Some(Err(e)) => {
                            warn!("cannot show a video: {e:#}");
                            decoder = None;
                            if painted.send(Painted::NoVideo).is_err() {
                                return Ok(());
                            }
                        }
                    }
                    video.sequence
                }
            };
            next = changes.try_recv().ok();
        }
        if !painter.present()? {
            debug!("the window is not visible");
        }
        if painted.send(Painted::Shown(last)).is_err() {
            return Ok(());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use mux::Side;

    use super::*;

    #[tokio::test]
    async fn only_the_last_of_several_moves_counts() {
        let (send, mut input) = mpsc::unbounded_channel();
        let click = |down| Event::Button {
            button: 0,
            down,
            clicks: 1,
        };
        for event in [
            Event::Pointer(0.1, 0.1),
            Event::Pointer(0.2, 0.2),
            click(true),
            Event::Pointer(0.3, 0.3),
            Event::Pointer(0.4, 0.4),
            click(false),
        ] {
            send.send(event).unwrap();
        }
        drop(send);
        let mut ahead = None;
        let mut heard = Vec::new();
        while let Some(event) = next(&mut input, &mut ahead).await {
            heard.push(match event {
                Event::Pointer(x, _) => x,
                Event::Button { down, .. } => f64::from(down),
                _ => panic!("something else"),
            });
        }
        // A click stays where the mouse was.
        assert_eq!(heard, [0.2, 1.0, 0.4, 0.0]);
    }

    /// A disk that needs a second for the names of dragged files, and a clipboard that is busy.
    #[tokio::test(start_paused = true)]
    async fn slow_files_and_a_slow_clipboard_are_waited_for_apart() {
        let second = Duration::from_secs(1);
        let key = Input::Key {
            code: 9,
            down: true,
            repeated: false,
        };
        let mut held = Held {
            drag: Some(Box::pin(async {
                sleep(Duration::from_secs(1)).await;
                true
            })),
            dropped_at: Some(DROP),
            paste: Some((key, Box::pin(sleep(Duration::from_millis(250))))),
        };
        let started = tokio::time::Instant::now();
        // Something else happens again and again meanwhile.
        let mut ready = Vec::new();
        while ready.len() < 2 {
            if let Ok(it) = timeout(Duration::from_millis(100), held.ready()).await {
                ready.push((it, started.elapsed()));
            }
        }
        let paste = (Ready::Paste(key), Duration::from_millis(250));
        assert_eq!(ready, [paste, (Ready::Drag(true, Some(DROP)), second)]);
        assert!(timeout(second, held.ready()).await.is_err());
    }

    #[test]
    fn only_clicks_and_drops_wait_for_dropped_files() {
        let click = |down| Event::Button {
            button: 0,
            down,
            clicks: 1,
        };
        let key = Event::Key {
            code: 0,
            down: true,
            repeated: false,
        };
        assert!(waits_for_drop(&click(true)));
        assert!(waits_for_drop(&Event::FilesDropped));
        for fine in [click(false), key, Event::Pointer(0.0, 0.0), Event::Left] {
            assert!(!waits_for_drop(&fine));
        }
    }

    #[test]
    fn asks_for_the_way_ever_less_often_until_it_changes() {
        let mut wait = ASK_WAY;
        let waits = [true, false, false, false, false, false, true].map(|is_new| {
            wait = next_wait(wait, is_new);
            wait.as_secs()
        });
        assert_eq!(waits, [5, 10, 20, 40, 80, 80, 5]);
    }

    #[test]
    fn the_title_tells_only_of_large_things() {
        let moving = |done, total| describe(Progress::Moving { done, total });
        assert_eq!(moving(0, 0), None);
        assert_eq!(moving(1, WORTH_TELLING - 1), None);
        let expected = "copying, 45% of 20 MB";
        assert_eq!(moving(9_000_000, 20_000_000).as_deref(), Some(expected));
        let expected = "copying, 100% of 1.5 GB";
        assert_eq!(
            moving(1_500_000_000, 1_500_000_000).as_deref(),
            Some(expected)
        );
    }

    #[test]
    fn the_title_tells_of_relays() {
        assert_eq!(title("mini", None, None), "mini");
        assert_eq!(title("mini", None, Some(Way::Direct)), "mini");
        let relayed = title("mini", None, Some(Way::Relay));
        assert_eq!(relayed, "mini: through Tailscale’s relay");
        let both = title("mini", Some("copying failed"), Some(Way::Relay));
        assert_eq!(both, "mini: copying failed; through Tailscale’s relay");
    }

    #[tokio::test(start_paused = true)]
    async fn the_title_follows_copying_and_the_way() {
        let (titles, mut shown) = mpsc::unbounded_channel();
        let (send_progress, progress) = watch::channel(None);
        let (send_way, way) = watch::channel(None);
        let name = Name::new("mini".to_owned());
        let its_name = name.clone();
        tokio::spawn(async move {
            let set_title = move |title: &str| titles.send(title.to_owned()).unwrap();
            tell(set_title, &its_name, progress, way).await
        });

        send_way.send_replace(Some(Way::Direct));
        sleep(TELL_EVERY).await;
        assert!(shown.try_recv().is_err(), "nothing new");

        send_way.send_replace(Some(Way::Relay));
        assert_eq!(
            shown.recv().await.unwrap(),
            "mini: through Tailscale’s relay"
        );
        // The same answer again.
        send_way.send_replace(Some(Way::Relay));
        sleep(TELL_EVERY * 2).await;
        assert!(shown.try_recv().is_err(), "nothing new");

        send_progress.send_replace(Some(Progress::Failed));
        let both = "mini: copying failed; through Tailscale’s relay";
        assert_eq!(shown.recv().await.unwrap(), both);
        // Renaming puts only the name into the title, until the next answer.
        name.set("attic".to_owned());
        send_way.send_replace(Some(Way::Relay));
        let both = "attic: copying failed; through Tailscale’s relay";
        assert_eq!(shown.recv().await.unwrap(), both);
        // The failure is forgotten after a while.
        assert_eq!(
            shown.recv().await.unwrap(),
            "attic: through Tailscale’s relay"
        );

        send_way.send_replace(Some(Way::Direct));
        assert_eq!(shown.recv().await.unwrap(), "attic");

        for (full, expected) in [
            (Progress::NoSpace, "attic: not enough space on this Mac"),
            (
                Progress::NoSpaceThere,
                "attic: not enough space on the other Mac",
            ),
        ] {
            send_progress.send_replace(Some(full));
            assert_eq!(shown.recv().await.unwrap(), expected);
            // So is this.
            let after = timeout(TELL_FAILURE * 2, shown.recv()).await;
            assert_eq!(after.unwrap().unwrap(), "attic");
        }
    }

    #[test]
    fn a_host_that_refuses_is_asked_less_and_less() {
        let waits = [0, 1, 2, 3, 5, 6, u32::MAX].map(|refusals| wait(refusals).as_secs());
        assert_eq!(waits, [1, 1, 2, 4, 16, 30, 30]);
    }

    #[test]
    fn it_gives_up_only_when_trying_again_makes_no_sense() {
        let (soon, late) = (Some(Duration::from_secs(1)), Some(STABLE));
        let mut failures = Failures::default();
        assert_eq!(failures.next(soon, true), Next::Replaced);
        // A host that is off or restarts comes back some time.
        for _ in 0..1000 {
            assert_eq!(failures.next(None, false), Next::Retry);
        }
        for _ in 1..MAX_FAILURES {
            assert_eq!(failures.next(soon, false), Next::Retry);
        }
        // That one worked.
        assert_eq!(failures.next(late, false), Next::Retry);
        for _ in 1..MAX_FAILURES {
            assert_eq!(failures.next(soon, false), Next::Retry);
            assert_eq!(failures.next(None, false), Next::Retry);
        }
        assert_eq!(failures.next(soon, false), Next::GiveUp);
        // The user wants to try again.
        assert_eq!(failures.next(soon, false), Next::Retry);
    }

    #[test]
    fn says_why_there_is_no_picture() {
        let said =
            |words: &str| anyhow::Error::from(Goodbye(words.to_owned())).context("the session");
        assert_eq!(reason(&said("Turn it on."), true), "Turn it on.");
        // As older hosts say it.
        assert_eq!(reason(&said("on that Mac: no"), true), "On that Mac: no.");
        let other = anyhow!("timed out");
        assert_eq!(reason(&other, true), "The connection was lost.");
        assert_eq!(reason(&other, false), "It does not answer.");
    }

    #[test]
    fn a_single_failure_says_nothing() {
        assert!(is_quiet(Next::Retry, 0));
        assert!(!is_quiet(Next::Retry, 1));
        assert!(!is_quiet(Next::GiveUp, 0));
        assert!(!is_quiet(Next::Replaced, 0));
    }

    #[test]
    fn what_the_host_says_stays_until_the_user_tries_again() {
        let refused = anyhow::Error::from(Goodbye("Enter ABCD 2345.".to_owned()));
        let (_, text, button) = ended(Next::Retry, &refused, "mini", true);
        assert_eq!(text, "Enter ABCD 2345. Porthole keeps trying.");
        assert_eq!(button, None);
        let (title, text, button) = ended(Next::GiveUp, &refused, "mini", true);
        assert_eq!(title, "mini isn’t connected");
        assert_eq!(text, "Enter ABCD 2345.");
        assert_eq!(button, Some("Try Again"));
        let (title, _, _) = ended(Next::GiveUp, &anyhow!("timed out"), "mini", true);
        assert_eq!(title, "The connection to mini keeps breaking");
    }

    #[tokio::test]
    async fn only_the_button_goes_on() {
        let (changes, mut events) = watch::channel(Change::Resized);
        let (send, mut input) = mpsc::unbounded_channel();
        let click = || Event::Button {
            button: 0,
            down: true,
            clicks: 1,
        };
        // Too early, so it was not about this message.
        send.send(Event::Pressed).unwrap();
        let mut wait = Box::pin(pressed(&mut events, &mut input));
        let act = async {
            sleep(Duration::from_millis(50)).await;
            send.send(click()).unwrap();
            change(&changes, Change::Resized);
            sleep(Duration::from_millis(50)).await;
        };
        tokio::select! {
            _ = &mut wait => panic!("nobody has pressed it"),
            () = act => {}
        }
        send.send(Event::Pressed).unwrap();
        assert!(wait.await);
        change(&changes, Change::Closed);
        assert!(!pressed(&mut events, &mut input).await);
    }

    /// A connection to a host on this Mac, from both ends. `test` keeps the keys apart.
    async fn connect(test: &str) -> (Connection, Connection) {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../config/viewer.yaml");
        let transport = mux::load::<crate::Config>(path.as_ref()).unwrap().transport;
        let name = format!("viewer-{}-{test}", std::process::id());
        let folder = std::env::temp_dir().join(name);
        let host = Keys::open(&folder, Side::Host).unwrap();
        let viewer = Keys::open(&folder, Side::Viewer).unwrap();
        std::fs::remove_dir_all(&folder).unwrap();
        let known = host.identity();
        let host = mux::host_config(host, &transport).unwrap();
        let host = Endpoint::server(host, ([127, 0, 0, 1], 0).into()).unwrap();
        let address = host.local_addr().unwrap();
        let accepted = tokio::spawn(async move { host.accept().await.unwrap().await.unwrap() });
        let mut endpoint = endpoint().unwrap();
        let config = mux::viewer_config(&viewer, Some(known), &transport).unwrap();
        endpoint.set_default_client_config(config);
        let connection = endpoint.connect(address, HOST_NAME).unwrap().await.unwrap();
        (connection, accepted.await.unwrap())
    }

    /// What a host hears when the user does `end` during a session.
    async fn farewell(end: End) -> ConnectionError {
        let (viewer, host) = connect(&format!("{end:?}")).await;
        let connected = OnceLock::from(viewer);
        let session = async {
            connected.get().unwrap().closed().await;
            Ok(())
        };
        let _ = race(&connected, session, async { end }).await;
        drop(connected);
        host.closed().await
    }

    #[tokio::test]
    async fn a_viewer_knows_whether_it_was_replaced() {
        for (code, expected) in [(mux::REPLACED, true), (0, false)] {
            let (viewer, host) = connect(&format!("replaced-{code}")).await;
            host.close(code.into(), b"");
            viewer.closed().await;
            finish(&viewer);
            assert_eq!(is_replaced(Some(&viewer)), expected);
        }
    }

    #[tokio::test]
    async fn a_viewer_knows_that_somebody_logged_in() {
        for (code, expected) in [(mux::LOGGED_IN, true), (mux::REPLACED, false), (0, false)] {
            let (viewer, host) = connect(&format!("logged-in-{code}")).await;
            host.close(code.into(), b"");
            viewer.closed().await;
            finish(&viewer);
            assert_eq!(closed_with(Some(&viewer), mux::LOGGED_IN), expected);
        }
    }

    #[tokio::test]
    async fn the_host_hears_whether_the_user_has_left() {
        let code = async |end| match farewell(end).await {
            ConnectionError::ApplicationClosed(reason) => reason.error_code,
            other => panic!("{other:?}"),
        };
        assert_eq!(code(End::Closed).await, mux::LEFT.into());
        assert_eq!(code(End::Resized).await, 0_u8.into());
    }

    #[test]
    fn slow_scrolling_adds_up() {
        let mut scrolled = Scrolled::default();
        let steps = (0..40).map(|_| scrolled.add(0.1, -0.4));
        let sum = steps.fold((0, 0), |sum, step| (sum.0 + step.0, sum.1 + step.1));
        assert_eq!(sum, (4, -16));
    }

    #[test]
    fn the_pointer_stays_on_the_screen() {
        let size = Size::new(2560, 1600).unwrap();
        let spot = |x, y| match translate(Event::Pointer(x, y), size, &mut Scrolled::default()) {
            Some(Input::Pointer { x, y }) => (x, y),
            other => panic!("{other:?}"),
        };
        assert_eq!(spot(0.5, 0.25), (1280, 400));
        assert_eq!(spot(-0.5, 1.5), (0, 1599));
    }
}
