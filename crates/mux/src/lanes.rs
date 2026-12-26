//! Keeps keys and clicks from waiting behind text, pictures and files: each [`Lane`] has a queue, and on the network a stream of
//! its own. Messages are packed once, and from then on only passed along.

use std::{
    convert::Infallible,
    io::{self, IoSlice},
    mem,
    pin::Pin,
    sync::Arc,
    task::{self, Poll, ready},
};

use anyhow::{Context, Result, bail, ensure};
use bytes::{Buf, Bytes};
use proto::{Bulk, HEADER, Lane, Message, Passed, WITH_LANES};
use quinn::{Connection, RecvStream, SendStream, crypto::rustls::HandshakeData};
use rustix::net::sockopt;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf},
    net::UnixStream,
    sync::{
        OwnedSemaphorePermit, Semaphore,
        mpsc::{Receiver, UnboundedReceiver, UnboundedSender, unbounded_channel},
    },
};
use zeroize::Zeroizing;

use crate::{session::PROTOCOLS, window::Urgent};

/// How many bytes may wait in each lane: more than the largest picture, and far more than an honest other side asks for
/// at a time, even in many small pieces.
const ROOM: usize = 72 << 20;
/// Messages that leave together, if so many wait.
const TOGETHER: usize = 16;
/// Small messages arrive with one call of the kernel, large ones go around this buffer.
const BUFFER: usize = 8 << 10;
/// Between the daemon and the agent. macOS's 8 KB would take a call of the kernel for each 8 KB of a picture.
const SOCKET_BUFFER: usize = 1 << 20;

/// The version that the viewer has to say on this connection. An older host doesn't know the newest.
pub fn version(connection: &Connection) -> u16 {
    let agreed = connection
        .handshake_data()
        .and_then(|data| data.downcast::<HandshakeData>().ok())
        .and_then(|data| data.protocol);
    PROTOCOLS
        .iter()
        .find(|(.., name)| agreed.as_deref() == Some(name))
        .map_or(WITH_LANES - 1, |(_, newest, _)| *newest)
}

/// Whether both sides have a stream for each lane. Otherwise there is one for [`Bulk`] and one for the rest.
fn has_lanes(connection: &Connection) -> bool {
    version(connection) >= WITH_LANES
}

fn priority(lane: Lane) -> i32 {
    -i32::from(lane.number())
}

/// A message that is ready to be sent.
pub struct Packed {
    pub(crate) head: Bytes,
    /// Not copied from the message. May be empty.
    pub(crate) body: Bytes,
}

impl Packed {
    /// If it may be a password, it is wiped as soon as it was sent.
    pub fn new(message: &impl Message) -> Self {
        let (head, body) = message.parts();
        let head = bytes(Zeroizing::new(head));
        Self { head, body }
    }

    /// Never 0, because of the header.
    fn bytes(&self) -> usize {
        self.head.len() + self.body.len()
    }

    fn lane(&self) -> Lane {
        Lane::of(self.head[0])
    }

    /// For the log, if it was passed on.
    pub fn tell(&self) -> Option<Passed> {
        Passed::of(self.head[0], &self.head[HEADER..])
    }
}

/// A message, or the first part of it, without a copy. Wiped once nobody needs it any more, if it may hold a password.
fn bytes(mut message: Zeroizing<Vec<u8>>) -> Bytes {
    if message.first().is_some_and(|kind| proto::is_secret(*kind)) {
        Bytes::from_owner(message)
    } else {
        mem::take(&mut *message).into()
    }
}

/// What has arrived.
pub enum Arrived<M> {
    /// Something small.
    Message(M),
    /// Anything outside the main lane, checked only for its length. It looks the same in every direction.
    Unopened(Packed),
}

/// Like [`crate::read`], for passing on what is large.
pub async fn read_to_pass<M: Message>(from: &mut (impl AsyncRead + Unpin)) -> Result<Arrived<M>> {
    let mut start = [0; HEADER];
    from.read_exact(&mut start).await?;
    let (kind, length) = proto::header::<M>(start)?;
    if Lane::of(kind) == Lane::Main {
        return crate::contents(from, kind, length)
            .await
            .map(Arrived::Message);
    }
    // Filled where it is, and wiped here if reading fails or stops halfway, as in `contents`.
    let mut whole = Zeroizing::new(Vec::with_capacity(HEADER + length));
    whole.extend_from_slice(&start);
    crate::fill(from, &mut whole, length).await?;
    Ok(Arrived::Unopened(Packed {
        head: bytes(whole),
        body: Bytes::new(),
    }))
}

struct Waiting(Packed, OwnedSemaphorePermit);

