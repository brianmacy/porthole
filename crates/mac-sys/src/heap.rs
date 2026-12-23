//! A heap for tests of code that handles passwords: it notices when something is freed without having been wiped.

use std::{
    alloc::{GlobalAlloc, Layout, System},
    slice,
    sync::atomic::{AtomicBool, Ordering},
};

/// The system's heap, which looks for `needle` in every block that is freed. Slow, so only for tests.
pub struct Watched {
    needle: &'static [u8],
    found: AtomicBool,
}

impl Watched {
    /// Looks for `needle`, which must not be empty.
    pub const fn new(needle: &'static [u8]) -> Self {
        assert!(!needle.is_empty());
        Self {
            needle,
            found: AtomicBool::new(false),
        }
    }

    /// Whether a block with the needle in it was freed since the last call.
    pub fn found(&self) -> bool {
        self.found.swap(false, Ordering::SeqCst)
    }
}

// SAFETY: every block comes from the system's heap and goes back to it, as the caller asked. Blocks are zeroed when they are
// handed out, so every byte of one has a value when it is read before it is freed.
unsafe impl GlobalAlloc for Watched {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller keeps the promises of `GlobalAlloc::alloc`, which are the same.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
        // SAFETY: the caller promises that `block` is a live block of `layout.size()` bytes from this heap.
        let bytes = unsafe { slice::from_raw_parts(block, layout.size()) };
        if bytes.windows(self.needle.len()).any(|w| w == self.needle) {
            self.found.store(true, Ordering::SeqCst);
        }
        // SAFETY: as above, and it is not used any more.
        unsafe { System.dealloc(block, layout) }
    }
}
