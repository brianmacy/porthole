//! Something large on its way between the clipboards, piece by piece, and only as fast as the receiving side uses it.

use std::{
    collections::VecDeque,
    io::{self, BufRead, Read, Write},
    mem,
    os::fd::AsFd,
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, mpsc as blocking},
    time::Instant,
};

use bytes::Bytes;
use proto::Bulk;
use rustix::{buffer::spare_capacity, io::retry_on_intr};
use tokio::sync::mpsc::Sender;

/// Bytes that may be on their way before the connection's speed is known. 10 Mbit/s need 50 ms for them.
pub const FIRST: u64 = 64 << 10;
/// Always allowed.
const LEAST: f64 = (16 << 10) as f64;
/// Most bytes on their way, about as many as QUIC lets through on one stream. Enough for 13 MB/s over a connection that answers
/// after 100 ms.
const MOST: f64 = (5 << 18) as f64;
/// Seconds of data that may wait in the network, in front of the next key press.
const QUEUE: f64 = 0.03;
/// How much more than exactly fills the connection may be on its way, besides [`QUEUE`].
const FILL: f64 = 1.25;
/// The same at first, until the connection is full: until so many speeds in a row were not much higher than the ones before.
const SEARCH: f64 = 3.0;
const FASTER: f64 = 1.25;
const TRIES: u32 = 3;
/// Forget after this many seconds how fast the connection can answer.
const MEMORY: f64 = 10.0;
/// So many of the last speeds count, because one alone may be too low.
const SPEEDS: usize = 5;
/// Seconds over which a speed is measured, or longer if the connection takes longer to answer.
const ROUND: f64 = 0.05;

/// Decides how much the other side may send: as much as the connection needs to stay busy, and little that waits in it, because no
/// priority can overtake that. It measures how long it takes until something comes that was only allowed by an answer, and how
/// much comes in such a time.
///
/// All times are in seconds on the same clock.
pub struct Pace {
    /// The total that the other side was last told.
    credit: u64,
    /// When it was told that, and the total before it, until something comes that is beyond that.
    asked: VecDeque<(f64, u64)>,
    /// When nothing was on its way. Only then does an answer show the real delay.
    alone: f64,
    /// With their times.
    delays: VecDeque<(f64, f64)>,
    /// In bytes per second.
    speeds: VecDeque<f64>,
    /// When the speed was last measured, and what had arrived until then. Begins when the first of it is here.
    round: Option<(f64, u64)>,
    /// How many more speeds that are not higher it takes until the connection counts as full.
    tries: u32,
}

impl Pace {
    /// The other side has been asked for [`FIRST`] bytes.
    pub fn new(now: f64) -> Self {
        Self {
            credit: FIRST,
            asked: [(now, 0)].into(),
            alone: now,
            delays: VecDeque::new(),
            speeds: VecDeque::new(),
            round: None,
            tries: TRIES,
        }
    }

    /// The shortest one lately, or 0 if it is not known.
    fn delay(&self) -> f64 {
        let delays = self.delays.iter().map(|(_, delay)| *delay);
        delays.reduce(f64::min).unwrap_or(0.0)
    }

    /// So many bytes have arrived in all.
    pub fn arrived(&mut self, all: u64, now: f64) {
        let is_old = |(at, _): &mut (f64, f64)| now - *at > MEMORY;
        while let Some((at, _)) = self.asked.pop_front_if(|(_, before)| *before < all) {
            while self.delays.pop_front_if(is_old).is_some() {}
            self.delays.push_back((now, now - at));
        }
        let (since, before) = *self.round.get_or_insert((now, all));
        let passed = now - since;
        if passed >= self.delay().max(ROUND) {
            let speed = (all - before) as f64 / passed;
            if self.tries > 0 {
                let grows = speed > self.speed() * FASTER;
                self.tries = if grows { TRIES } else { self.tries - 1 };
            }
            if self.speeds.len() == SPEEDS {
                self.speeds.pop_front();
            }
            self.speeds.push_back(speed);
            self.round = Some((now, all));
        }
    }

    /// The highest one lately, or 0 if it is not known.
    fn speed(&self) -> f64 {
        self.speeds.iter().copied().fold(0.0, f64::max)
    }

    fn window(&self) -> u64 {
        if self.speeds.is_empty() {
            return FIRST;
        }
        let fill = if self.tries > 0 { SEARCH } else { FILL };
        (self.speed() * (self.delay() * fill + QUEUE)).clamp(LEAST, MOST) as u64
    }

