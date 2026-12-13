//! Messages between the viewer, the daemon and the agent.
//!
//! Every message is a kind (1 byte), a length (4 bytes, little-endian) and that many bytes. A reader checks the
//! length against the kind's limit before it reads on, so a hostile peer cannot make it store much.

use std::fmt;

/// Both sides must use the same version.
pub const VERSION: u16 = 1;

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
    },
    /// The viewer shows this update.
    Shown {
        /// From [`Update`].
        sequence: u64,
        /// How many bytes the connection can have on the way.
        window: u32,
    },
}

/// From the agent to the daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FromAgent {
    /// Answers [`ToAgent::Start`]. Updates follow.
    Started {
        /// The screen's real size.
        size: Size,
    },
    /// The picture changed.
    Update(Update),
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

    fn u16(&mut self) -> Result<u16, Error> {
        self.take().map(u16::from_le_bytes)
    }

    fn u32(&mut self) -> Result<u32, Error> {
        self.take().map(u32::from_le_bytes)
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

impl Message for FromViewer {
    fn limit(kind: u8) -> Option<usize> {
        match kind {
            HELLO => Some(6),
            SHOWN => Some(8),
            _ => None,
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
            _ => return Err(Error::UnknownKind(kind)),
        };
        reader.finish(message)
    }

    fn encode(&self) -> Vec<u8> {
        match self {
            Self::Hello { version, size } => {
                Writer::new(HELLO).put(&version.to_le_bytes()).size(*size)
            }
            Self::Shown { sequence } => Writer::new(SHOWN).put(&sequence.to_le_bytes()),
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
            _ => None,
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
            GOODBYE => Ok(Self::Goodbye {
                reason: text(contents)?,
            }),
            _ => Err(Error::UnknownKind(kind)),
        }
    }

    fn encode(&self) -> Vec<u8> {
        match self {
            Self::Welcome { size } => Writer::new(WELCOME).size(*size).finish(),
            Self::Update(update) => update.encode(),
            Self::Goodbye { reason } => Writer::new(GOODBYE).text(reason).finish(),
        }
    }
}

impl Message for ToAgent {
    fn limit(kind: u8) -> Option<usize> {
        match kind {
            START => Some(4),
            SHOWN => Some(12),
            _ => None,
        }
    }

    fn decode(kind: u8, contents: Vec<u8>) -> Result<Self, Error> {
        let mut reader = Reader(&contents);
        let message = match kind {
            START => Self::Start {
                size: reader.size()?,
            },
            SHOWN => Self::Shown {
                sequence: reader.u64()?,
                window: reader.u32()?,
            },
            _ => return Err(Error::UnknownKind(kind)),
        };
        reader.finish(message)
    }

    fn encode(&self) -> Vec<u8> {
        match self {
            Self::Start { size } => Writer::new(START).size(*size),
            Self::Shown { sequence, window } => Writer::new(SHOWN)
                .put(&sequence.to_le_bytes())
                .put(&window.to_le_bytes()),
        }
        .finish()
    }
}

impl Message for FromAgent {
    fn limit(kind: u8) -> Option<usize> {
        match kind {
            STARTED => Some(4),
            UPDATE => Some(MAX_UPDATE),
            GOODBYE => Some(MAX_TEXT),
            _ => None,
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
            UPDATE => Update::decode(contents).map(Self::Update),
            GOODBYE => Ok(Self::Failed {
                reason: text(contents)?,
            }),
            _ => Err(Error::UnknownKind(kind)),
        }
    }

    fn encode(&self) -> Vec<u8> {
        match self {
            Self::Started { size } => Writer::new(STARTED).size(*size).finish(),
            Self::Update(update) => update.encode(),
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
        survives(ToViewer::Welcome { size: size() });
        survives(ToViewer::Update(update()));
        survives(ToViewer::Goodbye {
            reason: "busy".into(),
        });
        survives(ToAgent::Start { size: size() });
        survives(ToAgent::Shown {
            sequence: 9,
            window: 100_000,
        });
        survives(FromAgent::Started { size: size() });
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
    }

    #[test]
    fn long_text_is_cut_between_characters() {
        let reason = "é".repeat(MAX_TEXT);
        let bytes = ToViewer::Goodbye { reason }.encode();
        assert!(bytes.len() <= HEADER + MAX_TEXT);
        assert!(decode::<ToViewer>(&bytes).is_ok());
    }
}
