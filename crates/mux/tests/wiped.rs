//! What may be a password is wiped from memory, also when reading it stops halfway.

use std::{
    io,
    pin::{Pin, pin},
    task::{Context, Poll, Waker},
};

use mac_sys::heap::Watched;
use proto::{FromAgent, HEADER, Message, Secret};
use tokio::io::{AsyncRead, ReadBuf};

const NEEDLE: &[u8] = b"correct horse battery staple";

#[global_allocator]
static HEAP: Watched = Watched::new(NEEDLE);

/// Gives what it has, and then waits forever.
struct Stalls(&'static [u8]);

impl AsyncRead for Stalls {
    fn poll_read(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.0.is_empty() {
            return Poll::Pending;
        }
        let n = self.0.len().min(buf.remaining());
        buf.put_slice(&self.0[..n]);
        self.0 = &self.0[n..];
        Poll::Ready(Ok(()))
    }
}

/// Polls `read` once, and drops it.
fn read_once(from: &mut (impl AsyncRead + Unpin)) -> Poll<anyhow::Result<FromAgent>> {
    let read = pin!(mux::read::<FromAgent>(from));
    read.poll(&mut Context::from_waker(Waker::noop()))
}

#[test]
fn a_line_read_halfway_is_wiped() {
    let mut line = String::with_capacity(Secret::MAX);
    line.push_str(std::str::from_utf8(NEEDLE).unwrap());
    line.push_str(" and some more");
    // Never freed, so that only what reading leaves behind counts.
    let message: &'static [u8] = FromAgent::Typed(Secret::new(line)).encode().leak();
    let halfway = &message[..HEADER + NEEDLE.len() + 3];
    assert!(!HEAP.found());

    // The heap does notice.
    drop(NEEDLE.to_vec());
    assert!(HEAP.found());

    // Cut off.
    let mut cut = halfway;
    assert!(matches!(read_once(&mut cut), Poll::Ready(Err(_))));
    assert!(!HEAP.found(), "a line that was cut off was not wiped");

    // Cancelled while it waits for the rest.
    let mut stalls = Stalls(halfway);
    assert!(read_once(&mut stalls).is_pending());
    assert!(
        !HEAP.found(),
        "a line whose reading was cancelled was not wiped"
    );

    // Read whole, the message itself wipes it.
    let mut whole = message;
    let Poll::Ready(Ok(FromAgent::Typed(_))) = read_once(&mut whole) else {
        panic!("not read");
    };
    assert!(!HEAP.found(), "a line that was read was not wiped");
}
