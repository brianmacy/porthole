//! Messages between the viewer, the daemon and the agent.
//!
//! Every message is a kind (1 byte), a length (4 bytes, little-endian) and that many bytes. A reader checks the
//! length against the kind's limit before it reads on, so a hostile peer cannot make it store much.

use std::{fmt, time::Duration};

use bytes::{Buf, Bytes};

/// The viewer must use this version, or at least [`OLDEST`].
pub const VERSION: u16 = 9;
/// Viewers that the host still understands, so that it can be updated first.
pub const OLDEST: u16 = 3;
/// The first version that has a [`Cursor`].
pub const WITH_CURSOR: u16 = 4;
/// The first version that knows more than text on the [`Clipboard`], and [`Bulk`].
pub const WITH_FILES: u16 = 5;
/// The first version that knows [`Clipboard::Drag`].
pub const WITH_DRAGS: u16 = 6;
/// The first version in which every [`Lane`] has a stream of its own.
pub const WITH_LANES: u16 = 7;
/// The first version whose viewer knows [`Video`] and says in [`FromViewer::Shown`] how fast pictures arrive. An agent sends no video
/// before it has heard that.
pub const WITH_VIDEO: u16 = 8;
/// The first version that knows [`Clipboard::Full`].
pub const WITH_FULL: u16 = 9;

/// What a host of this `version` announces to its whole tailnet, so that viewers find it and its `port` without any setup.
pub fn announcement(version: &str, port: u16) -> String {
    format!("porthole/{version} port/{port}")
}

/// The port from an [`announcement`] as Tailscale passes it on, such as `tailscale-rs (porthole/0.1.0 port/4500)`.
pub fn announced_port(app: &str) -> Option<u16> {
    let mut words = app.split([' ', '(', ')']);
    words.find(|word| word.starts_with("porthole/"))?;
    words.next()?.strip_prefix("port/")?.parse().ok()
}

/// Bytes before the contents of every message.
pub const HEADER: usize = 5;

/// Longest text in a message. Longer text is cut off.
const MAX_TEXT: usize = 512;

/// After the viewer's user has ended their password. macOS may take this long to unlock the screen, or to log them in.
pub const UNLOCKS_WITHIN: Duration = Duration::from_secs(30);

/// Why a message was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// No message of this kind goes in this direction.
    UnknownKind(u8),
    /// Longer than this kind may be.
    TooLong,
    /// The contents do not fit the kind.
    Malformed,
    /// A screen size outside the limits.
    BadSize,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownKind(kind) => write!(f, "unknown message kind {kind}"),
            Self::TooLong => f.write_str("message too long"),
            Self::Malformed => f.write_str("malformed message"),
            Self::BadSize => f.write_str("screen size outside the limits"),
        }
    }
}

impl std::error::Error for Error {}

/// A screen size in pixels that is known to be within the limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Size {
    width: u16,
    height: u16,
}

impl Size {
    /// The largest screen, 5K.
    pub const MAX: Self = Self {
        width: 5120,
        height: 2880,
    };
    /// The smallest screen.
    pub const MIN: Self = Self {
        width: 640,
        height: 400,
    };

    /// Sizes must be even, because HiDPI draws every point with 2x2 pixels.
    pub fn new(width: u16, height: u16) -> Result<Self, Error> {
        let fits = (Self::MIN.width..=Self::MAX.width).contains(&width)
            && (Self::MIN.height..=Self::MAX.height).contains(&height);
        if fits && width.is_multiple_of(2) && height.is_multiple_of(2) {
            Ok(Self { width, height })
        } else {
            Err(Error::BadSize)
        }
    }

    /// Pixels per row.
    pub fn width(self) -> usize {
        self.width.into()
    }

    /// Rows.
    pub fn height(self) -> usize {
        self.height.into()
    }

    fn encode(self, out: &mut Vec<u8>) {
        out.extend(self.width.to_le_bytes());
        out.extend(self.height.to_le_bytes());
    }
}

/// One change of the picture. `body` is for the engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Update {
    /// Counts up from 0 within a session.
    pub sequence: u64,
    /// Compressed change.
    pub body: Bytes,
}

/// An area of the picture as the next picture of a video, painted over what the updates say. It ends when an update has the same area.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Video {
    /// Counts together with [`Update::sequence`].
    pub sequence: u64,
    /// Left and top edge, width and height, in pixels. They may be outside the picture.
    pub area: [u16; 4],
    /// HEVC, which only the viewer's decoder can check.
    pub body: Bytes,
}

/// What the host's mouse pointer looks like. The viewer draws it, so that it follows the hand at once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cursor {
    /// In pixels, with 2x2 for every point. At least 1, at most [`Cursor::MAX_SIDE`].
    pub width: u16,
    /// The same.
    pub height: u16,
    /// The pixel that points at something, from the left.
    pub x: u16,
    /// The same, from the top.
    pub y: u16,
    /// Compressed pixels, for the engine.
    pub body: Vec<u8>,
}

impl Cursor {
    /// Longest side in pixels.
    pub const MAX_SIDE: u16 = 512;
    /// Bytes per pixel.
    pub const PIXEL: usize = 4;
    const MAX_BODY: usize =
        Self::MAX_SIDE as usize * Self::MAX_SIDE as usize * Self::PIXEL * 17 / 16;

    /// How many bytes its pixels have.
    pub fn bytes(&self) -> usize {
        usize::from(self.width) * usize::from(self.height) * Self::PIXEL
    }

    fn parts(&self) -> (Vec<u8>, Bytes) {
        let numbers = [self.width, self.height, self.x, self.y];
        let writer = numbers.iter().fold(Writer::new(CURSOR), |writer, number| {
            writer.put(&number.to_le_bytes())
        });
        writer.put(&self.body).finish()
    }

    fn decode(contents: Vec<u8>) -> Result<Self, Error> {
        let mut reader = Reader(&contents);
        let (width, height) = (reader.u16()?, reader.u16()?);
        let (x, y) = (reader.u16()?, reader.u16()?);
        if width.max(height) > Self::MAX_SIDE || x >= width || y >= height {
            return Err(Error::Malformed);
        }
        Ok(Self {
            width,
            height,
            x,
            y,
            body: reader.0.to_vec(),
        })
    }
}

/// What the user does. Coordinates are pixels of the picture.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Input {
    /// A key went up or down, or repeats.
    Key {
        /// Apple's virtual key code.
        code: u16,
        /// Pressed.
        down: bool,
        /// Still pressed.
        repeated: bool,
    },
    /// The mouse moved.
    Pointer {
        /// From the left.
        x: u16,
        /// From the top.
        y: u16,
    },
    /// A mouse button went up or down, where the mouse is.
    Button {
        /// 0 is left, 1 right. At most 31.
        button: u8,
        /// Pressed.
        down: bool,
        /// 2 for a double click.
        clicks: u8,
    },
    /// Two fingers or a wheel moved by this many points.
    Scroll {
        /// Horizontally.
        x: i16,
        /// Vertically.
        y: i16,
        /// `NSEventPhase` of the fingers.
        phase: u8,
        /// `NSEventPhase` of the movement after the fingers left.
        momentum: u8,
    },
    /// Nothing is pressed any more.
    Release,
}

/// Shows only the kind, so that no log ever contains what somebody types.
impl fmt::Debug for Input {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Key { .. } => "Key",
            Self::Pointer { .. } => "Pointer",
            Self::Button { .. } => "Button",
            Self::Scroll { .. } => "Scroll",
            Self::Release => "Release",
        })
    }
}

