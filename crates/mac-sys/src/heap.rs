//! Heaps for tests and measurements.

use std::{
    alloc::{GlobalAlloc, Layout, System},
    slice,
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
};

/// The system's heap, which counts what is asked of it.
#[derive(Default)]
pub struct Counted {
    blocks: AtomicU64,
    bytes: AtomicU64,
}

impl Counted {
    /// Starts at zero.
    pub const fn new() -> Self {
        Self {
            blocks: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
        }
    }

    /// How many blocks were handed out until now, and how many bytes they have together. A block that grows counts again.
    pub fn handed_out(&self) -> (u64, u64) {
        let of = |count: &AtomicU64| count.load(Ordering::Relaxed);
        (of(&self.blocks), of(&self.bytes))
    }

    fn count(&self, bytes: usize) {
        self.blocks.fetch_add(1, Ordering::Relaxed);
        self.bytes.fetch_add(bytes as u64, Ordering::Relaxed);
    }
}

// SAFETY: every call goes to the system's heap unchanged, and counting neither allocates nor panics.
unsafe impl GlobalAlloc for Counted {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        self.count(layout.size());
        // SAFETY: the caller keeps the promises of `GlobalAlloc::alloc`, which are the same.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        self.count(layout.size());
        // SAFETY: as above.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, block: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        self.count(size);
        // SAFETY: as above, for `GlobalAlloc::realloc`.
        unsafe { System.realloc(block, layout, size) }
    }

    unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
        // SAFETY: as above, for `GlobalAlloc::dealloc`.
        unsafe { System.dealloc(block, layout) }
    }
}

/// The system's heap for tests of code that handles passwords: it looks for `needle` in every block that is freed, which
/// should have been wiped. Slow, so only for tests.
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
