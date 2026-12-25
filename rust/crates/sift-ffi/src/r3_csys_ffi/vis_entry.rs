//! Direct C-ABI entrypoints for `core/visibility/visibility.h` via `pg_rs_call`,
//! eliminating all `SIFT_RS_CALL` trampolines from `src/host_pg/core_vis_pg.c`.

use core::ffi::{c_int, c_void};
use core::ptr;

use crate::r3_core_ffi::pg_rs_call;
use crate::r3_csys_ffi::vis::{
    CSiftVis, SiftTidTestFn, SiftVisNextFn, sift_rs_vis_begin, sift_rs_vis_blocks_allvisible,
    sift_rs_vis_count, sift_rs_vis_fetch, sift_rs_vis_filter_mask, sift_rs_vis_filter_page,
    sift_rs_vis_range_allvisible, sift_rs_vis_sb_mask, sift_rs_vis_stream_begin,
};

/// Direct C-ABI export replacing `sift_vis_count` (`core/visibility/visibility.h`).
///
/// # Safety
/// `heap`, `visible`, and `clean` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_count(
    heap: *mut c_void,
    nblocks: u32,
    visible: *mut u32,
    clean: *mut u32,
) {
    // SAFETY: pushes/pops `SiftFfiFrame` and calls Rust visibility counter.
    unsafe {
        pg_rs_call(heap, |eb| {
            sift_rs_vis_count(heap, nblocks, visible, clean, eb)
        });
    }
}

/// Direct C-ABI export replacing `sift_vis_begin` (`core/visibility/visibility.h`).
///
/// # Safety
/// `v`, `heap`, `snapshot`, and `index` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_begin(
    v: *mut CSiftVis,
    heap: *mut c_void,
    snapshot: *mut c_void,
    index: *mut c_void,
    dir_version: u32,
) {
    // SAFETY: pushes/pops `SiftFfiFrame` and initializes `SiftVis`.
    unsafe {
        pg_rs_call(heap, |eb| {
            sift_rs_vis_begin(v, heap, snapshot, index, dir_version, eb)
        });
    }
}

/// Direct C-ABI export replacing `sift_vis_sb_mask` (`core/visibility/visibility.h`).
///
/// # Safety
/// `v` and `pagemask` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_sb_mask(v: *mut CSiftVis, sb: u32, pagemask: *mut u64) {
    // SAFETY: `v` is a valid `SiftVis` pointer.
    let heap = unsafe { (*v).heap };
    // SAFETY: pushes/pops `SiftFfiFrame` and computes superblock visibility mask.
    unsafe {
        pg_rs_call(heap, |eb| sift_rs_vis_sb_mask(v, sb, pagemask, eb));
    }
}

/// Direct C-ABI export replacing `sift_vis_range_allvisible` (`core/visibility/visibility.h`).
///
/// # Safety
/// `v` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_range_allvisible(v: *mut CSiftVis, lo: u32, hi: u32) -> bool {
    let mut out = false;
    // SAFETY: `v` is a valid `SiftVis` pointer.
    let heap = unsafe { (*v).heap };
    // SAFETY: pushes/pops `SiftFfiFrame` and evaluates range all-visible.
    unsafe {
        pg_rs_call(heap, |eb| {
            sift_rs_vis_range_allvisible(v, lo, hi, &mut out, eb)
        });
    }
    out
}

/// Direct C-ABI export replacing `sift_vis_blocks_allvisible` (`core/visibility/visibility.h`).
///
/// # Safety
/// `v`, `blocks`, and `bits` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_blocks_allvisible(
    v: *mut CSiftVis,
    blocks: *const u32,
    n: u32,
    bits: *mut u64,
) {
    // SAFETY: `v` is a valid `SiftVis` pointer.
    let heap = unsafe { (*v).heap };
    // SAFETY: pushes/pops `SiftFfiFrame` and computes block all-visible bits.
    unsafe {
        pg_rs_call(heap, |eb| {
            sift_rs_vis_blocks_allvisible(v, blocks, n, bits, eb)
        });
    }
}

/// Direct C-ABI export replacing `sift_vis_filter_mask` (`core/visibility/visibility.h`).
///
/// # Safety
/// `offmask`, `test`, and `arg` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_filter_mask(
    blk: u32,
    offmask: *mut u64,
    test: SiftTidTestFn,
    arg: *mut c_void,
) -> c_int {
    let mut left: c_int = 0;
    // SAFETY: pushes/pops `SiftFfiFrame` and filters offset mask.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_vis_filter_mask(blk, offmask, test, arg, &mut left, eb)
        });
    }
    left
}

/// Direct C-ABI export replacing `sift_vis_stream_begin` (`core/visibility/visibility.h`).
///
/// # Safety
/// `v`, `next`, and `arg` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_stream_begin(
    v: *mut CSiftVis,
    next: SiftVisNextFn,
    arg: *mut c_void,
    whole: bool,
) {
    // SAFETY: `v` is a valid `SiftVis` pointer.
    let heap = unsafe { (*v).heap };
    // SAFETY: pushes/pops `SiftFfiFrame` and opens visibility read stream.
    unsafe {
        pg_rs_call(heap, |eb| sift_rs_vis_stream_begin(v, next, arg, whole, eb));
    }
}

/// Direct C-ABI export replacing `sift_vis_filter_page` (`core/visibility/visibility.h`).
///
/// # Safety
/// `v` and `offmask` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_filter_page(
    v: *mut CSiftVis,
    blk: u32,
    offmask: *mut u64,
) -> c_int {
    let mut left: c_int = 0;
    // SAFETY: `v` is a valid `SiftVis` pointer.
    let heap = unsafe { (*v).heap };
    // SAFETY: pushes/pops `SiftFfiFrame` and filters heap/table page visibility.
    unsafe {
        pg_rs_call(heap, |eb| {
            sift_rs_vis_filter_page(v, blk, offmask, &mut left, eb)
        });
    }
    left
}

/// Direct C-ABI export replacing `sift_vis_fetch` (`core/visibility/visibility.h`).
///
/// # Safety
/// `v`, `tid`, and `slot` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_fetch(
    v: *mut CSiftVis,
    tid: *mut c_void,
    slot: *mut c_void,
) -> bool {
    let mut ok = false;
    // SAFETY: `v` is a valid `SiftVis` pointer.
    let heap = unsafe { (*v).heap };
    // SAFETY: pushes/pops `SiftFfiFrame` and fetches visible tuple.
    unsafe {
        pg_rs_call(heap, |eb| sift_rs_vis_fetch(v, tid, slot, &mut ok, eb));
    }
    ok
}