/// What is on a clipboard. Not its contents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Contents {
    /// There is text.
    pub text: bool,
    /// There is a picture.
    pub image: bool,
    /// How many files and folders, at most [`Contents::MAX_FILES`].
    pub files: u16,
}

impl Contents {
    /// Nothing but text.
    pub const TEXT: Self = Self {
        text: true,
        image: false,
        files: 0,
    };
    /// Folders count as one, whatever is in them.
    pub const MAX_FILES: u16 = 1000;

    /// Whether there is nothing.
    pub fn is_empty(self) -> bool {
        self == Self::default()
    }
}

/// What travels as [`Bulk`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Large {
    /// A picture, as a PNG file.
    Image,
    /// Files and folders, packed by the `clipboard` crate.
    Files,
    /// The same, but what was dragged.
    Dragged,
}

/// A file or folder that is dragged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    name: String,
    folder: bool,
}

impl Item {
    /// Longest name in bytes, as on a disk.
    const MAX_NAME: usize = 255;

    /// The name must be an ordinary one, so that it stays in the folder where it is made.
    pub fn new(name: String, folder: bool) -> Result<Self, Error> {
        let ordinary = !matches!(name.as_str(), "" | "." | "..") && !name.contains(['/', '\0']);
        if ordinary && name.len() <= Self::MAX_NAME {
            Ok(Self { name, folder })
        } else {
            Err(Error::Malformed)
        }
    }

    /// Without any folder.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Whether it is a folder.
    pub fn is_folder(&self) -> bool {
        self.folder
    }
}

/// The clipboards of both Macs. Copying only tells the other side what there is. The contents travel when somebody pastes
/// them: text in a message of its own, everything else as [`Bulk`].
#[derive(Clone, PartialEq, Eq)]
pub enum Clipboard {
    /// There is something new to paste.
    Offer {
        /// Chosen by the sender.
        number: u64,
        /// Marked as private, usually by a password manager.
        private: bool,
        /// Not empty.
        contents: Contents,
    },
    /// Somebody pastes text.
    Fetch {
        /// From the offer.
        number: u64,
    },
    /// Answers [`Clipboard::Fetch`].
    Text {
        /// From the offer.
        number: u64,
        /// Empty if it cannot be pasted any more. Often a password, on its way from a password manager.
        text: Secret,
    },
    /// Somebody pastes something large. Ends the transfer before.
    Get {
        /// Chosen by whoever pastes, another one every time.
        transfer: u64,
        /// From the offer.
        number: u64,
        /// What of it.
        what: Large,
        /// How many bytes may come for now.
        credit: u64,
    },
    /// More bytes may come, because the ones before have been used.
    More {
        /// From [`Clipboard::Get`].
        transfer: u64,
        /// How many in all.
        credit: u64,
    },
    /// The rest is not needed any more.
    Stop {
        /// From [`Clipboard::Get`].
        transfer: u64,
    },
    /// Likewise, because the disk has no room for it.
    Full {
        /// From [`Clipboard::Get`].
        transfer: u64,
    },
    /// The user drags files: from the viewer's Mac over the window, or on the host.
    Drag {
        /// Chosen by the sender, for [`Clipboard::Get`].
        number: u64,
        /// At least 1, at most [`Contents::MAX_FILES`].
        items: Vec<Item>,
    },
    /// They have left the window, in either direction. Only from the viewer.
    DragEnd,
}

impl Clipboard {
    /// Longest text in bytes.
    pub const MAX_TEXT: usize = 4 << 20;

    /// What the other side understands of it, if it has this `version`.
    pub fn for_version(self, version: u16) -> Option<Self> {
        match self {
            Self::Offer {
                number,
                private,
                contents,
            } if version < WITH_FILES => contents.text.then_some(Self::Offer {
                number,
                private,
                contents: Contents::TEXT,
            }),
            Self::Drag { .. } | Self::DragEnd if version < WITH_DRAGS => None,
            Self::Full { transfer } if version < WITH_FULL => Some(Self::Stop { transfer }),
            other => Some(other),
        }
    }
}

/// Shows only the length, so that no log ever contains what somebody copied.
impl fmt::Debug for Clipboard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Offer {
                number,
                private,
                contents,
            } => write!(f, "Offer({number}, private: {private}, {contents:?})"),
            Self::Fetch { number } => write!(f, "Fetch({number})"),
            Self::Text { number, text } => {
                write!(f, "Text({number}, {} bytes)", text.expose().len())
            }
            Self::Get {
                transfer,
                number,
                what,
                credit,
            } => write!(f, "Get({transfer}, {number}, {what:?}, {credit})"),
            Self::More { transfer, credit } => write!(f, "More({transfer}, {credit})"),
            Self::Stop { transfer } => write!(f, "Stop({transfer})"),
            Self::Full { transfer } => write!(f, "Full({transfer})"),
            Self::Drag { number, items } => write!(f, "Drag({number}, {} files)", items.len()),
            Self::DragEnd => f.write_str("DragEnd"),
        }
    }
}

/// Large contents of a clipboard. They have a stream of their own, so that keys and pictures never wait behind them, and
/// come only as fast as whoever pastes asks for them.
#[derive(Clone, PartialEq, Eq)]
pub enum Bulk {
    /// The next bytes.
    Piece {
        /// From [`Clipboard::Get`].
        transfer: u64,
        /// At most [`Bulk::MAX_PIECE`].
        bytes: Bytes,
    },
    /// Nothing follows.
    Done {
        /// From [`Clipboard::Get`].
        transfer: u64,
        /// Otherwise something is missing.
        whole: bool,
    },
}

impl Bulk {
    /// Most bytes in a piece.
    pub const MAX_PIECE: usize = 64 << 10;
}

/// Shows only the length, as for the clipboard.
impl fmt::Debug for Bulk {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Piece { transfer, bytes } => {
                write!(f, "Piece({transfer}, {} bytes)", bytes.len())
            }
            Self::Done { transfer, whole } => write!(f, "Done({transfer}, whole: {whole})"),
        }
    }
}

/// From the viewer to the daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FromViewer {
    /// Before the hello, but only after the daemon has asked for a code. Daemons that never ask do not know this message.
    Code {
        /// Shows that the viewer knows the code, without saying it.
        proof: [u8; 32],
    },
    /// First, or right after [`Self::Code`].
    Hello {
        /// The viewer's [`VERSION`].
        version: u16,
        /// The screen it would like.
        size: Size,
    },
    /// The viewer shows this update and all before it.
    Shown {
        /// From [`Update`].
        sequence: u64,
        /// How many bytes per second arrive, or 0 if that is not known. Hosts before [`WITH_VIDEO`] only understand 0.
        speed: u64,
    },
    /// The viewer cannot show a [`Video`], so there should be none in this session. For the agent.
    NoVideo,
    /// For the agent.
    Input(Input),
    /// For the agent.
    Clipboard(Clipboard),
}

/// From the daemon to the viewer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToViewer {
    /// The picture starts now, all black.
    Welcome {
        /// The screen's real size.
        size: Size,
    },
    /// The picture changed.
    Update(Update),
    /// The next picture of a video.
    Video(Video),
    /// The mouse pointer looks like this from now on.
    Cursor(Cursor),
    /// The user has logged in, so the host's clipboard can be used from now on.
    ClipboardReady,
    /// From the agent.
    Clipboard(Clipboard),
    /// The session ends, with a reason to show.
    Goodbye {
        /// For people.
        reason: String,
    },
}

