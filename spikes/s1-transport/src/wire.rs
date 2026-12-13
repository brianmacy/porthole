//! Test messages. The first byte says what the datagram is.

/// Largest datagram that fits Tailscale's 1280-byte MTU over IPv6.
pub const MAX_DATAGRAM: usize = 1232;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Message {
    /// The host sends it straight back.
    Echo { sequence: u64 },
    /// Asks the host who it thinks we are. It answers with text.
    WhoAmI,
    /// Asks the host to send numbered datagrams at a fixed rate.
    Blast(Blast),
    /// One of those datagrams.
    Data { sequence: u64 },
    /// The blast is over and this many were sent.
    Done { sent: u64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Blast {
    pub kbits: u32,
    pub millis: u32,
    pub datagram_bytes: u32,
}

impl Blast {
    /// Datagrams that should have been sent after `elapsed_ms`.
    pub fn due(&self, elapsed_ms: u64) -> u64 {
        let elapsed_ms = elapsed_ms.min(self.millis.into());
        elapsed_ms * u64::from(self.kbits) / (8 * u64::from(self.datagram_bytes))
    }
}

impl Message {
    pub fn encode(self) -> Vec<u8> {
        let (tag, body): (u8, Vec<u8>) = match self {
            Self::Echo { sequence } => (b'E', sequence.to_le_bytes().into()),
            Self::WhoAmI => (b'W', Vec::new()),
            Self::Blast(b) => (
                b'B',
                [b.kbits, b.millis, b.datagram_bytes]
                    .map(u32::to_le_bytes)
                    .concat(),
            ),
            Self::Data { sequence } => (b'D', sequence.to_le_bytes().into()),
            Self::Done { sent } => (b'F', sent.to_le_bytes().into()),
        };
        [&[tag], body.as_slice()].concat()
    }

    /// `None` for anything that is not one of ours. Padding after the fields is ignored.
    pub fn decode(datagram: &[u8]) -> Option<Self> {
        let (tag, body) = datagram.split_first()?;
        let long = || Some(u64::from_le_bytes(body.get(..8)?.try_into().ok()?));
        let int = |i: usize| Some(u32::from_le_bytes(body.get(i..i + 4)?.try_into().ok()?));
        Some(match tag {
            b'E' => Self::Echo { sequence: long()? },
            b'W' => Self::WhoAmI,
            b'B' => {
                let blast = Blast {
                    kbits: int(0)?,
                    millis: int(4)?,
                    datagram_bytes: int(8)?,
                };
                let size = usize::try_from(blast.datagram_bytes).ok()?;
                if !(9..=MAX_DATAGRAM).contains(&size) {
                    return None;
                }
                Self::Blast(blast)
            }
            b'D' => Self::Data { sequence: long()? },
            b'F' => Self::Done { sent: long()? },
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLAST: Blast = Blast {
        kbits: 50_000,
        millis: 2_000,
        datagram_bytes: 1200,
    };

    #[test]
    fn messages_survive_encoding_and_padding() {
        for message in [
            Message::Echo { sequence: 7 },
            Message::WhoAmI,
            Message::Blast(BLAST),
            Message::Data { sequence: u64::MAX },
            Message::Done { sent: 3 },
        ] {
            let mut bytes = message.encode();
            bytes.resize(MAX_DATAGRAM, 0);
            assert_eq!(Message::decode(&bytes), Some(message));
        }
    }

    #[test]
    fn rejects_unknown_short_and_oversized() {
        assert_eq!(Message::decode(b""), None);
        assert_eq!(Message::decode(b"Z12345678"), None);
        assert_eq!(Message::decode(b"E1234567"), None);
        for datagram_bytes in [0, 8, MAX_DATAGRAM as u32 + 1] {
            let blast = Message::Blast(Blast {
                datagram_bytes,
                ..BLAST
            });
            assert_eq!(Message::decode(&blast.encode()), None);
        }
    }

    #[test]
    fn blast_pace_matches_the_rate_and_stops() {
        assert_eq!(BLAST.due(0), 0);
        assert_eq!(BLAST.due(1_000), 5_208); // 50 Mbit/s in 1200-byte datagrams
        assert_eq!(BLAST.due(9_000), BLAST.due(2_000));
    }
}
