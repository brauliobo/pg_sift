//! Accounted system allocator (`SiftSystemAlloc`).
//!
//! Wraps `std::alloc::System` so Rust allocations never trigger PostgreSQL's
//! `palloc()` `siglongjmp` (which would be UB inside `GlobalAlloc` and during
//! `catch_unwind`), while batch-reporting live byte deltas every 64 KiB back to
//! the C host (`sift_host_mem_note_rust_delta`).

use core::alloc::{GlobalAlloc, Layout};
use core::cell::Cell;
use core::sync::atomic::{AtomicIsize, Ordering};
use std::alloc::System;

const FLUSH_THRESHOLD: i64 = 64 * 1024;

static RUST_LIVE_BYTES: AtomicIsize = AtomicIsize::new(0);

thread_local! {
    static TLS_DELTA: Cell<i64> = const { Cell::new(0) };
    static IN_FLUSH: Cell<bool> = const { Cell::new(false) };
}

unsafe extern "C" {
    fn sift_host_mem_note_rust_delta(delta_bytes: i64);
}

#[inline]
fn flush_host_delta(delta: i64) {
    // SAFETY: `sift_host_mem_note_rust_delta` is an infallible C host callback
    // that never longjmps and only updates atomic/trim accounting.
    unsafe {
        sift_host_mem_note_rust_delta(delta);
    }
}

#[cold]
#[inline(never)]
fn flush_delta_cold(cell: &Cell<i64>, next: i64) {
    let reentered = IN_FLUSH.try_with(|flag| flag.replace(true)).unwrap_or(true);
    if !reentered {
        cell.set(0);
        RUST_LIVE_BYTES.fetch_add(next as isize, Ordering::Relaxed);
        flush_host_delta(next);
        let _ = IN_FLUSH.try_with(|flag| flag.set(false));
    } else {
        cell.set(next);
    }
}

#[inline(always)]
fn record_delta(delta: isize) {
    if delta == 0 {
        return;
    }
    let _ = TLS_DELTA.try_with(|cell| {
        let next = cell.get().wrapping_add(delta as i64);
        if next.unsigned_abs() >= FLUSH_THRESHOLD as u64 {
            flush_delta_cold(cell, next);
        } else {
            cell.set(next);
        }
    });
}

/// Global allocator installed in `libsift_rs.a`.
#[derive(Copy, Clone, Debug)]
pub struct SiftSystemAlloc;

impl SiftSystemAlloc {
    #[inline]
    pub fn live_bytes() -> isize {
        let local = TLS_DELTA.try_with(Cell::get).unwrap_or(0) as isize;
        RUST_LIVE_BYTES.load(Ordering::Relaxed).wrapping_add(local)
    }
}

// SAFETY: delegates actual memory allocation/deallocation directly to
// `std::alloc::System` and only updates lock-free / thread-local accounting.
unsafe impl GlobalAlloc for SiftSystemAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: forwarding preconditions of `GlobalAlloc::alloc` to `System`.
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            record_delta(layout.size() as isize);
        }
        ptr
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: forwarding preconditions of `GlobalAlloc::alloc_zeroed` to `System`.
        let ptr = unsafe { System.alloc_zeroed(layout) };
        if !ptr.is_null() {
            record_delta(layout.size() as isize);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        record_delta(-(layout.size() as isize));
        // SAFETY: forwarding preconditions of `GlobalAlloc::dealloc` to `System`.
        unsafe { System.dealloc(ptr, layout) };
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: forwarding preconditions of `GlobalAlloc::realloc` to `System`.
        let new_ptr = unsafe { System.realloc(ptr, layout, new_size) };
        if !new_ptr.is_null() {
            let diff = (new_size as isize).wrapping_sub(layout.size() as isize);
            record_delta(diff);
        }
        new_ptr
    }
}

#[global_allocator]
static GLOBAL_ALLOC: SiftSystemAlloc = SiftSystemAlloc;