/// From the daemon to the agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToAgent {
    /// Always first. The session ends when the connection does.
    Start {
        /// The screen to create.
        size: Size,
        /// Lock first, and show nothing but the lock screen until the user has logged in.
        guarded: bool,
        /// Lock this many seconds after the session, unless another one starts.
        lock_after: u16,
        /// Who connects, for people, such as "alice@example.com on alices-macbook". Cut at 512 bytes.
        visitor: String,
    },
    /// The viewer's user has left. Lock now.
    Lock,
    /// The viewer shows this update.
    Shown {
        /// From [`Update`].
        sequence: u64,
        /// From [`FromViewer::Shown`].
        speed: u64,
    },
    /// From the viewer.
    NoVideo,
    /// From the viewer.
    Input(Input),
    /// From the viewer.
    Clipboard(Clipboard),
    /// From the viewer.
    Bulk(Bulk),
}

/// From the agent to the daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FromAgent {
    /// Answers [`ToAgent::Start`]. Updates follow.
    Started {
        /// The screen's real size.
        size: Size,
    },
    /// The viewer now sees everything: the user has logged in, or it is the login page.
    Open,
    /// The picture changed.
    Update(Update),
    /// The next picture of a video, only for a viewer that knows it.
    Video(Video),
    /// The mouse pointer looks like this from now on.
    Cursor(Cursor),
    /// For the viewer.
    ClipboardReady,
    /// For the viewer.
    Clipboard(Clipboard),
    /// For the viewer.
    Bulk(Bulk),
    /// The session cannot start or go on.
    Failed {
        /// For people.
        reason: String,
    },
    /// At the login page, the viewer's user has ended what they typed with Return or a click. It may be the password of
    /// whoever logs in next.
    Typed(Secret),
}

/// Text that may be a password. Never shown, and wiped from memory when it goes.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Secret(zeroize::Zeroizing<String>);

impl Secret {
    /// The most bytes of a line that was typed.
    pub const MAX: usize = 1024;

    /// Takes `text` over.
    pub fn new(text: String) -> Self {
        Self(zeroize::Zeroizing::new(text))
    }

    /// The text itself.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl From<zeroize::Zeroizing<String>> for Secret {
    fn from(text: zeroize::Zeroizing<String>) -> Self {
        Self(text)
    }
}

impl From<Secret> for zeroize::Zeroizing<String> {
    fn from(secret: Secret) -> Self {
        secret.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(..)")
    }
}

/// A message that can be sent in one direction.
pub trait Message: Sized {
    /// The most bytes that a message of this kind may have, or `None` if there is no such kind.
    fn limit(kind: u8) -> Option<usize>;

    /// Reads the contents of a message.
    fn decode(kind: u8, contents: Vec<u8>) -> Result<Self, Error>;

    /// The whole message with its header, in two parts: the second is shared with the message and not copied, and may be empty.
    fn parts(&self) -> (Vec<u8>, Bytes);

    /// The whole message with its header.
    fn encode(&self) -> Vec<u8> {
        let (mut bytes, body) = self.parts();
        bytes.extend_from_slice(&body);
        bytes
    }
}

/// Whether messages of this kind may hold a password, so that whoever sends one wipes the first of its [`Message::parts`], and
/// whoever passes it on wipes all of it.
pub fn is_secret(kind: u8) -> bool {
    [TYPED, CLIPBOARD_TEXT].contains(&kind)
}

/// Messages that never wait behind those of another lane. On the network each lane has a stream of its own; between the daemon
/// and the agent the first lane goes first. Within a lane everything stays in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lane {
    /// What the user does, and everything else that is small. The clipboard's offers are here, so that the host knows of new
    /// text before the keys that paste it.
    Main,
    /// Updates, and which of them are shown.
    Pictures,
    /// Text from a clipboard, up to 4 MB.
    Text,
    /// [`Bulk`].
    Bulk,
}

impl Lane {
    /// All of them, the most urgent first.
    pub const ALL: [Self; 4] = [Self::Main, Self::Pictures, Self::Text, Self::Bulk];

    /// Where messages of this kind belong.
    pub fn of(kind: u8) -> Self {
        match kind {
            UPDATE | SHOWN | VIDEO | NO_VIDEO => Self::Pictures,
            CLIPBOARD_TEXT => Self::Text,
            BULK_PIECE | BULK_DONE => Self::Bulk,
            _ => Self::Main,
        }
    }

    /// The first byte of its stream.
    pub fn number(self) -> u8 {
        self as u8
    }

    /// The lane whose stream starts with this.
    pub fn from_number(number: u8) -> Option<Self> {
        Self::ALL.into_iter().find(|lane| lane.number() == number)
    }
}

/// What the daemon can tell about a message that it passes on without opening it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Passed {
    /// So many bytes of text.
    Text(usize),
    /// So many bytes of something large.
    Piece(usize),
    /// Something large has ended.
    Done {
        /// Otherwise something is missing.
        whole: bool,
    },
}

impl Passed {
    /// `None` if there is nothing to tell.
    pub fn of(kind: u8, contents: &[u8]) -> Option<Self> {
        let rest = contents.len().checked_sub(8)?;
        match kind {
            CLIPBOARD_TEXT => Some(Self::Text(rest)),
            BULK_PIECE => Some(Self::Piece(rest)),
            BULK_DONE => Some(Self::Done {
                whole: contents.last() == Some(&1),
            }),
            _ => None,
        }
    }
}

/// Kind and length of the message that follows.
pub fn header<M: Message>(bytes: [u8; HEADER]) -> Result<(u8, usize), Error> {
    let [kind, length @ ..] = bytes;
    let limit = M::limit(kind).ok_or(Error::UnknownKind(kind))?;
    let length = usize::try_from(u32::from_le_bytes(length)).map_err(|_| Error::TooLong)?;
    if length > limit {
        return Err(Error::TooLong);
    }
    Ok((kind, length))
}

const HELLO: u8 = 1;
const SHOWN: u8 = 2;
const WELCOME: u8 = 3;
const UPDATE: u8 = 4;
const GOODBYE: u8 = 5;
const START: u8 = 6;
const STARTED: u8 = 7;
const KEY: u8 = 8;
const POINTER: u8 = 9;
const BUTTON: u8 = 10;
const SCROLL: u8 = 11;
const RELEASE: u8 = 12;
const LOCK: u8 = 13;
const OPEN: u8 = 14;
const CLIPBOARD_READY: u8 = 15;
const CLIPBOARD_OFFER: u8 = 16;
const CLIPBOARD_FETCH: u8 = 17;
const CLIPBOARD_TEXT: u8 = 18;
const CURSOR: u8 = 19;
const CLIPBOARD_GET: u8 = 20;
const CLIPBOARD_MORE: u8 = 21;
const CLIPBOARD_STOP: u8 = 22;
const BULK_PIECE: u8 = 23;
const BULK_DONE: u8 = 24;
const DRAG: u8 = 25;
const DRAG_END: u8 = 26;
const CODE: u8 = 27;
const TYPED: u8 = 28;
const VIDEO: u8 = 29;
const NO_VIDEO: u8 = 30;
const CLIPBOARD_FULL: u8 = 31;

const MAX_BUTTON: u8 = 31;

/// A body is never much longer than the uncompressed picture.
const MAX_UPDATE: usize = Size::MAX.width as usize * Size::MAX.height as usize * 4 * 17 / 16;

/// Writes one message.
struct Writer(Vec<u8>);

impl Writer {
    fn new(kind: u8) -> Self {
        Self(vec![kind, 0, 0, 0, 0])
    }

    /// With room for `length` bytes after the header from the start.
    fn sized(kind: u8, length: usize) -> Self {
        let mut bytes = Vec::with_capacity(HEADER + length);
        bytes.extend_from_slice(&[kind, 0, 0, 0, 0]);
        Self(bytes)
    }