/// Takes messages for the other side.
#[derive(Clone)]
pub struct Lanes {
    queues: [(UnboundedSender<Waiting>, Arc<Semaphore>); Lane::ALL.len()],
    /// Otherwise only [`Bulk`] is on its own.
    separate: bool,
}

/// One queue for each of [`Lane::ALL`].
pub type Queues = [Queue; Lane::ALL.len()];

impl Lanes {
    /// For what goes over `connection`.
    pub fn on(connection: &Connection) -> (Self, Queues) {
        let (lanes, mut queues) = Self::new(has_lanes(connection));
        let [main, ..] = &mut queues;
        main.urgent = Urgent::on(connection);
        (lanes, queues)
    }

    fn new(separate: bool) -> (Self, Queues) {
        let (senders, queues): (Vec<_>, Vec<_>) = Lane::ALL
            .iter()
            .map(|_| {
                let (send, from) = unbounded_channel();
                let load = Load::default();
                let queue = Queue {
                    from,
                    load,
                    urgent: None,
                };
                ((send, Arc::new(Semaphore::new(ROOM))), queue)
            })
            .unzip();
        let (Ok(senders), Ok(queues)) = (senders.try_into(), queues.try_into()) else {
            unreachable!("one for each lane");
        };
        let lanes = Self {
            queues: senders,
            separate,
        };
        (lanes, queues)
    }

    fn queue(&self, message: &Packed) -> &(UnboundedSender<Waiting>, Arc<Semaphore>) {
        let lane = match message.lane() {
            Lane::Bulk => Lane::Bulk,
            lane if self.separate => lane,
            _ => Lane::Main,
        };
        &self.queues[usize::from(lane.number())]
    }

    /// Waits while there is no room in its lane.
    pub async fn send(&self, message: Packed) -> Result<()> {
        let (queue, room) = self.queue(&message);
        let room = room.clone().acquire_many_owned(weight(&message)).await?;
        queue.send(Waiting(message, room))?;
        Ok(())
    }

    /// Never waits, because other lanes would then wait too. Fails if the other side asks for far more than it takes.
    pub fn push(&self, message: Packed) -> Result<()> {
        let (queue, room) = self.queue(&message);
        let room = room.clone().try_acquire_many_owned(weight(&message));
        let room = room.context("the other side asked for more than it takes")?;
        queue.send(Waiting(message, room))?;
        Ok(())
    }
}

/// What a message needs while it waits, also if it is very small.
fn weight(message: &Packed) -> u32 {
    u32::try_from(message.bytes() + size_of::<Waiting>()).unwrap_or(u32::MAX)
}

/// Messages that are being sent, or what is left of them.
#[derive(Default)]
struct Load {
    /// None is empty.
    parts: Vec<Bytes>,
    /// Where each message ends, in bytes from the first one on.
    ends: Vec<usize>,
    /// Given back when all have left.
    room: Vec<OwnedSemaphorePermit>,
}

impl Load {
    fn add(&mut self, message: Packed) {
        let before = self.ends.last().copied().unwrap_or_default();
        self.ends.push(before + message.bytes());
        let parts = [message.head, message.body];
        self.parts
            .extend(parts.into_iter().filter(|part| !part.is_empty()));
    }

    fn sent(&mut self, parts: usize) {
        self.parts.drain(..parts);
        if self.parts.is_empty() {
            self.ends.clear();
            self.room.clear();
        }
    }

    /// Keeps only the rest of a message that has begun to leave.
    fn drop_unbegun(&mut self) {
        let left: usize = self.parts.iter().map(Bytes::len).sum();
        let sent = self.ends.last().map_or(0, |all| all - left);
        // Nothing, if what was sent ends where a message does.
        let mut ends = [0].iter().chain(&self.ends);
        let mut keep = ends.find_map(|end| end.checked_sub(sent)).unwrap_or(0);
        self.parts.retain(|part| {
            let kept = keep > 0;
            keep = keep.saturating_sub(part.len());
            kept
        });
        self.sent(0);
    }
}

/// Messages of one lane that wait to be sent.
pub struct Queue {
    from: UnboundedReceiver<Waiting>,
    load: Load,
    /// For the main lane on a network.
    urgent: Option<Urgent>,
}

/// Loads `first`, and what waits behind it.
fn gather(first: Waiting, from: &mut UnboundedReceiver<Waiting>, load: &mut Load) {
    let mut next = Some(first);
    while let Some(Waiting(message, room)) = next {
        load.add(message);
        load.room.push(room);
        next = if load.room.len() < TOGETHER {
            from.try_recv().ok()
        } else {
            None
        };
    }
}

