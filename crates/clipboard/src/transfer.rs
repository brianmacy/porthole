//! Something large on its way between the clipboards, piece by piece, and only as fast as the receiving side uses it.

use std::{
    io::{self, Read, Write},
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, mpsc as blocking},
};

use bytes::Bytes;
use proto::Bulk;
use tokio::sync::mpsc::Sender;

/// Most bytes on their way. Enough for 20 MB/s over a connection that answers after 50 ms.
pub const WINDOW: u64 = 1 << 20;

/// How much the other side wants, for the thread that sends.
#[derive(Default)]
pub struct Credit {
    /// The bytes that may be sent in all, or `None` if the other side wants nothing any more.
    allowed: Mutex<Option<u64>>,
    changed: Condvar,
}

impl Credit {
    pub fn new(allowed: u64) -> Arc<Self> {
        Arc::new(Self {
            allowed: Mutex::new(Some(allowed)),
            changed: Condvar::new(),
        })
    }

    fn allowed(&self) -> MutexGuard<'_, Option<u64>> {
        // Every change is complete before anything can panic.
        self.allowed.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// It never shrinks, and does not come back after the end.
    pub fn raise(&self, to: u64) {
        let mut allowed = self.allowed();
        *allowed = allowed.map(|now| now.max(to));
        self.changed.notify_all();
    }

    pub fn stop(&self) {
        *self.allowed() = None;
        self.changed.notify_all();
    }

    pub fn is_stopped(&self) -> bool {
        self.allowed().is_none()
    }

    /// Waits until more than `sent` bytes may be sent, and returns how many more.
    fn wait(&self, sent: u64) -> io::Result<u64> {
        let waiting = |allowed: &mut Option<u64>| allowed.is_some_and(|all| all <= sent);
        let allowed = self.changed.wait_while(self.allowed(), waiting);
        let allowed = *allowed.unwrap_or_else(PoisonError::into_inner);
        allowed.map(|all| all - sent).ok_or_else(stopped)
    }
}

pub fn stopped() -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "the transfer was stopped")
}

/// Sends what is written to it.
pub struct Outgoing<P> {
    pub transfer: u64,
    pub credit: Arc<Credit>,
    pub peer: Sender<Bulk>,
    pub sent: u64,
    /// Learns how many bytes have been sent.
    pub progress: P,
}

impl<P: FnMut(u64)> Write for Outgoing<P> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.is_empty() {
            return Ok(0);
        }
        let allowed = self.credit.wait(self.sent)?;
        let length = bytes.len().min(Bulk::MAX_PIECE);
        let length = usize::try_from(allowed).map_or(length, |allowed| length.min(allowed));
        let piece = Bulk::Piece {
            transfer: self.transfer,
            bytes: Bytes::copy_from_slice(&bytes[..length]),
        };
        // Also waits while the network is slower than the other side.
        self.peer.blocking_send(piece).map_err(|_| stopped())?;
        self.sent += length as u64;
        (self.progress)(self.sent);
        Ok(length)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Where arriving pieces go. Holds at most what was asked for.
pub struct Pieces {
    pub send: blocking::Sender<Bulk>,
    /// The bytes that may still arrive.
    pub left: u64,
    /// The total that the other side was last told.
    pub credit: u64,
}

impl Pieces {
    /// Returns false if the other side does not keep to what was agreed, or nobody needs it any more.
    pub fn add(&mut self, bulk: Bulk) -> bool {
        if let Bulk::Piece { bytes, .. } = &bulk {
            let Some(left) = self.left.checked_sub(bytes.len() as u64) else {
                return false;
            };
            self.left = left;
        }
        self.send.send(bulk).is_ok()
    }
}

/// Reads what arrives.
pub struct Incoming<M> {
    pub pieces: blocking::Receiver<Bulk>,
    pub piece: Bytes,
    /// How much of the piece was read.
    pub read: usize,
    /// How much was read before the piece.
    pub before: u64,
    /// The total that the other side was last told.
    pub credit: u64,
    pub ended: bool,
    /// Learns how many bytes were read, and asks for more if it gets a new total.
    pub more: M,
}

impl<M: FnMut(u64, Option<u64>)> Read for Incoming<M> {
    fn read(&mut self, to: &mut [u8]) -> io::Result<usize> {
        while self.read == self.piece.len() {
            if self.ended {
                return Ok(0);
            }
            match self.pieces.recv().map_err(|_| stopped())? {
                Bulk::Piece { bytes, .. } => {
                    self.before += self.piece.len() as u64;
                    self.piece = bytes;
                    self.read = 0;
                    let wanted = self.before + WINDOW;
                    // Not for every piece.
                    let ask = wanted - self.credit >= WINDOW / 4;
                    if ask {
                        self.credit = wanted;
                    }
                    (self.more)(self.before, ask.then_some(wanted));
                }
                Bulk::Done { whole: true, .. } => self.ended = true,
                Bulk::Done { whole: false, .. } => {
                    return Err(io::Error::other("the other Mac could not send all of it"));
                }
            }
        }
        let length = to.len().min(self.piece.len() - self.read);
        to[..length].copy_from_slice(&self.piece[self.read..][..length]);
        self.read += length;
        Ok(length)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn piece(length: usize) -> Bulk {
        let bytes = vec![0; length].into();
        Bulk::Piece { transfer: 1, bytes }
    }

    #[test]
    fn no_more_than_agreed_can_arrive() {
        let (send, pieces) = blocking::channel();
        let (left, credit) = (10, 10);
        let mut arriving = Pieces { send, left, credit };
        assert!(arriving.add(piece(4)));
        assert!(arriving.add(piece(6)));
        assert!(!arriving.add(piece(1)));
        assert_eq!(pieces.try_iter().count(), 2);
    }

    #[test]
    fn credit_only_grows_and_ends_for_good() {
        let credit = Credit::new(10);
        assert_eq!(credit.wait(4).unwrap(), 6);
        credit.raise(5);
        assert_eq!(credit.wait(4).unwrap(), 6);
        credit.raise(20);
        assert_eq!(credit.wait(10).unwrap(), 10);
        credit.stop();
        credit.raise(30);
        assert!(credit.wait(10).is_err());
    }
}
