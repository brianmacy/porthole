//! Whatever arrives, reading it never panics, and what is accepted survives another trip.
#![no_main]

use libfuzzer_sys::fuzz_target;
use proto::{FromAgent, FromViewer, HEADER, Message, ToAgent, ToViewer, header};

fn read<M: Message>(start: [u8; HEADER], contents: &[u8]) -> Option<M> {
    let (kind, length) = header::<M>(start).ok()?;
    M::decode(kind, contents.get(..length)?.to_vec()).ok()
}

fn check<M: Message>(bytes: &[u8]) {
    let Some((start, contents)) = bytes.split_first_chunk() else {
        return;
    };
    if let Some(message) = read::<M>(*start, contents) {
        let encoded = message.encode();
        assert_eq!(encoded, bytes[..encoded.len()]);
    }
}

fuzz_target!(|bytes: &[u8]| {
    check::<FromViewer>(bytes);
    check::<ToViewer>(bytes);
    check::<ToAgent>(bytes);
    check::<FromAgent>(bytes);
});