    fn put(mut self, bytes: &[u8]) -> Self {
        self.0.extend_from_slice(bytes);
        self
    }

    fn size(mut self, size: Size) -> Self {
        size.encode(&mut self.0);
        self
    }

    fn text(self, text: &str) -> Self {
        let end = text.floor_char_boundary(MAX_TEXT);
        self.put(&text.as_bytes()[..end])
    }

    fn finish(self) -> (Vec<u8>, Bytes) {
        self.finish_with(&Bytes::new())
    }

    /// `body` belongs to the message too, but is not copied.
    fn finish_with(mut self, body: &Bytes) -> (Vec<u8>, Bytes) {
        // Our own messages are far below 4 GB; the reader's limit refuses anything too long.
        let length = u32::try_from(self.0.len() - HEADER + body.len()).unwrap_or(u32::MAX);
        self.0[1..HEADER].copy_from_slice(&length.to_le_bytes());
        (self.0, body.clone())
    }
}

/// Reads the contents of one message.
struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn take<const N: usize>(&mut self) -> Result<[u8; N], Error> {
        let (bytes, rest) = self.0.split_first_chunk().ok_or(Error::Malformed)?;
        self.0 = rest;
        Ok(*bytes)
    }

    fn bool(&mut self) -> Result<bool, Error> {
        match self.take()? {
            [0] => Ok(false),
            [1] => Ok(true),
            _ => Err(Error::Malformed),
        }
    }

    fn u16(&mut self) -> Result<u16, Error> {
        self.take().map(u16::from_le_bytes)
    }

    fn u64(&mut self) -> Result<u64, Error> {
        self.take().map(u64::from_le_bytes)
    }

    fn size(&mut self) -> Result<Size, Error> {
        Size::new(self.u16()?, self.u16()?)
    }

    /// Without a speed as before [`WITH_VIDEO`].
    fn shown(&mut self) -> Result<(u64, u64), Error> {
        let sequence = self.u64()?;
        if self.0.is_empty() {
            return Ok((sequence, 0));
        }
        match self.u64()? {
            0 => Err(Error::Malformed),
            speed => Ok((sequence, speed)),
        }
    }

    /// Nothing may be left over.
    fn finish<M>(self, message: M) -> Result<M, Error> {
        if self.0.is_empty() {
            Ok(message)
        } else {
            Err(Error::Malformed)
        }
    }
}

fn shown(sequence: u64, speed: u64) -> Writer {
    let writer = Writer::new(SHOWN).put(&sequence.to_le_bytes());
    if speed == 0 {
        return writer;
    }
    writer.put(&speed.to_le_bytes())
}

fn text(contents: Vec<u8>) -> Result<String, Error> {
    String::from_utf8(contents).map_err(|_| Error::Malformed)
}

/// Like [`text`], but wipes `contents` if it is no text either.
fn secret(contents: Vec<u8>) -> Result<Secret, Error> {
    String::from_utf8(contents).map(Secret::new).map_err(|e| {
        zeroize::Zeroizing::new(e.into_bytes());
        Error::Malformed
    })
}

impl Update {
    fn parts(&self) -> (Vec<u8>, Bytes) {
        Writer::new(UPDATE)
            .put(&self.sequence.to_le_bytes())
            .finish_with(&self.body)
    }

    fn decode(contents: Vec<u8>) -> Result<Self, Error> {
        let (sequence, body) = numbered(contents)?;
        Ok(Self { sequence, body })
    }
}

impl Video {
    fn parts(&self) -> (Vec<u8>, Bytes) {
        let mut writer = Writer::new(VIDEO).put(&self.sequence.to_le_bytes());
        for number in self.area {
            writer = writer.put(&number.to_le_bytes());
        }
        writer.finish_with(&self.body)
    }

    fn decode(contents: Vec<u8>) -> Result<Self, Error> {
        let (sequence, mut body) = numbered(contents)?;
        let mut reader = Reader(&body);
        let area = [reader.u16()?, reader.u16()?, reader.u16()?, reader.u16()?];
        body.advance(size_of_val(&area));
        Ok(Self {
            sequence,
            area,
            body,
        })
    }
}

/// A number, and what follows it, which is not copied.
fn numbered(contents: Vec<u8>) -> Result<(u64, Bytes), Error> {
    let number = Reader(&contents).u64()?;
    let mut rest = Bytes::from(contents);
    rest.advance(size_of::<u64>());
    Ok((number, rest))
}

impl Input {
    /// Whether this can be the end of a password: Return, Enter, or a click, such as on the arrow beside the field.
    pub fn submits(&self) -> bool {
        const RETURN: u16 = 36;
        const ENTER: u16 = 76;
        match self {
            Self::Key { code, down, .. } => *down && [RETURN, ENTER].contains(code),
            Self::Button { down, .. } => *down,
            _ => false,
        }
    }

    fn limit(kind: u8) -> Option<usize> {
        Some(match kind {
            KEY | POINTER => 4,
            BUTTON => 3,
            SCROLL => 6,
            RELEASE => 0,
            _ => return None,
        })
    }

    fn decode(kind: u8, contents: &[u8]) -> Result<Self, Error> {
        let mut reader = Reader(contents);
        let input = match kind {
            KEY => Self::Key {
                code: reader.u16()?,
                down: reader.bool()?,
                repeated: reader.bool()?,
            },
            POINTER => Self::Pointer {
                x: reader.u16()?,
                y: reader.u16()?,
            },
            BUTTON => {
                let [button] = reader.take()?;
                if button > MAX_BUTTON {
                    return Err(Error::Malformed);
                }
                Self::Button {
                    button,
                    down: reader.bool()?,
                    clicks: u8::from_le_bytes(reader.take()?),
                }
            }
            SCROLL => {
                let (x, y) = (reader.take()?, reader.take()?);
                let [phase, momentum] = reader.take()?;
                Self::Scroll {
                    x: i16::from_le_bytes(x),
                    y: i16::from_le_bytes(y),
                    phase,
                    momentum,
                }
            }
            RELEASE => Self::Release,
            _ => return Err(Error::UnknownKind(kind)),
        };
        reader.finish(input)
    }

    fn write(self) -> Writer {
        match self {
            Self::Key {
                code,
                down,
                repeated,
            } => Writer::new(KEY)
                .put(&code.to_le_bytes())
                .put(&[down.into(), repeated.into()]),
            Self::Pointer { x, y } => Writer::new(POINTER)
                .put(&x.to_le_bytes())
                .put(&y.to_le_bytes()),
            Self::Button {
                button,
                down,
                clicks,
            } => Writer::new(BUTTON).put(&[button, down.into(), clicks]),
            Self::Scroll {
                x,
                y,
                phase,
                momentum,
            } => Writer::new(SCROLL)
                .put(&x.to_le_bytes())
                .put(&y.to_le_bytes())
                .put(&[phase, momentum]),
            Self::Release => Writer::new(RELEASE),
        }
    }
}

impl Clipboard {
    fn limit(kind: u8) -> Option<usize> {
        Some(match kind {
            // Text alone has only 9, as before version 5.
            CLIPBOARD_OFFER => 13,
            CLIPBOARD_GET => 25,
            CLIPBOARD_MORE => 16,
            CLIPBOARD_STOP => 8,
            CLIPBOARD_FULL => 8,
            CLIPBOARD_FETCH => 8,
            CLIPBOARD_TEXT => 8 + Self::MAX_TEXT,
            DRAG => 8 + Contents::MAX_FILES as usize * (2 + Item::MAX_NAME),
            DRAG_END => 0,
            _ => return None,
        })
    }

