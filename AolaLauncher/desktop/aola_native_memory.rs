use std::alloc::{GlobalAlloc, Layout};
use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

struct CountingAllocator;

#[cfg(windows)]
static INNER: mimalloc::MiMalloc = mimalloc::MiMalloc;
#[cfg(not(windows))]
static INNER: std::alloc::System = std::alloc::System;

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;
static LIVE_BYTES: AtomicUsize = AtomicUsize::new(0);
static LIVE_ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);

// The platform allocator still owns every allocation. The counters only describe
// Rust requests, and exclude allocator overhead and allocations outside Rust.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let pointer = unsafe { INNER.alloc(layout) };
        if !pointer.is_null() {
            LIVE_BYTES.fetch_add(layout.size(), Ordering::Relaxed);
            LIVE_ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        }
        pointer
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let pointer = unsafe { INNER.alloc_zeroed(layout) };
        if !pointer.is_null() {
            LIVE_BYTES.fetch_add(layout.size(), Ordering::Relaxed);
            LIVE_ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        }
        pointer
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        LIVE_BYTES.fetch_sub(layout.size(), Ordering::Relaxed);
        LIVE_ALLOCATIONS.fetch_sub(1, Ordering::Relaxed);
        unsafe { INNER.dealloc(pointer, layout) };
    }

    unsafe fn realloc(&self, pointer: *mut u8, old: Layout, size: usize) -> *mut u8 {
        let result = unsafe { INNER.realloc(pointer, old, size) };
        if !result.is_null() {
            // Atomic unsigned addition of a negative difference decreases the counter.
            LIVE_BYTES.fetch_add(size.wrapping_sub(old.size()), Ordering::Relaxed);
        }
        result
    }
}

pub fn sample() {
    if !tracing::enabled!(target: "aola_memory", tracing::Level::INFO) {
        return;
    }
    thread_local! {
        static LAST_SAMPLE: Cell<Option<Instant>> = const { Cell::new(None) };
    }
    let now = Instant::now();
    LAST_SAMPLE.with(|last| {
        if last.get().is_some_and(|previous| now.duration_since(previous).as_secs() < 1) {
            return;
        }
        last.set(Some(now));
        tracing::info!(
            target: "aola_memory", kind = "rust_heap",
            live_bytes = LIVE_BYTES.load(Ordering::Relaxed),
            live_allocations = LIVE_ALLOCATIONS.load(Ordering::Relaxed),
            "Rust allocation sample"
        );
    });
}
