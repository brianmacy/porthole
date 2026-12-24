//! What may be a password is wiped from memory, also when reading it stops halfway.

use std::{
    io,
    pin::{Pin, pin},
    task::{Context, Poll, Waker},
};

use anyhow::Result;
use mac_sys::heap::Watched;
use mux::{Arrived, Buffered, Outbox, Packed, Socket};
use proto::{Clipboard, FromAgent, FromViewer, HEADER, Message, Secret, ToAgent, ToViewer};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

const NEEDLE: &str = "correct horse battery staple";

#[global_allocator]
static HEAP: Watched = Watched::new(NEEDLE.as_bytes());

/// Gives what it has. After that it waits forever, or has come to its end.
struct Gives(&'static [u8], Poll<()>);

impl AsyncRead for Gives {
    fn poll_read(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.0.is_empty() {
            return self.1.map(Ok);
        }
        let n = self.0.len().min(buf.remaining());
        buf.put_slice(&self.0[..n]);
        self.0 = &self.0[n..];
        Poll::Ready(Ok(()))
    }
}

/// Takes the first bytes, and then no more.
struct Takes(usize);

impl AsyncWrite for Takes {
    fn poll_write(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        let n = self.0.min(bytes.len());
        self.0 -= n;
        if n == 0 {
            return Poll::Pending;
        }
        Poll::Ready(Ok(n))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

/// Polls `work` once, and drops it.
fn once<T>(work: impl Future<Output = T>) -> Poll<T> {
    pin!(work).poll(&mut Context::from_waker(Waker::noop()))
}

/// Something with the needle and more, in a block of its own.
fn secret() -> Secret {
    let mut line = String::with_capacity(Secret::MAX);
    line.push_str(NEEDLE);
    line.push_str(" and some more");
    Secret::new(line)
}

fn copied() -> Clipboard {
    let (number, text) = (1, secret());
    Clipboard::Text { number, text }
}

/// Reads `message` as a whole, one that is cut off, and one that stops while the rest is on its way.
fn is_wiped_after_reading(
    what: &str,
    message: &impl Message,
    read: impl AsyncFn(&mut Buffered<Gives>) -> Result<()>,
) {
    // Never freed, so that only what reading leaves behind counts.
    let message: &'static [u8] = message.encode().leak();
    let halfway = &message[..HEADER + 8 + NEEDLE.len() + 3];
    assert!(!HEAP.found());

    let mut cut = Buffered::new(Gives(halfway, Poll::Ready(())));
    assert!(matches!(once(read(&mut cut)), Poll::Ready(Err(_))));
    assert!(!HEAP.found(), "{what} that was cut off");

    let mut stalls = Buffered::new(Gives(halfway, Poll::Pending));
    assert!(once(read(&mut stalls)).is_pending());
    assert!(!HEAP.found(), "{what} whose reading was cancelled");

    let mut whole = Buffered::new(Gives(message, Poll::Pending));
    assert!(matches!(once(read(&mut whole)), Poll::Ready(Ok(()))));
    drop((cut, stalls, whole));
    assert!(!HEAP.found(), "{what} that was read");
}

async fn read<M: Message>(from: &mut Buffered<Gives>) -> Result<()> {
    mux::read::<M>(from).await.map(drop)
}

/// As the daemon does.
async fn pass<M: Message>(from: &mut Buffered<Gives>) -> Result<()> {
    let Arrived::Unopened(message) = mux::read_to_pass::<M>(from).await? else {
        panic!("opened");
    };
    let (lanes, mut outbox) = Outbox::new(Socket::new(Takes(usize::MAX)));
    lanes.push(message)?;
    drop(lanes);
    outbox.send().await
}

/// One test, because every test of a program shares its heap.
#[test]
fn what_may_be_a_password_is_wiped() {
    // The heap does notice.
    drop(NEEDLE.to_owned());
    assert!(HEAP.found());

    let typed = FromAgent::Typed(secret());
    is_wiped_after_reading("a line", &typed, read::<FromAgent>);
    let up = FromViewer::Clipboard(copied());
    is_wiped_after_reading("text for the host", &up, pass::<FromViewer>);
    let there = ToAgent::Clipboard(copied());
    is_wiped_after_reading("text at the agent", &there, read::<ToAgent>);
    let down = FromAgent::Clipboard(copied());
    is_wiped_after_reading("text for the viewer", &down, pass::<FromAgent>);
    let here = ToViewer::Clipboard(copied());
    is_wiped_after_reading("text at the viewer", &here, read::<ToViewer>);

    // Text that is no text after all.
    let mut broken = up.encode();
    *broken.last_mut().unwrap() = 0xff;
    let kind = broken[0];
    // The header is now part of the text.
    assert!(FromViewer::decode(kind, broken).is_err());
    assert!(!HEAP.found(), "broken text");

    // Sent, half sent when the session ends, and never sent.
    for taken in [usize::MAX, HEADER + 8 + NEEDLE.len(), 0] {
        let (lanes, mut outbox) = Outbox::new(Socket::new(Takes(taken)));
        for _ in 0..2 {
            lanes.push(Packed::new(&up)).unwrap();
        }
        let _ = once(outbox.send());
        let _ = once(outbox.finish_with(&ToAgent::Lock));
        drop(lanes);
        assert!(!HEAP.found(), "text of which {taken} bytes were sent");
    }
}
