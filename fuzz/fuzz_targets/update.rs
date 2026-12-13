//! Whatever the host sends, the viewer never panics, and a refused change leaves the picture alone.
#![no_main]

use std::cell::RefCell;

use engine::Receiver;
use libfuzzer_sys::fuzz_target;
use proto::Size;

thread_local! {
    static RECEIVER: RefCell<Receiver> = RefCell::new(
        Receiver::new(Size::new(650, 410).expect("a valid size")).expect("a receiver"),
    );
}

fuzz_target!(|bytes: &[u8]| {
    RECEIVER.with_borrow_mut(|receiver| {
        // The fuzzer would hardly ever find valid compressed data by itself.
        let packed = zstd::bulk::compress(bytes, 1).expect("compressing works");
        for body in [bytes, &packed] {
            let before = receiver.picture().clone();
            match receiver.apply(body) {
                Ok(areas) => assert!(
                    areas
                        .iter()
                        .all(|a| a.x + a.width <= 650 && a.y + a.height <= 410)
                ),
                Err(_) => assert!(*receiver.picture() == before),
            }
        }
    });
});