impl Queue {
    /// Sends everything until all [`Lanes`] are gone. If it is dropped before that, calling it again goes on exactly there.
    pub async fn send(&mut self, to: &mut SendStream) -> Result<()> {
        loop {
            while !self.load.parts.is_empty() {
                if let Some(urgent) = &self.urgent {
                    urgent.open();
                }
                let written = to.write_chunks(&mut self.load.parts).await?;
                self.load.sent(written.chunks);
            }
            let Some(first) = self.from.recv().await else {
                return Ok(());
            };
            gather(first, &mut self.from, &mut self.load);
        }
    }

    /// Sends everything on a stream of its own, which opens with the first message. Others decide when the session ends.
    async fn send_alone(&mut self, connection: &Connection, lane: Lane) -> Result<Infallible> {
        if let Some(first) = self.from.recv().await {
            gather(first, &mut self.from, &mut self.load);
            let mut to = open(connection, lane).await?;
            self.send(&mut to).await?;
        }
        std::future::pending().await
    }
}

/// Sends every lane but the main one, each on a stream of its own.
pub async fn send_others(connection: &Connection, queues: &mut [Queue]) -> Result<Infallible> {
    let [pictures, text, bulk] = queues else {
        bail!("three lanes beside the main one");
    };
    tokio::select! {
        result = pictures.send_alone(connection, Lane::Pictures) => result,
        result = text.send_alone(connection, Lane::Text) => result,
        result = bulk.send_alone(connection, Lane::Bulk) => result,
    }
}

async fn open(connection: &Connection, lane: Lane) -> Result<SendStream> {
    let mut to = connection.open_uni().await?;
    to.set_priority(priority(lane))?;
    if has_lanes(connection) {
        to.write_all(&[lane.number()]).await?;
    }
    Ok(to)
}

/// Sends large contents of the clipboard on a stream of their own, after everything else that wants to leave, and only as fast as
/// the network takes them.
pub async fn send_bulk(connection: &Connection, mut pieces: Receiver<Bulk>) -> Result<Infallible> {
    let mut next = pieces.recv().await;
    if next.is_some() {
        let mut to = open(connection, Lane::Bulk).await?;
        while let Some(bulk) = next {
            let Packed { head, body } = Packed::new(&bulk);
            to.write_all_chunks(&mut [head, body]).await?;
            next = pieces.recv().await;
        }
    }
    // Others decide when the session ends.
    std::future::pending().await
}

/// Waits for the other side's next stream, and says what comes on it. There is at most one for each lane but the main one.
pub async fn accept(connection: &Connection) -> Result<(Lane, RecvStream)> {
    let mut from = connection.accept_uni().await?;
    if !has_lanes(connection) {
        return Ok((Lane::Bulk, from));
    }
    let number = from.read_u8().await?;
    let lane = Lane::from_number(number).filter(|lane| *lane != Lane::Main);
    let lane = lane.with_context(|| format!("a stream for lane {number}"))?;
    Ok((lane, from))
}

/// Makes the kernel take a whole picture at once, on both ends of the daemon's socket.
pub fn widen(socket: &UnixStream) -> Result<()> {
    sockopt::set_socket_send_buffer_size(socket, SOCKET_BUFFER)?;
    Ok(sockopt::set_socket_recv_buffer_size(socket, SOCKET_BUFFER)?)
}

/// Writes messages to a socket, each with as few calls of the kernel as possible.
pub struct Socket<W> {
    to: W,
    load: Load,
}

impl<W: AsyncWrite + Unpin> Socket<W> {
    /// Nothing else may write to it.
    pub fn new(to: W) -> Self {
        let load = Load::default();
        Self { to, load }
    }

    /// Sends `message`. If this is dropped before the end, the next call sends the rest first, so that none is cut off.
    pub async fn write(&mut self, message: &impl Message) -> Result<()> {
        self.load.add(Packed::new(message));
        self.flush().await
    }

    async fn flush(&mut self) -> Result<()> {
        while !self.load.parts.is_empty() {
            let mut slices = [IoSlice::new(&[]); 2 * TOGETHER];
            let count = self.load.parts.len().min(slices.len());
            for (slice, part) in slices.iter_mut().zip(&self.load.parts) {
                *slice = IoSlice::new(part);
            }
            let mut written = self.to.write_vectored(&slices[..count]).await?;
            ensure!(written > 0, "the other side has closed the socket");
            let mut whole = 0;
            for part in &mut self.load.parts {
                let here = written.min(part.len());
                part.advance(here);
                written -= here;
                if !part.is_empty() {
                    break;
                }
                whole += 1;
            }
            self.load.sent(whole);
        }
        Ok(())
    }
}