    fn decode(kind: u8, mut contents: Vec<u8>) -> Result<Self, Error> {
        let mut reader = Reader(&contents);
        let message = match kind {
            CLIPBOARD_OFFER => Self::Offer {
                number: reader.u64()?,
                private: reader.bool()?,
                contents: if reader.0.is_empty() {
                    Contents::TEXT
                } else {
                    let contents = Contents {
                        text: reader.bool()?,
                        image: reader.bool()?,
                        files: reader.u16()?,
                    };
                    // There is only one way to say that there is text.
                    if contents.is_empty()
                        || contents == Contents::TEXT
                        || contents.files > Contents::MAX_FILES
                    {
                        return Err(Error::Malformed);
                    }
                    contents
                },
            },
            CLIPBOARD_GET => Self::Get {
                transfer: reader.u64()?,
                number: reader.u64()?,
                what: match reader.take()? {
                    [0] => Large::Image,
                    [1] => Large::Files,
                    [2] => Large::Dragged,
                    _ => return Err(Error::Malformed),
                },
                credit: reader.u64()?,
            },
            CLIPBOARD_MORE => Self::More {
                transfer: reader.u64()?,
                credit: reader.u64()?,
            },
            CLIPBOARD_STOP => Self::Stop {
                transfer: reader.u64()?,
            },
            CLIPBOARD_FULL => Self::Full {
                transfer: reader.u64()?,
            },
            CLIPBOARD_FETCH => Self::Fetch {
                number: reader.u64()?,
            },
            DRAG => {
                let number = reader.u64()?;
                let mut items = Vec::new();
                while items.is_empty() || !reader.0.is_empty() {
                    if items.len() == usize::from(Contents::MAX_FILES) {
                        return Err(Error::Malformed);
                    }
                    let folder = reader.bool()?;
                    let [length] = reader.take()?;
                    let (name, rest) = reader
                        .0
                        .split_at_checked(length.into())
                        .ok_or(Error::Malformed)?;
                    reader.0 = rest;
                    items.push(Item::new(text(name.to_vec())?, folder)?);
                }
                Self::Drag { number, items }
            }
            DRAG_END => Self::DragEnd,
            CLIPBOARD_TEXT => {
                let number = reader.u64()?;
                // Stays in the same place, which is wiped to its end.
                contents.drain(..8);
                let text = secret(contents)?;
                return Ok(Self::Text { number, text });
            }
            _ => return Err(Error::UnknownKind(kind)),
        };
        reader.finish(message)
    }

    fn write(&self) -> Writer {
        match self {
            Self::Offer {
                number,
                private,
                contents,
            } => {
                let writer = Writer::new(CLIPBOARD_OFFER)
                    .put(&number.to_le_bytes())
                    .put(&[(*private).into()]);
                if *contents == Contents::TEXT {
                    return writer;
                }
                writer
                    .put(&[contents.text.into(), contents.image.into()])
                    .put(&contents.files.to_le_bytes())
            }
            Self::Get {
                transfer,
                number,
                what,
                credit,
            } => Writer::new(CLIPBOARD_GET)
                .put(&transfer.to_le_bytes())
                .put(&number.to_le_bytes())
                .put(&[match what {
                    Large::Image => 0,
                    Large::Files => 1,
                    Large::Dragged => 2,
                }])
                .put(&credit.to_le_bytes()),
            Self::More { transfer, credit } => Writer::new(CLIPBOARD_MORE)
                .put(&transfer.to_le_bytes())
                .put(&credit.to_le_bytes()),
            Self::Stop { transfer } => Writer::new(CLIPBOARD_STOP).put(&transfer.to_le_bytes()),
            Self::Full { transfer } => Writer::new(CLIPBOARD_FULL).put(&transfer.to_le_bytes()),
            Self::Fetch { number } => Writer::new(CLIPBOARD_FETCH).put(&number.to_le_bytes()),
            Self::Drag { number, items } => {
                let writer = Writer::new(DRAG).put(&number.to_le_bytes());
                items.iter().fold(writer, |writer, item| {
                    // `Item::new` allows no more than 255.
                    writer
                        .put(&[item.folder.into(), item.name.len() as u8])
                        .put(item.name.as_bytes())
                })
            }
            Self::DragEnd => Writer::new(DRAG_END),
            // With room for all of it, so that the text is never moved and left behind.
            Self::Text { number, text } => {
                let text = text.expose().as_bytes();
                Writer::sized(CLIPBOARD_TEXT, 8 + text.len())
                    .put(&number.to_le_bytes())
                    .put(text)
            }
        }
    }
}

impl Message for Bulk {
    fn limit(kind: u8) -> Option<usize> {
        Some(match kind {
            BULK_PIECE => 8 + Self::MAX_PIECE,
            BULK_DONE => 9,
            _ => return None,
        })
    }

    fn decode(kind: u8, contents: Vec<u8>) -> Result<Self, Error> {
        match kind {
            BULK_PIECE => {
                let (transfer, bytes) = numbered(contents)?;
                Ok(Self::Piece { transfer, bytes })
            }
            BULK_DONE => {
                let mut reader = Reader(&contents);
                let transfer = reader.u64()?;
                let whole = reader.bool()?;
                reader.finish(Self::Done { transfer, whole })
            }
            _ => Err(Error::UnknownKind(kind)),
        }
    }

    fn parts(&self) -> (Vec<u8>, Bytes) {
        match self {
            Self::Piece { transfer, bytes } => Writer::new(BULK_PIECE)
                .put(&transfer.to_le_bytes())
                .finish_with(bytes),
            Self::Done { transfer, whole } => Writer::new(BULK_DONE)
                .put(&transfer.to_le_bytes())
                .put(&[(*whole).into()])
                .finish(),
        }
    }
}

impl Message for FromViewer {
    fn limit(kind: u8) -> Option<usize> {
        match kind {
            CODE => Some(32),
            HELLO => Some(6),
            SHOWN => Some(16),
            NO_VIDEO => Some(0),
            _ => Input::limit(kind).or_else(|| Clipboard::limit(kind)),
        }
    }

    fn decode(kind: u8, contents: Vec<u8>) -> Result<Self, Error> {
        let mut reader = Reader(&contents);
        let message = match kind {
            CODE => Self::Code {
                proof: reader.take()?,
            },
            HELLO => Self::Hello {
                version: reader.u16()?,
                size: reader.size()?,
            },
            SHOWN => {
                let (sequence, speed) = reader.shown()?;
                Self::Shown { sequence, speed }
            }
            NO_VIDEO => Self::NoVideo,
            _ if Clipboard::limit(kind).is_some() => {
                return Clipboard::decode(kind, contents).map(Self::Clipboard);
            }
            _ => return Input::decode(kind, &contents).map(Self::Input),
        };
        reader.finish(message)
    }

    fn parts(&self) -> (Vec<u8>, Bytes) {
        match self {
            Self::Code { proof } => Writer::new(CODE).put(proof),
            Self::Hello { version, size } => {
                Writer::new(HELLO).put(&version.to_le_bytes()).size(*size)
            }
            Self::Shown { sequence, speed } => shown(*sequence, *speed),
            Self::NoVideo => Writer::new(NO_VIDEO),
            Self::Input(input) => input.write(),
            Self::Clipboard(clipboard) => clipboard.write(),
        }
        .finish()
    }
}

/// What a viewer may say before it is let in: only [`FromViewer::Code`] and [`FromViewer::Hello`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct First(pub FromViewer);

impl Message for First {
    fn limit(kind: u8) -> Option<usize> {
        match kind {
            CODE | HELLO => FromViewer::limit(kind),
            _ => None,
        }
    }

