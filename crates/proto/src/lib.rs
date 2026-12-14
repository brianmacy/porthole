//! Messages between the viewer, the daemon and the agent.
//!
//! Every message is a kind (1 byte), a length (4 bytes, little-endian) and that many bytes. A reader checks the
//! length against the kind's limit before it reads on, so a hostile peer cannot make it store much.

use std::fmt;

/// The viewer must use this version, or at least [`OLDEST`].
pub const VERSION: u16 = 4;
/// Viewers that the host still understands, so that it can be updated first. They get no [`Cursor`].
pub const OLDEST: u16 = 3;

/// Bytes before the contents of every message.
pub const HEADER: usize = 5;

/// Longest text in a message. Longer text is cut off.
const MAX_TEXT: usize = 512;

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
    pub body: Vec<u8>,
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

    fn encode(&self) -> Vec<u8> {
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

/// Text on the clipboards of both Macs. Copying only tells the other side that there is text. The text itself travels when
/// somebody pastes it.
#[derive(Clone, PartialEq, Eq)]
pub enum Clipboard {
    /// There is new text to paste.
    Offer {
        /// Chosen by the sender.
        number: u64,
        /// Marked as private, usually by a password manager.
        private: bool,
    },
    /// Somebody pastes.
    Fetch {
        /// From the offer.
        number: u64,
    },
    /// Answers [`Clipboard::Fetch`].
    Text {
        /// From the offer.
        number: u64,
        /// Empty if it cannot be pasted any more.
        text: String,
    },
}

impl Clipboard {
    /// Longest text in bytes.
    pub const MAX_TEXT: usize = 4 << 20;
}

/// Shows only the length, so that no log ever contains what somebody copied.
impl fmt::Debug for Clipboard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Offer { number, private } => write!(f, "Offer({number}, private: {private})"),
            Self::Fetch { number } => write!(f, "Fetch({number})"),
            Self::Text { number, text } => write!(f, "Text({number}, {} bytes)", text.len()),
        }
    }
}

/// From the viewer to the daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FromViewer {
    /// Always first.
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
    },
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
    },
    /// The viewer's user has left. Lock now.
    Lock,
    /// The viewer shows this update.
    Shown {
        /// From [`Update`].
        sequence: u64,
    },
    /// From the viewer.
    Input(Input),
    /// From the viewer.
    Clipboard(Clipboard),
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
    /// The mouse pointer looks like this from now on.
    Cursor(Cursor),
    /// For the viewer.
    ClipboardReady,
    /// For the viewer.
    Clipboard(Clipboard),
    /// The session cannot start or go on.
    Failed {
        /// For people.
        reason: String,
    },
}

/// A message that can be sent in one direction.
pub trait Message: Sized {
    /// The most bytes that a message of this kind may have, or `None` if there is no such kind.
    fn limit(kind: u8) -> Option<usize>;

    /// Reads the contents of a message.
    fn decode(kind: u8, contents: Vec<u8>) -> Result<Self, Error>;

    /// The whole message with its header.
    fn encode(&self) -> Vec<u8>;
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

const MAX_BUTTON: u8 = 31;

/// A body is never much longer than the uncompressed picture.
const MAX_UPDATE: usize = Size::MAX.width as usize * Size::MAX.height as usize * 4 * 17 / 16;

/// Writes one message.
struct Writer(Vec<u8>);

impl Writer {
    fn new(kind: u8) -> Self {
        Self(vec![kind, 0, 0, 0, 0])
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

    fn finish(mut self) -> Vec<u8> {
        // Our own messages are far below 4 GB; the reader's limit refuses anything too long.
        let length = u32::try_from(self.0.len() - HEADER).unwrap_or(u32::MAX);
        self.0[1..HEADER].copy_from_slice(&length.to_le_bytes());
        self.0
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

    /// Nothing may be left over.
    fn finish<M>(self, message: M) -> Result<M, Error> {
        if self.0.is_empty() {
            Ok(message)
        } else {
            Err(Error::Malformed)
        }
    }
}

fn text(contents: Vec<u8>) -> Result<String, Error> {
    String::from_utf8(contents).map_err(|_| Error::Malformed)
}

impl Update {
    fn encode(&self) -> Vec<u8> {
        let writer = Writer::new(UPDATE).put(&self.sequence.to_le_bytes());
        writer.put(&self.body).finish()
    }

    fn decode(mut contents: Vec<u8>) -> Result<Self, Error> {
        let sequence = Reader(&contents).u64()?;
        contents.drain(..8);
        Ok(Self {
            sequence,
            body: contents,
        })
    }
}

impl Input {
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
            CLIPBOARD_OFFER => 9,
            CLIPBOARD_FETCH => 8,
            CLIPBOARD_TEXT => 8 + Self::MAX_TEXT,
            _ => return None,
        })
    }

