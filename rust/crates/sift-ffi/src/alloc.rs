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

const FLUSH_THRESHOLD: usize = 64 * 1024;

static LIVE: AtomicIsize = AtomicIsize::new(0);
static REPORTED: AtomicIsize = AtomicIsize::new(0);

thread_local! {
    static TL_DELTA: Cell<isize> = const { Cell::new(0) };
}

unsafe extern "C" {
    fn sift_host_mem_note_rust_delta(delta_bytes: i64);
}

#[cold]
#[inline(never)]
fn flush_tl(delta: isize) {
    let reported = REPORTED.load(Ordering::Relaxed);
    let live = LIVE.fetch_add(delta, Ordering::Relaxed).wrapping_add(delta);
    if live.wrapping_sub(reported).unsigned_abs() >= FLUSH_THRESHOLD
        && REPORTED
            .compare_exchange(reported, live, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
    {
        // SAFETY: the host only records freed bytes and never longjmps.
        unsafe { sift_host_mem_note_rust_delta(live.wrapping_sub(reported) as i64) };
    }
}

#[inline(never)]
fn record_delta(delta: isize) {
    let _ = TL_DELTA.try_with(|c| {
        let next = c.get().wrapping_add(delta);
        if next.unsigned_abs() >= FLUSH_THRESHOLD {
            c.set(0);
            flush_tl(next);
        } else {
            c.set(next);
        }
    });
}

/// Global allocator installed in `libsift_rs.a`.
#[derive(Copy, Clone, Debug)]
pub struct SiftSystemAlloc;

impl SiftSystemAlloc {
    #[inline]
    pub fn live_bytes() -> isize {
        let tl = TL_DELTA.try_with(Cell::get).unwrap_or(0);
        LIVE.load(Ordering::Relaxed).wrapping_add(tl)
    }
}

// SAFETY: delegates actual memory allocation/deallocation directly to
// `std::alloc::System` and only updates atomic accounting.
unsafe impl GlobalAlloc for SiftSystemAlloc {
    #[inline(never)]
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: forwarding preconditions of `GlobalAlloc::alloc` to `System`.
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            record_delta(layout.size() as isize);
        }
        ptr
    }

    #[inline(never)]
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: forwarding preconditions of `GlobalAlloc::alloc_zeroed` to `System`.
        let ptr = unsafe { System.alloc_zeroed(layout) };
        if !ptr.is_null() {
            record_delta(layout.size() as isize);
        }
        ptr
    }

    #[inline(never)]
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        record_delta(-(layout.size() as isize));
        // SAFETY: forwarding preconditions of `GlobalAlloc::dealloc` to `System`.
        unsafe { System.dealloc(ptr, layout) };
    }

    #[inline(never)]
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

#[cfg(not(test))]
#[global_allocator]
static GLOBAL_ALLOC: SiftSystemAlloc = SiftSystemAlloc;