    fn decode(kind: u8, contents: Vec<u8>) -> Result<Self, Error> {
        match kind {
            CODE | HELLO => FromViewer::decode(kind, contents).map(Self),
            _ => Err(Error::UnknownKind(kind)),
        }
    }

    fn parts(&self) -> (Vec<u8>, Bytes) {
        self.0.parts()
    }
}

impl Message for ToViewer {
    fn limit(kind: u8) -> Option<usize> {
        match kind {
            WELCOME => Some(4),
            UPDATE | VIDEO => Some(MAX_UPDATE),
            GOODBYE => Some(MAX_TEXT),
            CLIPBOARD_READY => Some(0),
            CURSOR => Some(8 + Cursor::MAX_BODY),
            _ => Clipboard::limit(kind),
        }
    }

    fn decode(kind: u8, contents: Vec<u8>) -> Result<Self, Error> {
        match kind {
            WELCOME => {
                let mut reader = Reader(&contents);
                let size = reader.size()?;
                reader.finish(Self::Welcome { size })
            }
            UPDATE => Update::decode(contents).map(Self::Update),
            VIDEO => Video::decode(contents).map(Self::Video),
            CURSOR => Cursor::decode(contents).map(Self::Cursor),
            GOODBYE => Ok(Self::Goodbye {
                reason: text(contents)?,
            }),
            CLIPBOARD_READY => Reader(&contents).finish(Self::ClipboardReady),
            _ => Clipboard::decode(kind, contents).map(Self::Clipboard),
        }
    }

    fn parts(&self) -> (Vec<u8>, Bytes) {
        match self {
            Self::Welcome { size } => Writer::new(WELCOME).size(*size).finish(),
            Self::Update(update) => update.parts(),
            Self::Video(video) => video.parts(),
            Self::Cursor(cursor) => cursor.parts(),
            Self::ClipboardReady => Writer::new(CLIPBOARD_READY).finish(),
            Self::Clipboard(clipboard) => clipboard.write().finish(),
            Self::Goodbye { reason } => Writer::new(GOODBYE).text(reason).finish(),
        }
    }
}

impl Message for ToAgent {
    fn limit(kind: u8) -> Option<usize> {
        match kind {
            START => Some(7 + MAX_TEXT),
            LOCK => Some(0),
            SHOWN => Some(16),
            NO_VIDEO => Some(0),
            _ => Input::limit(kind)
                .or_else(|| Clipboard::limit(kind))
                .or_else(|| Bulk::limit(kind)),
        }
    }

    fn decode(kind: u8, contents: Vec<u8>) -> Result<Self, Error> {
        let mut reader = Reader(&contents);
        let message = match kind {
            START => {
                let (size, guarded, lock_after) = (reader.size()?, reader.bool()?, reader.u16()?);
                // The rest.
                let visitor = std::str::from_utf8(reader.0).map_err(|_| Error::Malformed)?;
                reader.0 = &[];
                Self::Start {
                    size,
                    guarded,
                    lock_after,
                    visitor: visitor.to_owned(),
                }
            }
            LOCK => Self::Lock,
            SHOWN => {
                let (sequence, speed) = reader.shown()?;
                Self::Shown { sequence, speed }
            }
            NO_VIDEO => Self::NoVideo,
            _ if Clipboard::limit(kind).is_some() => {
                return Clipboard::decode(kind, contents).map(Self::Clipboard);
            }
            _ if Bulk::limit(kind).is_some() => {
                return Bulk::decode(kind, contents).map(Self::Bulk);
            }
            _ => return Input::decode(kind, &contents).map(Self::Input),
        };
        reader.finish(message)
    }

    fn parts(&self) -> (Vec<u8>, Bytes) {
        match self {
            Self::Start {
                size,
                guarded,
                lock_after,
                visitor,
            } => Writer::new(START)
                .size(*size)
                .put(&[(*guarded).into()])
                .put(&lock_after.to_le_bytes())
                .text(visitor),
            Self::Lock => Writer::new(LOCK),
            Self::Shown { sequence, speed } => shown(*sequence, *speed),
            Self::NoVideo => Writer::new(NO_VIDEO),
            Self::Input(input) => input.write(),
            Self::Clipboard(clipboard) => clipboard.write(),
            Self::Bulk(bulk) => return bulk.parts(),
        }
        .finish()
    }
}

impl Message for FromAgent {
    fn limit(kind: u8) -> Option<usize> {
        match kind {
            STARTED => Some(4),
            OPEN => Some(0),
            UPDATE | VIDEO => Some(MAX_UPDATE),
            GOODBYE => Some(MAX_TEXT),
            CLIPBOARD_READY => Some(0),
            CURSOR => Some(8 + Cursor::MAX_BODY),
            TYPED => Some(Secret::MAX),
            _ => Clipboard::limit(kind).or_else(|| Bulk::limit(kind)),
        }
    }

    fn decode(kind: u8, contents: Vec<u8>) -> Result<Self, Error> {
        match kind {
            TYPED => secret(contents).map(Self::Typed),
            STARTED => {
                let mut reader = Reader(&contents);
                let message = Self::Started {
                    size: reader.size()?,
                };
                reader.finish(message)
            }
            OPEN => Reader(&contents).finish(Self::Open),
            UPDATE => Update::decode(contents).map(Self::Update),
            VIDEO => Video::decode(contents).map(Self::Video),
            CURSOR => Cursor::decode(contents).map(Self::Cursor),
            GOODBYE => Ok(Self::Failed {
                reason: text(contents)?,
            }),
            CLIPBOARD_READY => Reader(&contents).finish(Self::ClipboardReady),
            _ if Bulk::limit(kind).is_some() => Bulk::decode(kind, contents).map(Self::Bulk),
            _ => Clipboard::decode(kind, contents).map(Self::Clipboard),
        }
    }