    fn decode(kind: u8, mut contents: Vec<u8>) -> Result<Self, Error> {
        let mut reader = Reader(&contents);
        let message = match kind {
            CLIPBOARD_OFFER => Self::Offer {
                number: reader.u64()?,
                private: reader.bool()?,
            },
            CLIPBOARD_FETCH => Self::Fetch {
                number: reader.u64()?,
            },
            CLIPBOARD_TEXT => {
                let number = reader.u64()?;
                contents.drain(..8);
                let text = text(contents)?;
                return Ok(Self::Text { number, text });
            }
            _ => return Err(Error::UnknownKind(kind)),
        };
        reader.finish(message)
    }

    fn write(&self) -> Writer {
        match self {
            Self::Offer { number, private } => Writer::new(CLIPBOARD_OFFER)
                .put(&number.to_le_bytes())
                .put(&[u8::from(*private)]),
            Self::Fetch { number } => Writer::new(CLIPBOARD_FETCH).put(&number.to_le_bytes()),
            Self::Text { number, text } => Writer::new(CLIPBOARD_TEXT)
                .put(&number.to_le_bytes())
                .put(text.as_bytes()),
        }
    }
}

impl Message for FromViewer {
    fn limit(kind: u8) -> Option<usize> {
        match kind {
            HELLO => Some(6),
            SHOWN => Some(8),
            _ => Input::limit(kind).or_else(|| Clipboard::limit(kind)),
        }
    }

    fn decode(kind: u8, contents: Vec<u8>) -> Result<Self, Error> {
        let mut reader = Reader(&contents);
        let message = match kind {
            HELLO => Self::Hello {
                version: reader.u16()?,
                size: reader.size()?,
            },
            SHOWN => Self::Shown {
                sequence: reader.u64()?,
            },
            _ if Clipboard::limit(kind).is_some() => {
                return Clipboard::decode(kind, contents).map(Self::Clipboard);
            }
            _ => return Input::decode(kind, &contents).map(Self::Input),
        };
        reader.finish(message)
    }

    fn encode(&self) -> Vec<u8> {
        match self {
            Self::Hello { version, size } => {
                Writer::new(HELLO).put(&version.to_le_bytes()).size(*size)
            }
            Self::Shown { sequence } => Writer::new(SHOWN).put(&sequence.to_le_bytes()),
            Self::Input(input) => input.write(),
            Self::Clipboard(clipboard) => clipboard.write(),
        }
        .finish()
    }
}

impl Message for ToViewer {
    fn limit(kind: u8) -> Option<usize> {
        match kind {
            WELCOME => Some(4),
            UPDATE => Some(MAX_UPDATE),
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
            CURSOR => Cursor::decode(contents).map(Self::Cursor),
            GOODBYE => Ok(Self::Goodbye {
                reason: text(contents)?,
            }),
            CLIPBOARD_READY => Reader(&contents).finish(Self::ClipboardReady),
            _ => Clipboard::decode(kind, contents).map(Self::Clipboard),
        }
    }

    fn encode(&self) -> Vec<u8> {
        match self {
            Self::Welcome { size } => Writer::new(WELCOME).size(*size).finish(),
            Self::Update(update) => update.encode(),
            Self::Cursor(cursor) => cursor.encode(),
            Self::ClipboardReady => Writer::new(CLIPBOARD_READY).finish(),
            Self::Clipboard(clipboard) => clipboard.write().finish(),
            Self::Goodbye { reason } => Writer::new(GOODBYE).text(reason).finish(),
        }
    }
}

impl Message for ToAgent {
    fn limit(kind: u8) -> Option<usize> {
        match kind {
            START => Some(7),
            LOCK => Some(0),
            SHOWN => Some(8),
            _ => Input::limit(kind).or_else(|| Clipboard::limit(kind)),
        }
    }