/// Sends every lane over one socket, always the most urgent message that waits. One that has begun is not interrupted, but even
/// the longest text takes a socket only a millisecond or two.
pub struct Outbox<W> {
    socket: Socket<W>,
    queues: Queues,
}

impl<W: AsyncWrite + Unpin> Outbox<W> {
    /// And where to put the messages.
    pub fn new(socket: Socket<W>) -> (Lanes, Self) {
        let (lanes, queues) = Lanes::new(true);
        (lanes, Self { socket, queues })
    }

    /// Sends everything until all [`Lanes`] are gone. If it is dropped before that, calling it again goes on exactly there.
    pub async fn send(&mut self) -> Result<()> {
        loop {
            self.socket.flush().await?;
            let [main, pictures, text, bulk] = &mut self.queues;
            let load = &mut self.socket.load;
            tokio::select! {
                biased;
                Some(first) = main.from.recv() => gather(first, &mut main.from, load),
                Some(first) = pictures.from.recv() => gather(first, &mut pictures.from, load),
                Some(Waiting(message, room)) = text.from.recv() => {
                    load.add(message);
                    load.room.push(room);
                }
                Some(Waiting(message, room)) = bulk.from.recv() => {
                    load.add(message);
                    load.room.push(room);
                }
                else => return Ok(()),
            }
        }
    }

    /// Sends the rest of what has begun, and what waits in the main lane. The other lanes do not matter any more.
    pub async fn finish(mut self) -> Result<()> {
        self.socket.flush().await?;
        let [main, ..] = &mut self.queues;
        while let Ok(first) = main.from.try_recv() {
            gather(first, &mut main.from, &mut self.socket.load);
            self.socket.flush().await?;
        }
        Ok(())
    }

    /// Sends the rest of a message that has begun, and then `last`. Nothing else that waits is sent any more, and however much that
    /// is, `last` needs no room among it.
    pub async fn finish_with(mut self, last: &impl Message) -> Result<()> {
        self.socket.load.drop_unbegun();
        self.socket.write(last).await
    }
}

/// Reads a socket with fewer calls of the kernel. What was typed does not stay in its buffer.
pub struct Buffered<R> {
    from: R,
    buffer: Zeroizing<Vec<u8>>,
    /// What was read and not taken yet.
    start: usize,
    end: usize,
}

impl<R> Buffered<R> {
    /// Nothing else may read from it.
    pub fn new(from: R) -> Self {
        Self {
            from,
            buffer: Zeroizing::new(vec![0; BUFFER]),
            start: 0,
            end: 0,
        }
    }
}

impl<R: AsyncRead + Unpin> AsyncRead for Buffered<R> {
    fn poll_read(
        self: Pin<&mut Self>,
        context: &mut task::Context<'_>,
        to: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if this.start == this.end {
            if to.remaining() >= this.buffer.len() {
                return Pin::new(&mut this.from).poll_read(context, to);
            }
            let mut buffer = ReadBuf::new(&mut this.buffer);
            ready!(Pin::new(&mut this.from).poll_read(context, &mut buffer))?;
            (this.start, this.end) = (0, buffer.filled().len());
        }
        let taken = &mut this.buffer[this.start..this.end];
        let length = taken.len().min(to.remaining());
        let taken = &mut taken[..length];
        to.put_slice(taken);
        // It may be a password. The buffer is still used, so that the compiler cannot leave this out.
        taken.fill(0);
        this.start += length;
        Poll::Ready(Ok(()))
    }
}

#[cfg(test)]
mod tests {
    use proto::{Clipboard, FromAgent, FromViewer, Input, Secret, ToAgent, Update};
    use tokio::io::duplex;

    use super::*;

    fn key(code: u16) -> Packed {
        Packed::new(&FromViewer::Input(Input::Key {
            code,
            down: true,
            repeated: false,
        }))
    }

    fn text(length: usize) -> Packed {
        let text = Secret::new("x".repeat(length));
        Packed::new(&FromViewer::Clipboard(Clipboard::Text { number: 1, text }))
    }

    fn piece(length: usize) -> Packed {
        let bytes = vec![0; length].into();
        Packed::new(&Bulk::Piece { transfer: 1, bytes })
    }