    /// `used` bytes have been used in all. Returns the new total to tell the other side, if it is time for that.
    pub fn ask(&mut self, used: u64, now: f64) -> Option<u64> {
        let mut window = self.window();
        let is_time = now - self.alone > MEMORY;
        if used == self.credit {
            self.alone = now;
            if is_time {
                // All of it at once would wait in the network. The rest follows when the first of it is here.
                window = window.div_ceil(2);
            }
        } else if is_time {
            // Once in a while everything has to arrive first.
            return None;
        }
        let wanted = used + window;
        // Not for every piece.
        if wanted < self.credit + window / 4 {
            return None;
        }
        self.asked.push_back((now, self.credit));
        self.credit = wanted;
        Some(wanted)
    }
}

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

/// Sends what is written to it, in pieces as large as possible. The last one goes with `flush`.
pub struct Outgoing<P> {
    transfer: u64,
    credit: Arc<Credit>,
    peer: Sender<Bulk>,
    /// The next piece. It has room for [`Bulk::MAX_PIECE`] bytes, or none before its first byte.
    piece: Vec<u8>,
    sent: u64,
    /// Learns how many bytes have been sent.
    progress: P,
}

impl<P: FnMut(u64)> Outgoing<P> {
    pub fn new(transfer: u64, credit: Arc<Credit>, peer: Sender<Bulk>, progress: P) -> Self {
        let (piece, sent) = (Vec::new(), 0);
        Self {
            transfer,
            credit,
            peer,
            piece,
            sent,
            progress,
        }
    }

    /// Makes room for at least one more byte.
    fn make_room(&mut self) -> io::Result<()> {
        if self.piece.len() >= Bulk::MAX_PIECE {
            self.flush()?;
        }
        if self.piece.capacity() == 0 {
            self.piece = Vec::with_capacity(Bulk::MAX_PIECE);
        }
        Ok(())
    }

    /// Reads at most `most` bytes, straight into the piece that is sent. Returns them, or nothing at the end of `from`.
    pub fn read_from(&mut self, from: impl AsFd, most: u64) -> io::Result<&[u8]> {
        self.make_room()?;
        let before = self.piece.len();
        retry_on_intr(|| rustix::io::read(&from, spare_capacity(&mut self.piece)))?;
        // There was room for more than was wanted.
        let most = usize::try_from(most).unwrap_or(usize::MAX);
        self.piece.truncate(before.saturating_add(most));
        Ok(&self.piece[before..])
    }
}

impl<P: FnMut(u64)> Write for Outgoing<P> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.make_room()?;
        let length = bytes.len().min(Bulk::MAX_PIECE - self.piece.len());
        self.piece.extend_from_slice(&bytes[..length]);
        Ok(length)
    }

    fn flush(&mut self) -> io::Result<()> {
        let mut left = Bytes::from(mem::take(&mut self.piece));
        while !left.is_empty() {
            let allowed = self.credit.wait(self.sent)?;
            let length = usize::try_from(allowed).map_or(left.len(), |it| it.min(left.len()));
            let piece = Bulk::Piece {
                transfer: self.transfer,
                bytes: left.split_to(length),
            };
            // Also waits while the network is slower than the other side.
            self.peer.blocking_send(piece).map_err(|_| stopped())?;
            self.sent += length as u64;
            (self.progress)(self.sent);
        }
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
    /// The other side has said that this was all.
    pub ended: bool,
}

impl Pieces {
    /// Returns false if the other side does not keep to what was agreed, or nobody needs it any more.
    pub fn add(&mut self, bulk: Bulk) -> bool {
        if self.ended {
            return false;
        }
        match &bulk {
            // Those would count nothing, and nobody sends them.
            Bulk::Piece { bytes, .. } if bytes.is_empty() => return false,
            Bulk::Piece { bytes, .. } => {
                let Some(left) = self.left.checked_sub(bytes.len() as u64) else {
                    return false;
                };
                self.left = left;
            }
            Bulk::Done { .. } => self.ended = true,
        }
        self.send.send(bulk).is_ok()
    }
}

/// Reads what arrives.
pub struct Incoming<M> {
    pieces: blocking::Receiver<Bulk>,
    piece: Bytes,
    /// How much of the piece was read.
    read: usize,
    /// How much was read before the piece.
    before: u64,
    started: Instant,
    pace: Pace,
    ended: bool,
    /// Learns how many bytes were read, and asks for more if it gets a new total.
    more: M,
}