    fn decode(kind: u8, contents: Vec<u8>) -> Result<Self, Error> {
        let mut reader = Reader(&contents);
        let message = match kind {
            START => Self::Start {
                size: reader.size()?,
                guarded: reader.bool()?,
                lock_after: reader.u16()?,
            },
            LOCK => Self::Lock,
            SHOWN => Self::Shown {
                sequence: reader.u64()?,
            },
            _ if Clipboard::limit(kind).is_some() => {
                return Clipboard::decode(kind, contents).map(Self::Clipboard);
            }
            _ => return Input::decode(kind, &contents).map(Self::Input),
        };
        reader.finish(message)
    }

    fn encode(&self) -> Vec<u8> {
        match self {
            Self::Start {
                size,
                guarded,
                lock_after,
            } => Writer::new(START)
                .size(*size)
                .put(&[(*guarded).into()])
                .put(&lock_after.to_le_bytes()),
            Self::Lock => Writer::new(LOCK),
            Self::Shown { sequence } => Writer::new(SHOWN).put(&sequence.to_le_bytes()),
            Self::Input(input) => input.write(),
            Self::Clipboard(clipboard) => clipboard.write(),
        }
        .finish()
    }
}

impl Message for FromAgent {
    fn limit(kind: u8) -> Option<usize> {
        match kind {
            STARTED => Some(4),
            OPEN => Some(0),
            UPDATE => Some(MAX_UPDATE),
            GOODBYE => Some(MAX_TEXT),
            CLIPBOARD_READY => Some(0),
            CURSOR => Some(8 + Cursor::MAX_BODY),
            _ => Clipboard::limit(kind),
        }
    }

    fn decode(kind: u8, contents: Vec<u8>) -> Result<Self, Error> {
        match kind {
            STARTED => {
                let mut reader = Reader(&contents);
                let message = Self::Started {
                    size: reader.size()?,
                };
                reader.finish(message)
            }
            OPEN => Reader(&contents).finish(Self::Open),
            UPDATE => Update::decode(contents).map(Self::Update),
            CURSOR => Cursor::decode(contents).map(Self::Cursor),
            GOODBYE => Ok(Self::Failed {
                reason: text(contents)?,
            }),
            CLIPBOARD_READY => Reader(&contents).finish(Self::ClipboardReady),
            _ => Clipboard::decode(kind, contents).map(Self::Clipboard),
        }
    }

    fn encode(&self) -> Vec<u8> {
        match self {
            Self::Started { size } => Writer::new(STARTED).size(*size).finish(),
            Self::Open => Writer::new(OPEN).finish(),
            Self::Update(update) => update.encode(),
            Self::Cursor(cursor) => cursor.encode(),
            Self::ClipboardReady => Writer::new(CLIPBOARD_READY).finish(),
            Self::Clipboard(clipboard) => clipboard.write().finish(),
            Self::Failed { reason } => Writer::new(GOODBYE).text(reason).finish(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    fn update() -> Update {
        Update {
            sequence: 7,
            body: vec![1, 2, 3],
        }
    }

    #[test]
    fn every_message_survives_the_trip() {
        survives(FromViewer::Hello {
            version: VERSION,
            size: size(),
        });
        survives(FromViewer::Shown { sequence: 9 });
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
            Clipboard::Offer {
                number: 5,
                private: true,
            },
            Clipboard::Fetch { number: u64::MAX },
            Clipboard::Text {
                number: 5,
                text: "é\n".into(),
            },
        ];
        for clipboard in clipboards {
            survives(FromViewer::Clipboard(clipboard.clone()));
            survives(ToAgent::Clipboard(clipboard.clone()));
            survives(FromAgent::Clipboard(clipboard.clone()));
            survives(ToViewer::Clipboard(clipboard));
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
        survives(ToViewer::Goodbye {
            reason: "busy".into(),
        });
        survives(ToAgent::Start {
            size: size(),
            guarded: true,
            lock_after: 30,
        });
        survives(ToAgent::Lock);
        survives(ToAgent::Shown { sequence: 9 });
        survives(FromAgent::Started { size: size() });
        survives(FromAgent::Open);
        survives(FromAgent::Update(update()));
        survives(FromAgent::Failed {
            reason: "no permission".into(),
        });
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
            text: "secret".into(),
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
    fn long_text_is_cut_between_characters() {
        let reason = "é".repeat(MAX_TEXT);
        let bytes = ToViewer::Goodbye { reason }.encode();
        assert!(bytes.len() <= HEADER + MAX_TEXT);
        assert!(decode::<ToViewer>(&bytes).is_ok());
    }
}