    /// The kinds of the messages that arrive until the end.
    async fn kinds(mut from: impl AsyncRead + Unpin) -> Vec<&'static str> {
        let mut kinds = Vec::new();
        while let Ok(message) = crate::read::<ToAgent>(&mut from).await {
            kinds.push(match message {
                ToAgent::Input(_) => "key",
                ToAgent::Shown { .. } => "shown",
                ToAgent::Clipboard(_) => "text",
                ToAgent::Bulk(_) => "piece",
                _ => "other",
            });
        }
        kinds
    }

    #[tokio::test]
    async fn keys_overtake_everything_that_waits() {
        let (near, far) = duplex(1 << 20);
        let (lanes, mut outbox) = Outbox::new(Socket::new(near));
        lanes.push(piece(1000)).unwrap();
        lanes.push(text(1000)).unwrap();
        let shown = FromViewer::Shown {
            sequence: 1,
            speed: 0,
        };
        lanes.push(Packed::new(&shown)).unwrap();
        lanes.push(key(1)).unwrap();
        lanes.send(key(2)).await.unwrap();
        drop(lanes);
        outbox.send().await.unwrap();
        drop(outbox);
        let expected = ["key", "key", "shown", "text", "piece"];
        assert_eq!(kinds(far).await, expected);
    }

    /// Whatever stops it, the other side never gets half a message.
    #[tokio::test]
    async fn goes_on_where_it_was_stopped() {
        let (near, far) = duplex(100);
        let (lanes, mut outbox) = Outbox::new(Socket::new(near));
        lanes.push(text(10_000)).unwrap();
        lanes.push(piece(1000)).unwrap();
        let stopped = tokio::time::timeout(std::time::Duration::from_millis(10), outbox.send());
        assert!(stopped.await.is_err());
        lanes.push(key(1)).unwrap();
        drop(lanes);
        let (finished, kinds) = tokio::join!(outbox.finish(), kinds(far));
        finished.unwrap();
        assert_eq!(kinds, ["text", "key"]);
    }

    /// However much waits, in the main lane too, and wherever it was stopped.
    #[tokio::test]
    async fn the_last_message_needs_no_room_and_waits_for_nothing() {
        let length = key(1).bytes();
        // Nothing has begun, only a part of a message, exactly one, and a part of the second.
        for (taken, whole) in [(0, 0), (3, 1), (length, 1), (length + 3, 2)] {
            let (near, far) = duplex(taken.max(1));
            let (lanes, mut outbox) = Outbox::new(Socket::new(near));
            lanes.push(key(1)).unwrap();
            lanes.push(key(2)).unwrap();
            // Never sent, so it does not matter that no such key exists.
            let body = vec![0; ROOM - 1000].into();
            let large = Packed { body, ..key(3) };
            lanes.push(large).unwrap();
            while lanes.push(key(4)).is_ok() {}
            if taken > 0 {
                let sending = std::time::Duration::from_millis(10);
                let stopped = tokio::time::timeout(sending, outbox.send());
                assert!(stopped.await.is_err());
            }
            let last = outbox.finish_with(&ToAgent::Lock);
            let (finished, kinds) = tokio::join!(last, kinds(far));
            finished.unwrap();
            let expected = [vec!["key"; whole], vec!["other"]].concat();
            assert_eq!(kinds, expected, "after {taken} bytes");
        }
    }

    #[tokio::test]
    async fn a_lane_that_is_full_does_not_fill_the_others() {
        let (lanes, _queues) = Lanes::new(true);
        let large = piece(ROOM / 2);
        lanes.push(large).unwrap();
        assert!(lanes.push(piece(ROOM / 2)).is_err());
        lanes.push(key(1)).unwrap();
        lanes.push(text(1000)).unwrap();
        // There is always room for the largest picture.
        assert!(ToAgent::limit(0).is_none());
        let largest = proto::Size::MAX.width() * proto::Size::MAX.height() * 4 * 17 / 16;
        let body = vec![0; largest].into();
        let update = FromAgent::Update(Update { sequence: 1, body });
        lanes.push(Packed::new(&update)).unwrap();
    }

    #[tokio::test]
    async fn passes_large_things_on_unopened() {
        let body: Bytes = vec![7; 100_000].into();
        let update = FromAgent::Update(Update { sequence: 3, body });
        let typed = FromAgent::Typed(Secret::new("hunter2".to_owned()));
        let (near, far) = duplex(1 << 20);
        let mut near = Socket::new(near);
        near.write(&update).await.unwrap();
        near.write(&typed).await.unwrap();
        let mut far = Buffered::new(far);
        let Arrived::Unopened(message) = read_to_pass::<FromAgent>(&mut far).await.unwrap() else {
            panic!("opened");
        };
        assert!(message.head == update.encode());
        let Arrived::Message(message) = read_to_pass::<FromAgent>(&mut far).await.unwrap() else {
            panic!("a password is not passed on");
        };
        assert_eq!(message, typed);
        assert!(far.buffer.iter().all(|byte| *byte == 0), "not wiped");
    }
}
