//! A whole session in one program: the agent's pipeline, the daemon, QUIC, and the viewer up to Metal, all as in the product.
//! Only the ends are ours: a screen that draws itself instead of macOS's capture, and a listener instead of the window.

mod drag;
mod road;
mod screen;
mod window;

use std::{
    cell::Cell,
    env, fs,
    path::{Path, PathBuf},
    process,
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU32, Ordering},
        mpsc as blocking,
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use clipboard::{Clipboard, Connection, Progress};
use engine::{Dirty, Frame, Rect};
use mac_sys::{
    capture::{Capture, Captured, Content, Event as Capturing},
    clipboard::{Clipboard as Board, wait},
    cursor::Image,
    heap::Counted,
    usage::{self, Usage},
    window::{Event, Painter},
};
use mux::{Buffered, HOST_NAME, Keys, Side, Socket, Transport};
use proto::{
    Clipboard as Message, Cursor, FromAgent, FromViewer, Input, Secret, Size, ToAgent, ToViewer,
};
use quinn::Endpoint;
use rd_agent::{Outgoing, Picture, Pipeline, Report};
use rd_viewer::{Canvas, Listener, Streams};
use rustix::time::{ClockId, clock_gettime};
use tokio::{
    net::UnixStream,
    runtime::Runtime,
    sync::{Notify, mpsc, oneshot, watch},
    task::spawn_blocking,
};

use crate::road::Speed;
use crate::screen::{Seen, Shot};
pub use crate::{
    drag::Drag,
    road::Road,
    screen::{Change, Screen},
};

#[global_allocator]
static HEAP: Counted = Counted::new();

/// How many blocks of memory this program has asked for until now, and how many bytes.
pub fn memory() -> (u64, u64) {
    HEAP.handed_out()
}

/// Anything that takes longer than this has failed.
const PATIENCE: Duration = Duration::from_secs(20);
/// While a window is dragged, the agent logs its own figures this often, in seconds.
const REPORT: u64 = 5;

/// What has happened, all on the clock of [`mac_sys::now`].
#[derive(Default)]
struct Log {
    seen: Mutex<Events>,
    changed: Condvar,
    /// All of what the viewer shows, if a window is dragged.
    whole: Mutex<Vec<u8>>,
    /// Seconds that drawing the screen took, which macOS and the apps do in the product.
    drawing: Mutex<f64>,
}

#[derive(Default)]
struct Events {
    /// When each picture appeared on the host's screen. Their numbers count from 1.
    displayed: Vec<f64>,
    /// When each key reached the host, and the picture that shows it.
    keys: Vec<(f64, u32)>,
    /// When the viewer showed which picture.
    shown: Vec<(f64, u32)>,
    /// When the viewer showed which picture of a video.
    videos: Vec<(f64, u32)>,
    /// When the viewer got a new mouse pointer.
    pointers: Vec<f64>,
    /// When text arrived at the host.
    texts: Vec<f64>,
    /// Mouse moves that reached the host.
    moves: u32,
    /// When a file was whole on the other side.
    files: Vec<f64>,
    /// How many bytes of pictures per second reach the viewer, as the host was told last.
    speed: u64,
    /// When a dragged window appeared on the host's screen after so many steps, and when the viewer showed that.
    dragged: [Vec<(f64, u32)>; 2],
    /// When the last picture from macOS appeared on the host's screen.
    captured: f64,
}

impl Log {
    fn events(&self) -> MutexGuard<'_, Events> {
        self.seen.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn whole(&self) -> MutexGuard<'_, Vec<u8>> {
        self.whole.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn add(&self, change: impl FnOnce(&mut Events)) {
        change(&mut self.events());
        self.changed.notify_all();
    }

