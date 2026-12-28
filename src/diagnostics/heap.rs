//! Live heap bytes: a thin counter around the system allocator, so memory
//! reports can tell data Flux still holds from memory the allocator keeps.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

pub struct CountingAlloc;

/// One counter per cache line. A single shared counter made every
/// allocation of every thread wait for the same line.
#[repr(align(128))]
struct Shard(AtomicUsize);

const SHARDS: usize = 64;
static LIVE: [Shard; SHARDS] = [const { Shard(AtomicUsize::new(0)) }; SHARDS];
static NEXT_SHARD: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    // Const-initialised and without a destructor, so reading it never allocates.
    static SHARD: Cell<usize> = const { Cell::new(usize::MAX) };
}

#[inline]
fn shard() -> &'static AtomicUsize {
    let index = SHARD.try_with(|shard| {
        if shard.get() == usize::MAX { shard.set(NEXT_SHARD.fetch_add(1, Relaxed) % SHARDS); }
        shard.get()
    }).unwrap_or(0);
    &LIVE[index].0
}

unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() { shard().fetch_add(layout.size(), Relaxed); }
        p
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { System.alloc_zeroed(layout) };
        if !p.is_null() { shard().fetch_add(layout.size(), Relaxed); }
        p
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) };
        shard().fetch_sub(layout.size(), Relaxed);
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let p = unsafe { System.realloc(ptr, layout, new_size) };
        if !p.is_null() {
            // Wraps for a shrinking block, as the shards themselves may.
            shard().fetch_add(new_size.wrapping_sub(layout.size()), Relaxed);
        }
        p
    }
}

/// Bytes currently allocated through Rust's allocator (not C/Lua heaps).
///
/// Memory freed by another thread than the one that allocated it leaves
/// single shards negative (wrapped); only the wrapping sum is meaningful.
pub fn live_bytes() -> usize {
    let sum = LIVE.iter().fold(0usize, |sum, shard| sum.wrapping_add(shard.0.load(Relaxed)));
    // A block moving between shards during the read can dip below zero.
    if sum > isize::MAX as usize { 0 } else { sum }
}

pub fn live_megabytes() -> usize { live_bytes() / (1024 * 1024) }

/// Log what the heap holds after a step of asset loading.
pub fn log_load_step(step: &str) {
    tracing::info!(step, live_heap_mb = live_megabytes(), "Asset load step finished");
}