    fn parts(&self) -> (Vec<u8>, Bytes) {
        match self {
            Self::Started { size } => Writer::new(STARTED).size(*size).finish(),
            Self::Open => Writer::new(OPEN).finish(),
            Self::Update(update) => update.parts(),
            Self::Video(video) => video.parts(),
            Self::Cursor(cursor) => cursor.parts(),
            Self::ClipboardReady => Writer::new(CLIPBOARD_READY).finish(),
            Self::Clipboard(clipboard) => clipboard.write().finish(),
            Self::Bulk(bulk) => bulk.parts(),
            Self::Failed { reason } => Writer::new(GOODBYE).text(reason).finish(),
            // All of it, so that the password is never moved and left behind.
            Self::Typed(secret) => {
                let text = secret.expose();
                let end = text.floor_char_boundary(Secret::MAX);
                Writer::sized(TYPED, Secret::MAX)
                    .put(&text.as_bytes()[..end])
                    .finish()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_our_announcement_counts() {
        // Older viewers read exactly this.
        assert_eq!(announcement("0.1.0", 4500), "porthole/0.1.0 port/4500");
        let announced = "tailscale-rs (porthole/0.1.0 port/4500)";
        assert_eq!(announced_port(announced), Some(4500));
        for other in [
            "",
            "tailscale-rs (remote-desktop)",
            "tailscale-rs (porthole/0.1.0)",
            "porthole/0.1.0 port/99999",
            "port/4500",
        ] {
            assert_eq!(announced_port(other), None, "{other}");
        }
    }

    fn decode<M: Message>(bytes: &[u8]) -> Result<M, Error> {
        let (start, contents) = bytes.split_first_chunk().ok_or(Error::Malformed)?;
        let (kind, length) = header::<M>(*start)?;
        assert_eq!(length, contents.len());
        M::decode(kind, contents.to_vec())
    }

    #[track_caller]
    fn survives<M: Message + PartialEq + fmt::Debug>(message: M) {
        let bytes = message.encode();
        assert_eq!(decode::<M>(&bytes), Ok(message));
        // One byte more or less is never read as the same message.
        for length in [bytes.len() - 1, bytes.len() + 1] {
            let mut other = bytes.clone();
            other.resize(length, 0);
            let Some(contents) = length.checked_sub(HEADER) else {
                continue;
            };
            other[1..HEADER].copy_from_slice(&u32::try_from(contents).unwrap().to_le_bytes());
            let (start, contents) = other.split_first_chunk().unwrap();
            let read = header::<M>(*start).and_then(|(k, _)| M::decode(k, contents.to_vec()));
            assert_ne!(read.map(|m| m.encode()), Ok(bytes.clone()));
        }
    }

    fn size() -> Size {
        Size::new(2560, 1440).unwrap()
    }

    fn video() -> Video {
        Video {
            sequence: 8,
            area: [32, 64, 1280, 720],
            body: vec![1, 2, 3].into(),
        }
    }

    fn update() -> Update {
        Update {
            sequence: 7,
            body: vec![1, 2, 3].into(),
        }
    }

    #[test]
    fn every_lane_has_a_number_and_large_things_have_their_own() {
        for lane in Lane::ALL {
            assert_eq!(Lane::from_number(lane.number()), Some(lane));
        }
        assert_eq!(Lane::from_number(4), None);
        let lane = |message: FromAgent| Lane::of(message.encode()[0]);
        let text = Secret::new("a copied line".to_owned());
        let bytes = Bytes::from_static(b"piece");
        let (transfer, number) = (1, 1);
        let text = FromAgent::Clipboard(Clipboard::Text { number, text });
        let piece = FromAgent::Bulk(Bulk::Piece { transfer, bytes });
        assert_eq!(lane(FromAgent::Update(update())), Lane::Pictures);
        assert_eq!(lane(text), Lane::Text);
        assert_eq!(lane(piece), Lane::Bulk);
        assert_eq!(lane(FromAgent::ClipboardReady), Lane::Main);
        // Before the keys that paste it.
        let offer = FromViewer::Clipboard(offer(Contents::TEXT)).encode();
        let key = FromViewer::Input(Input::Release).encode();
        assert_eq!(Lane::of(offer[0]), Lane::Main);
        assert_eq!(Lane::of(key[0]), Lane::Main);
    }

    #[test]
    fn a_message_that_is_passed_on_tells_only_its_length() {
        let of = |message: ToAgent| {
            let bytes = message.encode();
            Passed::of(bytes[0], &bytes[HEADER..])
        };
        let text = Secret::new("a copied line".to_owned());
        let text = ToAgent::Clipboard(Clipboard::Text { number: 1, text });
        assert_eq!(of(text), Some(Passed::Text(13)));
        let (transfer, bytes) = (1, Bytes::from_static(b"piece"));
        let piece = ToAgent::Bulk(Bulk::Piece { transfer, bytes });
        assert_eq!(of(piece), Some(Passed::Piece(5)));
        for whole in [true, false] {
            let done = ToAgent::Bulk(Bulk::Done { transfer, whole });
            assert_eq!(of(done), Some(Passed::Done { whole }));
        }
        let shown = ToAgent::Shown {
            sequence: 1,
            speed: 2,
        };
        assert_eq!(of(shown), None);
        assert_eq!(Passed::of(CLIPBOARD_TEXT, &[1]), None);
    }

    #[test]
    fn every_message_survives_the_trip() {
        survives(FromViewer::Hello {
            version: VERSION,
            size: size(),
        });
        survives(FromViewer::Code { proof: [7; 32] });
        for speed in [0, 6_000_000] {
            survives(FromViewer::Shown { sequence: 9, speed });
        }
        survives(FromViewer::NoVideo);
        survives(ToAgent::NoVideo);
        // As hosts before that know it.
        let known = FromViewer::Shown {
            sequence: 9,
            speed: 0,
        };
        assert_eq!(known.encode().len(), HEADER + 8);
        let inputs = [
            Input::Key {
                code: 36,
                down: true,
                repeated: false,
            },
            Input::Pointer { x: 2559, y: 1 },
            Input::Button {
                button: 1,
                down: false,
                clicks: 2,
            },
            Input::Scroll {
                x: -3,
                y: i16::MIN,
                phase: 4,
                momentum: 0,
            },
            Input::Release,
        ];
        for input in inputs {
            survives(FromViewer::Input(input));
            survives(ToAgent::Input(input));
        }
        let clipboards = [
            offer(Contents::TEXT),
            offer(Contents {
                image: true,
                ..Contents::TEXT
            }),
            offer(Contents {
                files: Contents::MAX_FILES,
                ..Contents::default()
            }),
            Clipboard::Get {
                transfer: 1,
                number: 2,
                what: Large::Image,
                credit: 3,
            },
            Clipboard::Get {
                transfer: 1,
                number: 2,
                what: Large::Files,
                credit: u64::MAX,
            },
            Clipboard::More {
                transfer: 1,
                credit: 2,
            },
            Clipboard::Stop { transfer: 1 },
            Clipboard::Full { transfer: 1 },
            Clipboard::Drag {
                number: 7,
                items: vec![
                    Item::new("é".repeat(127), false).unwrap(),
                    Item::new("a folder".into(), true).unwrap(),
                ],
            },
            Clipboard::DragEnd,
            Clipboard::Fetch { number: u64::MAX },
            Clipboard::Text {
                number: 5,
                text: Secret::new("é\n".to_owned()),
            },
        ];
        for clipboard in clipboards {
            survives(FromViewer::Clipboard(clipboard.clone()));
            survives(ToAgent::Clipboard(clipboard.clone()));
            survives(FromAgent::Clipboard(clipboard.clone()));
            survives(ToViewer::Clipboard(clipboard));
        }
        let bulks = [
            Bulk::Piece {
                transfer: 1,
                bytes: vec![7; Bulk::MAX_PIECE].into(),
            },
            Bulk::Done {
                transfer: 1,
                whole: true,
            },
        ];
        for bulk in bulks {
            survives(ToAgent::Bulk(bulk.clone()));
            survives(FromAgent::Bulk(bulk.clone()));
            survives(bulk);
        }
        let cursor = Cursor {
            width: 56,
            height: 80,
            x: 55,
            y: 0,
            body: vec![1, 2, 3],
        };
        survives(FromAgent::Cursor(cursor.clone()));
        survives(ToViewer::Cursor(cursor));
        survives(FromAgent::ClipboardReady);
        survives(ToViewer::ClipboardReady);
        survives(ToViewer::Welcome { size: size() });
        survives(ToViewer::Update(update()));
        survives(ToViewer::Video(video()));
        survives(ToViewer::Goodbye {
            reason: "busy".into(),
        });
        for visitor in ["alice@example.com on alices-macbook", ""] {
            survives(ToAgent::Start {
                size: size(),
                guarded: true,
                lock_after: 30,
                visitor: visitor.into(),
            });
        }
        survives(ToAgent::Lock);
        for speed in [0, 6_000_000] {
            survives(ToAgent::Shown { sequence: 9, speed });
        }
        survives(FromAgent::Started { size: size() });
        survives(FromAgent::Open);
        survives(FromAgent::Update(update()));
        survives(FromAgent::Video(video()));
        survives(FromAgent::Failed {
            reason: "no permission".into(),
        });
        let typed = FromAgent::Typed(Secret::new("hunter2 ü".into()));
        assert!(
            !format!("{typed:?}").contains("hunter2"),
            "a password in the log"
        );
        survives(typed);
    }

    #[test]
    fn a_typed_line_is_secret_and_whole() {
        let longest = "ü".repeat(Secret::MAX / 2);
        let typed = FromAgent::Typed(Secret::new(longest));
        // Never moved while it is written.
        let bytes = typed.encode();
        assert_eq!(bytes.capacity(), HEADER + Secret::MAX);
        assert!(is_secret(bytes[0]));
        survives(typed);
        let text = Secret::new("a copied line".to_owned());
        let text = FromViewer::Clipboard(Clipboard::Text { number: 1, text }).encode();
        assert_eq!(text.capacity(), text.len());
        assert!(is_secret(text[0]));
        assert!(!is_secret(FromAgent::Open.encode()[0]));
        assert_eq!(
            FromAgent::decode(TYPED, vec![0xff, b'a']),
            Err(Error::Malformed)
        );
    }

    fn offer(contents: Contents) -> Clipboard {
        Clipboard::Offer {
            number: 5,
            private: true,
            contents,
        }
    }

    #[test]
    fn older_viewers_hear_only_of_text() {
        let before = Some(offer(Contents::TEXT));
        // As version 4 wrote it.
        let bytes = FromViewer::Clipboard(offer(Contents::TEXT)).encode();
        assert_eq!(bytes, [16, 9, 0, 0, 0, 5, 0, 0, 0, 0, 0, 0, 0, 1]);
        for (contents, expected) in [
            ((true, true, 0), before.clone()),
            ((true, false, 0), before),
            ((false, true, 0), None),
            ((false, false, 2), None),
        ] {
            let (text, image, files) = contents;
            let offer = offer(Contents { text, image, files });
            assert_eq!(offer.clone().for_version(4), expected);
            assert_eq!(offer.clone().for_version(WITH_FILES), Some(offer));
        }
    }

    #[test]
    fn older_versions_hear_only_that_it_stopped() {
        let full = Clipboard::Full { transfer: 7 };
        let stop = Clipboard::Stop { transfer: 7 };
        assert_eq!(full.clone().for_version(WITH_FULL - 1), Some(stop));
        assert_eq!(full.clone().for_version(WITH_FULL), Some(full));
    }

    #[test]
    fn refuses_impossible_offers() {
        let decode = |more: &[u8]| {
            let contents = [&[0; 9], more].concat();
            ToViewer::decode(CLIPBOARD_OFFER, contents).map(|_| ())
        };
        assert_eq!(decode(&[]), Ok(()));
        assert_eq!(decode(&[0, 0, 1, 0]), Ok(()));
        for bad in [[0, 0, 0, 0], [1, 0, 0, 0], [2, 0, 0, 0], [0, 0, 0xe9, 3]] {
            assert_eq!(decode(&bad), Err(Error::Malformed));
        }
    }

    #[test]
    fn refuses_impossible_drags() {
        for name in ["", ".", "..", "a/b", "/", "a\0"] {
            assert_eq!(Item::new(name.into(), false), Err(Error::Malformed));
        }
        assert_eq!(Item::new("x".repeat(256), false), Err(Error::Malformed));
        let decode = |more: &[u8]| {
            let contents = [&[0; 8], more].concat();
            ToAgent::decode(DRAG, contents).map(|_| ())
        };
        assert_eq!(decode(&[0, 1, b'a', 1, 1, b'b']), Ok(()));
        for bad in [&[][..], &[0], &[0, 2, b'a'], &[2, 1, b'a'], &[0, 1, b'/']] {
            assert_eq!(decode(bad), Err(Error::Malformed));
        }
        let many = |count: u16| decode(&[0, 1, b'a'].repeat(count.into()));
        assert_eq!(many(Contents::MAX_FILES), Ok(()));
        assert_eq!(many(Contents::MAX_FILES + 1), Err(Error::Malformed));
        let drag = || Clipboard::DragEnd;
        assert_eq!(drag().for_version(WITH_FILES), None);
        assert_eq!(drag().for_version(WITH_DRAGS), Some(drag()));
    }

    #[test]
    fn sizes_have_limits() {
        for (width, height) in [(0, 0), (638, 400), (641, 400), (5122, 2880), (5120, 2882)] {
            assert_eq!(Size::new(width, height), Err(Error::BadSize));
        }
        assert_eq!(Size::new(5120, 2880), Ok(Size::MAX));
    }

    #[test]
    fn refuses_long_unknown_and_misdirected_messages() {
        let claim = |kind, length: u32| {
            let [a, b, c, d] = length.to_le_bytes();
            [kind, a, b, c, d]
        };
        assert_eq!(header::<FromViewer>(claim(HELLO, 7)), Err(Error::TooLong));
        assert_eq!(
            header::<FromAgent>(claim(UPDATE, u32::MAX)),
            Err(Error::TooLong)
        );
        // A viewer cannot pretend to be an agent.
        assert_eq!(
            header::<FromViewer>(claim(UPDATE, 8)),
            Err(Error::UnknownKind(UPDATE))
        );
        // Nor unlock the host's clipboard.
        assert_eq!(
            header::<ToAgent>(claim(CLIPBOARD_READY, 0)),
            Err(Error::UnknownKind(CLIPBOARD_READY))
        );
    }

    #[test]
    fn logs_never_show_a_key_or_what_was_copied() {
        let text = Clipboard::Text {
            number: 5,
            text: Secret::new("secret".to_owned()),
        };
        assert_eq!(
            format!("{:?}", ToViewer::Clipboard(text)),
            "Clipboard(Text(5, 6 bytes))"
        );
        let key = Input::Key {
            code: 36,
            down: true,
            repeated: false,
        };
        assert_eq!(format!("{:?}", FromViewer::Input(key)), "Input(Key)");
    }

    #[test]
    fn refuses_impossible_pointers() {
        let decode = |numbers: [u16; 4]| {
            let contents = numbers.iter().flat_map(|n| n.to_le_bytes()).collect();
            ToViewer::decode(CURSOR, contents).map(|_| ())
        };
        assert_eq!(decode([512, 1, 511, 0]), Ok(()));
        for numbers in [[0, 1, 0, 0], [1, 0, 0, 0], [513, 1, 0, 0], [1, 513, 0, 0]] {
            assert_eq!(decode(numbers), Err(Error::Malformed));
        }
        for numbers in [[8, 8, 8, 0], [8, 8, 0, 8]] {
            assert_eq!(decode(numbers), Err(Error::Malformed));
        }
    }

    #[test]
    fn refuses_impossible_input() {
        assert_eq!(
            FromViewer::decode(KEY, vec![36, 0, 2, 0]),
            Err(Error::Malformed)
        );
        assert_eq!(
            FromViewer::decode(BUTTON, vec![32, 1, 1]),
            Err(Error::Malformed)
        );
    }

    #[test]
    fn a_long_visitor_is_cut_between_characters() {
        let start = ToAgent::Start {
            size: size(),
            guarded: false,
            lock_after: 30,
            visitor: "é".repeat(600),
        };
        let Ok(ToAgent::Start { visitor, .. }) = decode::<ToAgent>(&start.encode()) else {
            panic!("not a start");
        };
        assert!(!visitor.is_empty() && visitor.len() <= MAX_TEXT);
        assert!(visitor.chars().all(|c| c == 'é'));
    }

    #[test]
    fn long_text_is_cut_between_characters() {
        let reason = "é".repeat(MAX_TEXT);
        let bytes = ToViewer::Goodbye { reason }.encode();
        assert!(bytes.len() <= HEADER + MAX_TEXT);
        assert!(decode::<ToViewer>(&bytes).is_ok());
    }
}