    /// Waits until `find` finds something.
    fn wait<T>(&self, what: &str, find: impl Fn(&Events) -> Option<T>) -> Result<T> {
        let started = Instant::now();
        let mut events = self.events();
        loop {
            if let Some(found) = find(&events) {
                return Ok(found);
            }
            let left = PATIENCE.checked_sub(started.elapsed());
            let left = left.with_context(|| format!("{what} did not arrive"))?;
            events = self
                .changed
                .wait_timeout(events, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

/// When a picture was shown that is at least as new as `number`.
fn shown(events: &Events, number: u32) -> Option<f64> {
    first(&events.shown, number)
}

fn first(shown: &[(f64, u32)], number: u32) -> Option<f64> {
    let found = shown.partition_point(|(_, shown)| *shown < number);
    shown.get(found).map(|(at, _)| *at)
}

/// The viewer's painter, or none, and what it shows.
struct Watching {
    painter: Option<Painter>,
    size: (usize, usize),
    seen: Seen,
    /// Where the window was, if one is dragged.
    path: Option<drag::Path>,
    log: Arc<Log>,
}

impl Canvas for Watching {
    fn start(&mut self, width: usize, height: usize) -> Result<()> {
        self.size = (width, height);
        if self.path.is_some() {
            self.log.whole().resize(width * height * 4, 0);
        }
        self.painter
            .as_mut()
            .map_or(Ok(()), |painter| painter.start(width, height))
    }

    fn upload(
        &mut self,
        (x, y): (usize, usize),
        (width, height): (usize, usize),
        bytes: &[u8],
        stride: usize,
    ) -> Result<()> {
        let area = Rect {
            x,
            y,
            width,
            height,
        };
        if self.path.is_some() {
            let mut whole = self.log.whole();
            let rows = whole.chunks_mut(self.size.0 * 4).skip(y).take(height);
            for (to, from) in rows.zip(bytes.chunks(stride)) {
                to[x * 4..][..width * 4].copy_from_slice(&from[..width * 4]);
            }
        } else {
            self.seen.look(self.size, &area, bytes, stride);
        }
        self.painter.as_mut().map_or(Ok(()), |painter| {
            painter.upload((x, y), (width, height), bytes, stride)
        })
    }

    fn present(&mut self) -> Result<bool> {
        let presented = self.painter.as_mut().map_or(Ok(true), Painter::present)?;
        let shown = (mac_sys::now(), self.seen.number());
        let video = (shown.0, self.seen.video());
        let path = self.path.as_ref();
        let dragged = path.and_then(|path| path.find(&self.log.whole(), self.size.0 * 4));
        self.log.add(|events| {
            events.dragged[1].extend(dragged.map(|step| (shown.0, step as u32)));
            events.shown.push(shown);
            events.videos.push(video);
        });
        Ok(presented)
    }
}

/// Instead of the viewer's window. What is dragged on the host is dropped here at once.
struct Ears(Arc<Log>, Arc<Clipboard>);

impl Listener for Ears {
    fn clipboard_ready(&self) {}

    fn dragged(&self, number: u64, items: &[proto::Item]) {
        let (log, clipboard, files) = (self.0.clone(), self.1.clone(), items.len());
        thread::spawn(
            move || match clipboard.fetch_dragged(number, files, 0, |_| Ok(())) {
                Ok(()) => log.add(|events| events.files.push(mac_sys::now())),
                Err(e) => eprintln!("the file did not arrive: {e:#}"),
            },
        );
    }

    fn refused(&self) {}

    fn pointer(&self, _: Image) {
        self.0.add(|events| events.pointers.push(mac_sys::now()));
    }
}

/// What the host's screen shows.
enum Shown {
    /// Drawn by [`Screen`].
    Drawn(Shot),
    /// From macOS.
    Real(Captured),
}

impl Picture for Shown {
    fn displayed(&self) -> f64 {
        match self {
            Self::Drawn(shot) => shot.displayed(),
            Self::Real(captured) => Picture::displayed(captured),
        }
    }

    fn dirty(&self) -> Dirty {
        match self {
            Self::Drawn(shot) => shot.dirty(),
            Self::Real(captured) => Picture::dirty(captured),
        }
    }

    fn read<T>(&self, look: impl FnOnce(&Frame<'_>) -> T) -> Result<T> {
        match self {
            Self::Drawn(shot) => shot.read(look),
            Self::Real(captured) => Picture::read(captured, look),
        }
    }
}

/// Shows the pipeline what macOS captures of the display with the dragged window.
fn capture(
    (display, path): (u32, drag::Path),
    pipeline: &Arc<Pipeline<Shown>>,
    log: &Arc<Log>,
) -> Result<Capture> {
    let (pipeline, log) = (pipeline.clone(), log.clone());
    Capture::start(display, Content::AllExcept(&[]), move |event| match event {
        Capturing::Frame(captured) => {
            let step = captured.read(|pixels| path.find(pixels.bytes, pixels.stride));
            log.add(|events| {
                events.captured = captured.displayed;
                if let Ok(Some(step)) = step {
                    events.dragged[0].push((captured.displayed, step as u32));
                }
            });
            pipeline.show(Shown::Real(captured));
        }
        Capturing::Stopped(e) => pipeline.end(Err(e)),
    })
}

/// Where two pictures differ: rows, and bytes in them. The rows of `a` have nothing behind their pixels.
fn different(a: &[u8], row: usize, b: &[u8], stride: usize) -> Vec<(usize, usize)> {
    let rows = a.chunks(row).zip(b.chunks(stride)).enumerate();
    let different = rows.flat_map(|(row, (a, b))| {
        let bytes = a.iter().zip(b).enumerate();
        bytes.filter_map(move |(at, (a, b))| (a != b).then_some((row, at)))
    });
    different.collect()
}

/// What the host's apps do.
enum Act {
    Key,
    Change(Change),
    /// The drawn window goes there, which is so many steps of its path.
    Drag((usize, usize), usize),
    /// Somebody wants to know the length of a row and all pixels.
    Look(blocking::Sender<(usize, Vec<u8>)>),
}

/// How a session is measured.
#[derive(Debug, Clone, Copy)]
pub struct Setup {
    /// Of the host's screen.
    pub size: (u16, u16),
    /// Whether the viewer paints with Metal. Without a window, so nothing appears on the screen.
    pub paints: bool,
    /// Between the viewer and the host, or this Mac's own network at full speed.
    pub road: Option<Road>,
}

/// How a drag went.
pub struct Dragged {
    /// Pictures per second that macOS showed and captured.
    pub captured: f64,
    /// Pictures per second that the viewer showed whole.
    pub shown: f64,
    /// Seconds from each captured picture until the viewer showed that or something newer.
    pub delays: Vec<f64>,
    /// Seconds from each picture that the viewer showed to the next one.
    pub gaps: Vec<f64>,
}

/// When macOS and the viewer first showed the dragged window after so many steps.
struct Steps {
    captured: Vec<(f64, u32)>,
    shown: Vec<(f64, u32)>,
    from: f64,
    to: f64,
}

impl Steps {
    /// How it went from one time to another.
    fn between(&self, from: f64, to: f64) -> Dragged {
        let within = |steps: &[(f64, u32)]| {
            let within = steps.iter().filter(|(at, _)| (from..=to).contains(at));
            within.copied().collect::<Vec<_>>()
        };
        let (captured, shown) = (within(&self.captured), within(&self.shown));
        let delay = |(at, step): &(f64, u32)| Some(first(&self.shown, *step)? - at);
        Dragged {
            captured: captured.len() as f64 / (to - from),
            shown: shown.len() as f64 / (to - from),
            delays: captured.iter().filter_map(delay).collect(),
            gaps: shown.windows(2).map(|it| it[1].0 - it[0].0).collect(),
        }
    }
}

/// A session that runs.
pub struct Session {
    log: Arc<Log>,
    input: mpsc::UnboundedSender<Event>,
    acts: blocking::Sender<Act>,
    /// What the viewer's clipboard sends.
    copied: mpsc::UnboundedSender<Message>,
    /// The clipboards of the viewer and the host.
    clipboards: [Arc<Connection>; 2],
    pointer: watch::Sender<Option<Cursor>>,
    /// Of the road.
    speed: Option<Speed>,
    /// Why the session ended, if it did.
    ended: Arc<Mutex<Option<String>>>,
    /// Kept until the end.
    _open: oneshot::Sender<()>,
    /// The last one of it has to go on the main thread.
    /// The viewer's clipboard, which no other program knows.
    board: Board,
    /// The viewer's and the host's.
    shared: [Arc<Clipboard>; 2],
    /// Both sides end when it goes.
    stop: Option<watch::Sender<()>>,
    sides: Vec<thread::JoinHandle<()>>,
    runtimes: Vec<Runtime>,
    folder: PathBuf,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop = None;
        for side in self.sides.drain(..) {
            if side.join().is_err() {
                eprintln!("a side of the session has crashed");
            }
        }
        for runtime in self.runtimes.drain(..) {
            runtime.shutdown_background();
        }
        if let Err(e) = fs::remove_dir_all(&self.folder) {
            eprintln!("could not remove {}: {e}", self.folder.display());
        }
    }
}

/// Draws what the apps do, and shows it to the capture.
fn draw(size: Size, acts: &blocking::Receiver<Act>, pipeline: &Pipeline<Shown>, log: &Log) {
    let mut screen = Screen::new(size);
    while let Ok(act) = acts.recv() {
        let arrived = mac_sys::now();
        let number = match act {
            Act::Key => screen.change(Change::Letter),
            Act::Change(change) => screen.change(change),
            Act::Drag(to, step) => {
                screen.drag(to);
                step as u32
            }
            Act::Look(whoever) => {
                // Nobody waits for it any more if this fails.
                let _ = whoever.send((size.width() * 4, screen.pixels().to_vec()));
                continue;
            }
        };
        // Only if the pipeline keeps more pictures than macOS has.
        let shot = screen.shot().expect("a free picture");
        let displayed = shot.displayed();
        log.add(|events| {
            if matches!(act, Act::Drag(..)) {
                events.captured = displayed;
                events.dragged[0].push((displayed, number));
                return;
            }
            events.displayed.push(displayed);
            if matches!(act, Act::Key) {
                events.keys.push((arrived, number));
            }
        });
        let time = clock_gettime(ClockId::ThreadCPUTime);
        *log.drawing.lock().unwrap_or_else(PoisonError::into_inner) =
            time.tv_sec as f64 + time.tv_nsec as f64 / 1e9;
        pipeline.show(Shown::Drawn(shot));
    }
    pipeline.end(Ok(()));
}

/// The host's agent, with a screen of its own.
async fn host(
    socket: PathBuf,
    log: Arc<Log>,
    (acts, todo): (blocking::Sender<Act>, blocking::Receiver<Act>),
    outgoing: impl FnOnce(mpsc::UnboundedReceiver<FromAgent>) -> Outgoing,
    clipboard: Arc<Connection>,
    dragged: Option<(Option<u32>, drag::Path)>,
) -> Result<()> {
    let socket = UnixStream::connect(socket).await?;
    mux::widen(&socket)?;
    let (from_daemon, to_daemon) = socket.into_split();
    let (mut from_daemon, mut to_daemon) = (Buffered::new(from_daemon), Socket::new(to_daemon));
    let ToAgent::Start { size, .. } = mux::read(&mut from_daemon).await? else {
        bail!("no start");
    };
    to_daemon.write(&FromAgent::Started { size }).await?;
    let pipeline = Arc::new(Pipeline::new(
        size,
        Report::new(if dragged.is_some() { REPORT } else { 0 }),
    ));
    let (send, updates) = mpsc::unbounded_channel();
    let worker = spawn_blocking({
        let pipeline = pipeline.clone();
        move || pipeline.run(size, &send)
    });
    let capture = if let Some((Some(display), path)) = dragged {
        let (pipeline, log) = (pipeline.clone(), log.clone());
        Some(spawn_blocking(move || capture((display, path), &pipeline, &log)).await??)
    } else {
        thread::spawn({
            let (pipeline, log) = (pipeline.clone(), log.clone());
            move || {
                // As the thread on which macOS delivers pictures.
                mux::hurry();
                draw(size, &todo, &pipeline, &log)
            }
        });
        None
    };
    let incoming = async {
        loop {
            match mux::read(&mut from_daemon).await? {
                ToAgent::Shown { sequence, speed } => {
                    log.add(|events| events.speed = speed);
                    pipeline.shown(sequence, speed);
                }
                ToAgent::NoVideo => pipeline.no_video(),
                ToAgent::Input(Input::Key { down: true, .. }) => acts.send(Act::Key)?,
                ToAgent::Input(Input::Pointer { .. }) => log.add(|events| events.moves += 1),
                ToAgent::Clipboard(Message::Text { .. }) => {
                    log.add(|events| events.texts.push(mac_sys::now()));
                }
                ToAgent::Clipboard(Message::Drag { number, items }) => {
                    let dragged = clipboard.receive_drag(number, &items)?;
                    let (clipboard, log) = (clipboard.clone(), log.clone());
                    tokio::spawn(async move {
                        if clipboard.fetch(&dragged).await {
                            log.add(|events| events.files.push(mac_sys::now()));
                        }
                    });
                }
                ToAgent::Clipboard(
                    message @ (Message::Get { .. } | Message::More { .. } | Message::Stop { .. }),
                ) => clipboard.receive(message),
                ToAgent::Bulk(bulk) => clipboard.receive_bulk(bulk),
                ToAgent::Lock => return Ok(()),
                _ => {}
            }
        }
    };
    let (visible, ready) = (Cell::new(false), Notify::new());
    let result = tokio::select! {
        result = outgoing(updates).send(&mut to_daemon, &visible, &ready) => result.map(drop),
        result = incoming => result,
    };
    if let Some(capture) = capture {
        spawn_blocking(move || capture.stop()).await??;
    }
    pipeline.end(Ok(()));
    worker.await?.and(result)
}

/// The viewer, up to its window.
async fn viewer(
    (address, transport): (std::net::SocketAddr, Transport),
    folder: PathBuf,
    size: Size,
    canvas: Watching,
    (shared, clipboard, copied, bulk): (
        Arc<Clipboard>,
        Arc<Connection>,
        mpsc::UnboundedReceiver<Message>,
        mpsc::Receiver<proto::Bulk>,
    ),
    mut input: mpsc::UnboundedReceiver<Event>,
) -> Result<()> {
    let keys = Keys::open(&folder, Side::Viewer)?;
    let host = Keys::open(&folder, Side::Host)?.identity();
    let mut endpoint = Endpoint::client((std::net::Ipv4Addr::LOCALHOST, 0).into())?;
    endpoint.set_default_client_config(mux::viewer_config(&keys, Some(host), &transport)?);
    let connection = endpoint.connect(address, HOST_NAME)?.await?;
    let (mut to_host, mut from_host) = connection.open_bi().await?;
    let version = mux::version(&connection);
    mux::write(&mut to_host, &FromViewer::Hello { version, size }).await?;
    let welcome = mux::read::<ToViewer>(&mut from_host).await?;
    ensure!(welcome == ToViewer::Welcome { size }, "{welcome:?}");
    let ears = Ears(canvas.log.clone(), shared);
    let canvas = Arc::new(tokio::sync::Mutex::new(canvas));
    let streams = Streams {
        connection: &connection,
        to_host,
        from_host,
    };
    streams
        .run(
            size,
            &canvas,
            &ears,
            (&*clipboard, copied, bulk),
            &mut input,
        )
        .await
}

impl Session {
    /// Starts a session, and waits until the viewer shows the first picture. Only on the main thread, which macOS's clipboard
    /// needs.
    pub fn start(setup: Setup) -> Result<Self> {
        let session = Self::begin(setup, None)?;
        session.change(Change::Switch)?;
        Ok(session)
    }

    /// The same, but shows the window that `drag` moves.
    pub fn watch(setup: Setup, drag: &Drag) -> Result<Self> {
        let session = Self::begin(setup, Some((drag.display(), drag.path.clone())))?;
        if drag.display().is_none() {
            let (at, step) = drag.place();
            session.act(Act::Drag(at, step))?;
        }
        session.wait("the first picture", |events| events.shown.first().copied())?;
        Ok(session)
    }

    fn begin(setup: Setup, dragged: Option<(Option<u32>, drag::Path)>) -> Result<Self> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        let folder = env::temp_dir().join(format!("porthole-bench-{}-{number}", process::id()));
        fs::create_dir_all(&folder)?;
        let size = Size::new(setup.size.0, setup.size.1)?;
        let log = Arc::new(Log::default());
        // As in the product, where each is a program of its own.
        let runtimes = (0..3).map(|_| mux::runtime());
        let runtimes = runtimes.collect::<std::io::Result<Vec<_>>>()?;
        let [here, there, network] = &runtimes[..] else {
            bail!("three runtimes");
        };
        let settings = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/daemon.yaml");
        let (address, transport) = {
            let _inside = network.enter();
            rdd::serve_here(&folder, &settings)?
        };
        let (address, speed) = match setup.road {
            Some(road) => {
                let (address, speed) = network.block_on(road.open(address))?;
                (address, Some(speed))
            }
            None => (address, None),
        };
        let ended = Arc::new(Mutex::new(None));
        let end = |who: &'static str| {
            let (ended, log) = (ended.clone(), log.clone());
            move |result: Result<()>| {
                let why = result.map_or_else(|e| format!("{who}: {e:#}"), |()| who.to_owned());
                ended
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .get_or_insert(why);
                log.changed.notify_all();
            }
        };

        let (open, opened) = oneshot::channel();
        let (pointer, pointers) = watch::channel(None);
        // Never looked at, and no other program knows them.
        let name = |side| format!("porthole-bench-{}-{number}-{side}", process::id());
        let there_shared = Clipboard::new(Board::named(&name("host")), false);
        let (there_clipboard, copied, bulk) = there_shared.connect();
        there_clipboard.open(false);
        let there_clipboard = Arc::new(there_clipboard);
        let (_, lines) = mpsc::unbounded_channel();
        let outgoing = move |updates| Outgoing {
            updates,
            open: opened,
            pointers,
            copied,
            bulk,
            lines,
        };
        let (acts, todo) = blocking::channel();
        let (stop, stopped) = watch::channel(());
        let host = {
            let (socket, log, acts) = (folder.join("agent.sock"), log.clone(), acts.clone());
            let (clipboard, dragged) = (there_clipboard.clone(), dragged.clone());
            let (done, handle, mut stopped) =
                (end("the host"), there.handle().clone(), stopped.clone());
            // Its future stays on one thread, as in the product.
            thread::spawn(move || {
                mux::hurry();
                handle.block_on(async {
                    tokio::select! {
                        result = host(socket, log, (acts, todo), outgoing, clipboard, dragged) => done(result),
                        _ = stopped.changed() => {}
                    }
                });
            })
        };

        let canvas = Watching {
            painter: setup.paints.then(Painter::new).transpose()?,
            size: (0, 0),
            seen: Seen::default(),
            path: dragged.map(|(_, path)| path),
            log: log.clone(),
        };
        let board = Board::named(&name("viewer"));
        let shared = Clipboard::new(Board::named(&name("viewer")), false);
        let (clipboard, mut its_own, pieces) = shared.connect();
        clipboard.open(false);
        let clipboard = Arc::new(clipboard);
        let (copied, from_clipboard) = mpsc::unbounded_channel();
        // Between them comes what the measurements send.
        here.spawn({
            let copied = copied.clone();
            async move {
                while let Some(message) = its_own.recv().await {
                    if copied.send(message).is_err() {
                        break;
                    }
                }
            }
        });
        let (input, events) = mpsc::unbounded_channel();
        let watching = viewer(
            (address, transport),
            folder.clone(),
            size,
            canvas,
            (shared.clone(), clipboard.clone(), from_clipboard, pieces),
            events,
        );
        let viewer = {
            let (done, handle, mut stopped) = (end("the viewer"), here.handle().clone(), stopped);
            thread::spawn(move || {
                mux::hurry();
                handle.block_on(async {
                    tokio::select! {
                        result = watching => done(result),
                        _ = stopped.changed() => {}
                    }
                });
            })
        };

        let session = Self {
            log,
            input,
            acts,
            copied,
            clipboards: [clipboard, there_clipboard],
            pointer,
            speed,
            ended,
            _open: open,
            board,
            shared: [shared, there_shared],
            stop: Some(stop),
            sides: vec![host, viewer],
            runtimes,
            folder,
        };
        // Before macOS 27 the clipboards need the main thread to open, which whoever measures holds from now on.
        wait(|| session.clipboards.iter().all(|it| it.is_settled()))?;
        Ok(session)
    }

    fn wait<T>(&self, what: &str, find: impl Fn(&Events) -> Option<T>) -> Result<T> {
        self.log.wait(what, find).with_context(|| {
            let ended = self.ended.lock().unwrap_or_else(PoisonError::into_inner);
            ended.clone().unwrap_or_else(|| "it still runs".to_owned())
        })
    }

    fn act(&self, act: Act) -> Result<()> {
        self.acts.send(act).ok().context("the host has ended")
    }

    /// The host's screen changes. Returns the seconds until the viewer showed all of it.
    pub fn change(&self, change: Change) -> Result<f64> {
        let number = self.log.events().displayed.len();
        self.act(Act::Change(change))?;
        self.wait("a picture", |events| {
            let displayed = events.displayed.get(number)?;
            Some(shown(events, number as u32 + 1)? - displayed)
        })
    }

    /// The host's screen changes `count` times, `hertz` times per second, whether the viewer keeps up or not. Returns for each
    /// time the seconds until the viewer showed that or something newer.
    pub fn changes(&self, change: Change, count: usize, hertz: f64) -> Result<Vec<f64>> {
        let first = self.log.events().displayed.len();
        let started = Instant::now();
        for step in 0..count {
            self.act(Act::Change(change))?;
            let next = started + Duration::from_secs_f64((step + 1) as f64 / hertz);
            thread::sleep(next.saturating_duration_since(Instant::now()));
        }
        let shown = |events: &Events, number| match change {
            Change::Video => self::first(&events.videos, number),
            _ => shown(events, number),
        };
        self.wait("the last picture", |events| {
            shown(events, (first + count) as u32)
        })?;
        let events = self.log.events();
        let numbers = first..first + count;
        let delay =
            |number: usize| Some(shown(&events, number as u32 + 1)? - events.displayed[number]);
        numbers.map(|it| delay(it).context("never shown")).collect()
    }

    /// Drags the window of `drag` for so many `seconds`, `hertz` steps per second.
    pub fn drag(&self, drag: &mut Drag, seconds: f64, hertz: f64) -> Result<Dragged> {
        let steps = self.steps(drag, seconds, hertz, |_| {})?;
        Ok(steps.between(steps.from, steps.to))
    }

    /// The same. Returns how the first second went, and the rest.
    pub fn drag_begins(&self, drag: &mut Drag, seconds: f64, hertz: f64) -> Result<[Dragged; 2]> {
        let steps = self.steps(drag, seconds, hertz, |_| {})?;
        let then = steps.from + 1.0;
        Ok([
            steps.between(steps.from, then),
            steps.between(then, steps.to),
        ])
    }

    /// The same as [`Session::drag`], but halfway the road gets another speed, in bytes per second. Returns how it went before that, in the first second after
    /// it, and then.
    pub fn drag_on_another_road(
        &self,
        drag: &mut Drag,
        seconds: f64,
        hertz: f64,
        speed: f64,
    ) -> Result<[Dragged; 3]> {
        let road = self.speed.as_ref().context("no road")?;
        let half = (seconds * hertz / 2.0) as usize;
        let changed = Mutex::new(0.0);
        let steps = self.steps(drag, seconds, hertz, |step| {
            if step == half {
                road.set(speed);
                *changed.lock().unwrap_or_else(PoisonError::into_inner) = mac_sys::now();
            }
        })?;
        let changed = changed.into_inner().unwrap_or_else(PoisonError::into_inner);
        Ok([
            steps.between(steps.from, changed),
            steps.between(changed, changed + 1.0),
            steps.between(changed + 1.0, steps.to),
        ])
    }

    fn steps(
        &self,
        drag: &mut Drag,
        seconds: f64,
        hertz: f64,
        each: impl Fn(usize),
    ) -> Result<Steps> {
        let before = drag.path.len() as u32;
        let from = mac_sys::now();
        drag.drag(seconds, hertz, each, |at, step| {
            self.act(Act::Drag(at, step))
        })?;
        let to = mac_sys::now();
        let last = self.wait("the captured window", |events| {
            events.dragged[0].last().map(|(_, step)| *step)
        })?;
        self.wait("the window", |events| first(&events.dragged[1], last))?;
        let events = self.log.events();
        // Each step only once, when it was there first.
        let [captured, shown] = [0, 1].map(|side| {
            let mut newest = before;
            let steps = events.dragged[side].iter();
            let new = steps.filter(|(_, step)| {
                let is_new = *step > newest;
                newest = newest.max(*step);
                is_new
            });
            new.copied().collect()
        });
        Ok(Steps {
            captured,
            shown,
            from,
            to,
        })
    }

    /// Waits until the viewer shows nothing new for a second, now that the window rests, and the picture is exact. Returns how many seconds
    /// after the drag the last picture came, and how many bytes still differ from the host's screen: none, unless it never becomes exact.
    pub fn rests(&self, drag: &Drag) -> Result<(f64, usize)> {
        let started = Instant::now();
        loop {
            thread::sleep(Duration::from_millis(100));
            let events = self.log.events();
            let last = events.shown.last().context("nothing was shown")?.0;
            let late = started.elapsed() > PATIENCE;
            if mac_sys::now() - last.max(events.captured) < 1.0 {
                ensure!(!late, "the picture does not rest");
                continue;
            }
            // On a slow connection the next piece may take longer than that second.
            let different = self.differs(drag)?;
            if different.is_empty() || late {
                if let (Some(first), Some(last)) = (different.first(), different.last()) {
                    eprintln!("not exact from {first:?} to {last:?} (row, byte)");
                }
                return Ok((last - drag.ended, different.len()));
            }
        }
    }

    /// Where the viewer's picture is not the host's screen: rows, and bytes in them.
    fn differs(&self, drag: &Drag) -> Result<Vec<(usize, usize)>> {
        let Some(display) = drag.display() else {
            let (send, pixels) = blocking::channel();
            self.act(Act::Look(send))?;
            let (row, pixels) = pixels.recv_timeout(PATIENCE)?;
            return Ok(different(&self.log.whole(), row, &pixels, row));
        };
        let (send, pictures) = blocking::channel();
        let capture = Capture::start(display, Content::AllExcept(&[]), move |event| {
            // Only the first one counts.
            let _ = send.send(event);
        })?;
        let different = match pictures.recv_timeout(PATIENCE)? {
            Capturing::Frame(captured) => captured.read(|pixels| {
                let whole = self.log.whole();
                different(&whole, pixels.width * 4, pixels.bytes, pixels.stride)
            })?,
            Capturing::Stopped(e) => return Err(e),
        };
        capture.stop()?;
        Ok(different)
    }

    fn press(&self) -> Result<(f64, usize)> {
        let before = self.log.events().keys.len();
        let pressed = mac_sys::now();
        for down in [true, false] {
            let key = Event::Key {
                code: 0,
                down,
                repeated: false,
            };
            self.input.send(key).ok().context("the viewer has ended")?;
        }
        Ok((pressed, before))
    }

    /// The viewer's user presses a key. Returns the seconds until the host's app had it, and until the viewer showed the letter.
    pub fn key(&self) -> Result<(f64, f64)> {
        let (pressed, before) = self.press()?;
        let (arrived, shown) = self.wait("a letter", |events| {
            let (arrived, number) = events.keys.get(before)?;
            Some((*arrived, shown(events, *number)?))
        })?;
        Ok((arrived - pressed, shown - pressed))
    }

    /// The viewer's user copies something on their own Mac, comes back to the window and types at once. Returns the seconds until the
    /// host's app had the key. The clipboard is busy for all of that time, because this holds up the main thread.
    pub fn key_after_copy(&self) -> Result<f64> {
        self.board.copy("copied here", false)?;
        let entered = self.input.send(Event::Entered);
        entered.ok().context("the viewer has ended")?;
        Ok(self.key()?.0)
    }

    /// The host's mouse pointer changes. Returns the seconds until the viewer has it.
    pub fn pointer(&self) -> Result<f64> {
        let before = self.log.events().pointers.len();
        let (width, height) = (32, 32);
        let pixels = vec![before as u8; usize::from(width) * usize::from(height) * 4];
        let changed = mac_sys::now();
        self.pointer.send_replace(Some(Cursor {
            width,
            height,
            x: 0,
            y: 0,
            body: engine::pack(&pixels)?,
        }));
        self.wait("a pointer", |events| events.pointers.get(before).copied())
            .map(|arrived| arrived - changed)
    }

    /// The viewer's user moves the mouse `count` times at once.
    pub fn moves(&self, count: usize) -> Result<()> {
        for step in 0..count {
            let at = Event::Pointer(step as f64 / count as f64, 0.5);
            self.input.send(at).ok().context("the viewer has ended")?;
        }
        Ok(())
    }

    /// How many mouse moves the host has got until now.
    pub fn moved(&self) -> u32 {
        self.log.events().moves
    }

    /// From now on the road has another speed, in bytes per second.
    pub fn set_speed(&self, speed: f64) -> Result<()> {
        self.speed.as_ref().context("no road")?.set(speed);
        Ok(())
    }

    /// Text of the viewer's clipboard sets out for the host.
    pub fn paste(&self, bytes: usize) -> Result<()> {
        let text = Message::Text {
            number: 1,
            text: Secret::new("x".repeat(bytes)),
        };
        self.copied.send(text).ok().context("the viewer has ended")
    }

    /// Waits until the host has got so many texts in all.
    pub fn pasted(&self, count: usize) -> Result<()> {
        self.wait("the text", |events| {
            (events.texts.len() >= count).then_some(())
        })
    }

    /// Drags a file of so many bytes from one side to the other, and drops it there.
    pub fn send_file(&self, way: Way, bytes: u64) -> Result<()> {
        let path = self.folder.join(format!("file of {bytes}"));
        fs::File::create(&path)?.set_len(bytes)?;
        let clipboard = &self.clipboards[way as usize];
        let known = self.runtimes[way as usize].block_on(async {
            clipboard.settled().await;
            clipboard.drag(vec![path]).await
        });
        ensure!(known, "nothing was dragged");
        Ok(())
    }

    /// Waits until so many files are whole on the other side.
    pub fn files(&self, count: usize) -> Result<()> {
        self.wait("the file", |events| {
            (events.files.len() >= count).then_some(())
        })
    }

    /// How many bytes of pictures per second reach the viewer, as the host knows it. 0 if it doesn't.
    pub fn speed(&self) -> u64 {
        self.log.events().speed
    }

    /// How many bytes of the file have arrived until now.
    pub fn arrived(&self, way: Way) -> u64 {
        let receives = &self.shared[1 - way as usize];
        match *receives.progress().borrow() {
            Some(Progress::Moving { done, .. }) => done,
            _ => 0,
        }
    }

    /// What `work` uses.
    pub fn cost<T>(&self, work: impl FnOnce(&Self) -> Result<T>) -> Result<(T, Cost)> {
        let drawing = || {
            *self
                .log
                .drawing
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
        };
        let (usage, drawn, heap) = (usage::now()?, drawing(), HEAP.handed_out());
        let result = work(self)?;
        let mut used = usage::now()?.since(usage);
        used.processor -= drawing() - drawn;
        let now = HEAP.handed_out();
        let cost = Cost {
            usage: used,
            blocks: now.0 - heap.0,
            bytes: now.1 - heap.1,
        };
        Ok((result, cost))
    }
}

/// Which way a file goes.
#[derive(Debug, Clone, Copy)]
pub enum Way {
    /// From the viewer.
    ToHost,
    /// From the host.
    ToViewer,
}

/// What some work has cost viewer, daemon and agent together.
#[derive(Debug, Clone, Copy)]
pub struct Cost {
    /// Without drawing the host's screen.
    pub usage: Usage,
    /// Pieces of memory asked for.
    pub blocks: u64,
    /// Bytes in them. Every copy of a picture that is made on the way is in here.
    pub bytes: u64,
}