impl<M: FnMut(u64, Option<u64>)> Incoming<M> {
    /// The other side has just been asked for [`FIRST`] bytes.
    pub fn new(pieces: blocking::Receiver<Bulk>, more: M) -> Self {
        Self {
            pieces,
            piece: Bytes::new(),
            read: 0,
            before: 0,
            started: Instant::now(),
            pace: Pace::new(0.0),
            ended: false,
            more,
        }
    }

    fn now(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }
}

impl<M: FnMut(u64, Option<u64>)> Read for Incoming<M> {
    fn read(&mut self, to: &mut [u8]) -> io::Result<usize> {
        let length = self.fill_buf()?.read(to)?;
        self.consume(length);
        Ok(length)
    }
}

/// So that a piece can be used where it is.
impl<M: FnMut(u64, Option<u64>)> BufRead for Incoming<M> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        while self.read == self.piece.len() {
            if self.ended {
                return Ok(&[]);
            }
            if self.read > 0 {
                // Before waiting for the next piece, which may only come because of this.
                self.before += self.read as u64;
                (self.piece, self.read) = (Bytes::new(), 0);
                let credit = self.pace.ask(self.before, self.now());
                (self.more)(self.before, credit);
            }
            match self.pieces.recv().map_err(|_| stopped())? {
                Bulk::Piece { bytes, .. } => {
                    self.piece = bytes;
                    let all = self.before + self.piece.len() as u64;
                    self.pace.arrived(all, self.now());
                }
                Bulk::Done { whole: true, .. } => self.ended = true,
                Bulk::Done { whole: false, .. } => {
                    return Err(io::Error::other("the other Mac could not send all of it"));
                }
            }
        }
        Ok(&self.piece[self.read..])
    }

    fn consume(&mut self, length: usize) {
        self.read += length;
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
    fn pieces_are_full_and_sent_without_a_copy() {
        const PIECE: usize = Bulk::MAX_PIECE;
        let path = std::env::temp_dir().join(format!("transfer-pieces-{}", std::process::id()));
        let contents: Vec<u8> = (0..3 * PIECE).map(|at| (at % 251) as u8).collect();
        std::fs::write(&path, &contents).unwrap();
        let file = std::fs::File::open(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        // The first two pieces are allowed, and a part of the third.
        let credit = Credit::new(2 * PIECE as u64 + 100);
        let (peer, mut sent) = tokio::sync::mpsc::channel(10);
        let mut to = Outgoing::new(1, credit.clone(), peer, |_| {});
        to.write_all(b"header").unwrap();
        let mut left = 2 * PIECE + 200;
        let mut place: *const u8 = std::ptr::null();
        while left > 0 {
            let read = to.read_from(&file, left as u64).unwrap();
            assert!(!read.is_empty());
            place = if place.is_null() {
                read.as_ptr()
            } else {
                place
            };
            left -= read.len();
        }
        credit.raise(u64::MAX);
        to.flush().unwrap();
        let mut pieces = Vec::new();
        while let Ok(Bulk::Piece { bytes, .. }) = sent.try_recv() {
            pieces.push(bytes);
        }
        assert_eq!(place, pieces[0][6..].as_ptr());
        let lengths: Vec<_> = pieces.iter().map(Bytes::len).collect();
        assert_eq!(lengths, [PIECE, PIECE, 206]);
        assert_eq!(pieces.concat()[..6], *b"header");
        assert_eq!(pieces.concat()[6..], contents[..2 * PIECE + 200]);
        // Its end is no error here.
        let mut to = Outgoing::new(2, Credit::new(u64::MAX), to.peer, |_| {});
        while !to.read_from(&file, u64::MAX).unwrap().is_empty() {}
    }

    #[test]
    fn a_piece_can_be_used_where_it_is() {
        let (send, pieces) = blocking::channel();
        let bytes = Bytes::from(vec![7; 10]);
        let place = bytes.as_ptr();
        send.send(Bulk::Piece { transfer: 1, bytes }).unwrap();
        let mut from = Incoming::new(pieces, |_, _| {});
        from.read_exact(&mut [0; 4]).unwrap();
        let rest = from.fill_buf().unwrap();
        assert_eq!((rest.len(), rest.as_ptr()), (6, place.wrapping_add(4)));
    }

    #[test]
    fn no_more_than_agreed_can_arrive() {
        let (send, pieces) = blocking::channel();
        let (left, credit) = (10, 10);
        let ended = false;
        let mut arriving = Pieces {
            send,
            left,
            credit,
            ended,
        };
        assert!(arriving.add(piece(4)));
        assert!(!arriving.add(piece(0)));
        assert!(arriving.add(piece(6)));
        assert!(!arriving.add(piece(1)));
        let done = Bulk::Done {
            transfer: 1,
            whole: true,
        };
        assert!(arriving.add(done.clone()));
        assert!(!arriving.add(done));
        assert_eq!(pieces.try_iter().count(), 3);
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

    /// A simulated connection, where a [`Pace`] decides how much is on its way.
    struct Link {
        pace: Pace,
        now: f64,
        /// When everything has left that was sent.
        free: f64,
        sent: u64,
        allowed: u64,
        used: u64,
        /// Answers and pieces, with the times when they arrive.
        answers: VecDeque<(f64, u64)>,
        pieces: VecDeque<(f64, u64)>,
    }

    impl Link {
        fn new(delay: f64) -> Self {
            Self {
                pace: Pace::new(0.0),
                now: 0.0,
                free: 0.0,
                sent: 0,
                allowed: 0,
                used: 0,
                answers: [(delay / 2.0, FIRST)].into(),
                pieces: VecDeque::new(),
            }
        }

        /// Goes on until `until` with so many bytes per second and an answer after `delay`. Returns the share of the speed that was
        /// used, and the longest that something waited in the network.
        fn run(&mut self, speed: f64, delay: f64, until: f64) -> (f64, f64) {
            let (started, before, mut longest) = (self.now, self.used, 0.0_f64);
            while self.now < until {
                let now = self.now;
                while let Some((_, credit)) = self.answers.pop_front_if(|(at, _)| *at <= now) {
                    self.allowed = credit;
                }
                while self.sent < self.allowed {
                    let piece = (8 << 10).min(self.allowed - self.sent);
                    self.sent += piece;
                    longest = longest.max(self.free - now);
                    self.free = now.max(self.free) + piece as f64 / speed;
                    self.pieces.push_back((self.free + delay / 2.0, piece));
                }
                while let Some((_, piece)) = self.pieces.pop_front_if(|(at, _)| *at <= now) {
                    self.used += piece;
                    self.pace.arrived(self.used, now);
                    if let Some(credit) = self.pace.ask(self.used, now) {
                        self.answers.push_back((now + delay / 2.0, credit));
                    }
                }
                self.now += 0.0005;
            }
            let used = (self.used - before) as f64 / (until - started) / speed;
            println!("{speed} bytes/s, {delay} s: {used:.3} used, {longest:.3} s waited");
            (used, longest)
        }
    }

    #[test]
    fn it_fills_every_connection_but_nothing_waits_long() {
        for (megabits, delay) in [
            (4.0, 0.02),
            (10.0, 0.02),
            (50.0, 0.02),
            (80.0, 0.1),
            (900.0, 0.003),
        ] {
            let mut link = Link::new(delay);
            let speed = megabits * 1e6 / 8.0;
            let (used, _) = link.run(speed, delay, 2.0);
            assert!(used > 0.5, "{megabits} Mbit/s, {delay} s, at first");
            let (used, longest) = link.run(speed, delay, 40.0);
            assert!(used > 0.9, "{megabits} Mbit/s, {delay} s");
            assert!(longest < 0.1, "{megabits} Mbit/s, {delay} s");
        }
    }

    #[test]
    fn it_follows_a_connection_that_changes() {
        let mut link = Link::new(0.01);
        let (fast, slow) = (100e6 / 8.0, 10e6 / 8.0);
        link.run(fast, 0.01, 5.0);
        // Slower, and it answers later. It needs a while to be sure of that.
        link.run(slow, 0.08, 20.0);
        let (used, longest) = link.run(slow, 0.08, 40.0);
        assert!(used > 0.9 && longest < 0.1);
        link.run(fast, 0.01, 42.0);
        let (used, longest) = link.run(fast, 0.01, 60.0);
        assert!(used > 0.9 && longest < 0.1);
    }

    #[test]
    fn it_asks_for_more_before_it_waits_for_it() {
        let (send, pieces) = blocking::channel();
        let (ask, asked) = blocking::channel();
        let mut from = Incoming::new(pieces, move |_, credit| {
            if let Some(credit) = credit {
                ask.send(credit).unwrap();
            }
        });
        let other = std::thread::spawn(move || {
            send.send(piece(FIRST as usize)).unwrap();
            // Whoever sends has used up what was allowed.
            let more = asked.recv_timeout(std::time::Duration::from_secs(5));
            assert!(more.unwrap() > FIRST);
            let (transfer, whole) = (1, true);
            send.send(Bulk::Done { transfer, whole }).unwrap();
        });
        let mut all = Vec::new();
        from.read_to_end(&mut all).unwrap();
        assert_eq!(all.len() as u64, FIRST);
        other.join().unwrap();
    }
}
