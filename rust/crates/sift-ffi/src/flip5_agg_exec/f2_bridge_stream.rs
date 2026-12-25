//! Live C-ABI exports for:
//! - `src/col/f2/scan/bridge_core.h`, replacing `src/col/f2/scan/bridge_core.c` (60 LOC)
//! - `src/col/f2/scan/stream.h`, replacing `src/col/f2/scan/stream.c` (98 LOC)
//! - `src/col/f2/sink/ext_int.h` NaN helpers, replacing `src/col/f2/sink/ext_nan.c` (31 LOC)

use crate::flip7_core_root::tidbridge_probe::{
    sift_tidbridge_granule_may_match, sift_tidbridge_probe_vec,
};
use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use core::slice;
use sift_abi::col::SIFT_COLTAG_UNSURE;

use sift_abi::HostMemCtx;
use sift_vec::VEC_WORDS;

use crate::agg_exec_f2_ffi::CSiftVec;
use crate::c_host::sift_host_free;

use super::{PG_MAX_ALLOC_SIZE, host_alloc_huge, host_realloc_huge};

/// Callback type for `SiftBridgeDeadFn`.
pub type SiftBridgeDeadFn = unsafe extern "C" fn(arg: *mut c_void, tid: u64) -> bool;

/// Callback type for `sift_f2_stream_drain`.
pub type SiftStreamPutFn = unsafe extern "C" fn(s: *mut c_void, key: u64);

#[repr(C)]
struct CSiftF2Stream {
    key: *mut u64,
    n: u64,
    cap: u64,
    pos: i64,
    started: bool,
}

/// C-ABI mirror of `SiftTidBridge` (`src/core/tidbridge.h`, size 240).
#[repr(C)]
struct CSiftTidBridge {
    _pad0: [u8; 120],
    min_tid: u64,
    max_tid: u64,
    _pad1: [u8; 104],
}

/// C-ABI mirror of `F2Scan` (`src/col/f2/scan/int.h`, size 5544).
#[repr(C)]
struct CF2Scan {
    _pad0: [u8; 128],
    cx: *mut HostMemCtx,
    _pad1: [u8; 2208],
    stream: *mut CSiftF2Stream,
    _pad2: [u8; 3192],
}

/// C-ABI mirror of `struct SiftF2Pull` (`src/col/f2/sink/ext_int.h`, size 6048).
#[repr(C)]
struct CSiftF2Pull {
    _pad0: [u8; 5880],
    vec: *mut CSiftVec,
    valid: *mut *mut u64,
    nan: *mut *mut u64,
    _pad1: [u8; 144],
}

unsafe extern "C" {
    static work_mem: c_int;
}

/* -------------------------------------------------------------------------
 * 1. col/f2/scan/bridge_core.h
 * ------------------------------------------------------------------------- */

/// Checks if a part is excluded by TID bridge bounds (`sift_f2_bridge_part_excluded`).
///
/// # Safety
/// `br` must be a valid `SiftTidBridge *`.
pub unsafe extern "C" fn sift_f2_bridge_part_excluded(
    br: *const c_void,
    part_tid_min: u64,
    part_tid_max: u64,
    remapped: bool,
) -> bool {
    // SAFETY: caller guarantees `br` points to a valid `SiftTidBridge`.
    let bridge = unsafe { &*br.cast::<CSiftTidBridge>() };
    !remapped
        && part_tid_max != 0
        && (part_tid_max < bridge.min_tid || part_tid_min > bridge.max_tid)
}

/// Checks if a TID block range `[lo, hi)` excludes `[tid_min, tid_max]` (`sift_f2_tid_range_excludes`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_f2_tid_range_excludes(
    lo: u64,
    hi: u64,
    remapped: bool,
    tid_min: u64,
    tid_max: u64,
) -> bool {
    if remapped || tid_max == 0 {
        return false;
    }
    lo >= hi || (tid_max >> 16) < (lo >> 16) || (tid_min >> 16) > ((hi - 1) >> 16)
}

/// Checks if a granule is excluded by TID bridge bounds/bloom (`sift_f2_bridge_granule_excluded`).
///
/// # Safety
/// `br` must be null or a valid `SiftTidBridge *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_bridge_granule_excluded(
    br: *const c_void,
    remapped: bool,
    tid_min: u64,
    tid_max: u64,
    blk_bloom: u64,
) -> bool {
    // SAFETY: `sift_tidbridge_granule_may_match` is a pure read-only check.
    !br.is_null()
        && !remapped
        && !unsafe { sift_tidbridge_granule_may_match(br.cast(), tid_min, tid_max, blk_bloom) }
}

/// Probes TID bridge over active non-dead rows of a granule (`sift_f2_bridge_probe_rows`).
///
/// # Safety
/// All non-null pointers must be valid for `n` rows / `ceil(n/64)` words.
pub unsafe extern "C" fn sift_f2_bridge_probe_rows(
    br: *const c_void,
    tids: *const u64,
    n: c_int,
    dead: *const u64,
    pend_dead: Option<SiftBridgeDeadFn>,
    pend_arg: *mut c_void,
    active: *mut u64,
    scores: *mut f32,
) -> c_int {
    let nw = (n.max(0) as usize).div_ceil(64);
    let mut out = vec![0u64; nw.max(1)];
    for w in 0..nw {
        if !dead.is_null() {
            // SAFETY: `active` and `dead` cover `nw` words.
            unsafe { *active.add(w) &= !*dead.add(w) };
        }
        if let Some(pfn) = pend_dead {
            // SAFETY: reads `active[w]`.
            let mut bits = unsafe { *active.add(w) };
            while bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let r = w * 64 + bit;
                // SAFETY: `tids[r]` is valid and `pfn` checks pending deletes.
                if unsafe { pfn(pend_arg, *tids.add(r)) } {
                    // SAFETY: clears dead bit in `active[w]`.
                    unsafe { *active.add(w) &= !(1u64 << bit) };
                }
            }
        }
    }
    // SAFETY: probes TID bridge over `n` rows into `out`.
    let kept =
        unsafe { sift_tidbridge_probe_vec(br.cast(), tids, active, n, out.as_mut_ptr(), scores) };
    if nw > 0 {
        // SAFETY: copies resulting mask back into `active`.
        unsafe { ptr::copy_nonoverlapping(out.as_ptr(), active, nw) };
    }
    kept
}

/// Probes TID bridge over all rows of a slab (`sift_f2_bridge_slab_rows`).
///
/// # Safety
/// `br`, `tids`, `mask`, and optional `scores` must be valid pointers.
pub unsafe extern "C" fn sift_f2_bridge_slab_rows(
    br: *const c_void,
    tids: *const u64,
    n: c_int,
    mask: *mut u64,
    scores: *mut f32,
) -> c_int {
    // SAFETY: delegates directly to `sift_tidbridge_probe_vec`.
    unsafe { sift_tidbridge_probe_vec(br.cast(), tids, ptr::null(), n, mask, scores) }
}

/* -------------------------------------------------------------------------
 * 2. col/f2/scan/stream.h
 * ------------------------------------------------------------------------- */

/// Appends `key` to `F2Scan->stream` if within `min(work_mem/4, MaxAllocSize)` (`sift_f2_stream_put`).
///
/// # Safety
/// `s_raw` must be a valid `F2Scan *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_stream_put(s_raw: *mut c_void, key: u64) -> bool {
    // SAFETY: caller guarantees `s_raw` points to a valid `F2Scan`.
    let scan = unsafe { &mut *s_raw.cast::<CF2Scan>() };
    let cx = scan.cx;
    if scan.stream.is_null() {
        // SAFETY: allocates zeroed `CSiftF2Stream` in `s->cx`.
        let Ok(p) =
            (unsafe { host_alloc_huge(cx, size_of::<CSiftF2Stream>(), 8, true, ptr::null_mut()) })
        else {
            return false;
        };
        scan.stream = p.cast::<CSiftF2Stream>();
    }
    // SAFETY: `scan.stream` is non-null and valid.
    let st = unsafe { &mut *scan.stream };
    if st.n == st.cap {
        let cap = if st.cap == 0 { 1024 } else { st.cap * 2 };
        // SAFETY: reads PG GUC `work_mem`.
        let wm = unsafe { work_mem } as u64;
        let limit = (wm * 1024 / 4).min(PG_MAX_ALLOC_SIZE as u64);
        let bytes = cap.saturating_mul(size_of::<u64>() as u64);
        if bytes > limit {
            return false;
        }
        let new_k = if st.key.is_null() {
            // SAFETY: allocates key array in `cx`.
            unsafe { host_alloc_huge(cx, bytes as usize, 8, false, ptr::null_mut()) }
        } else {
            // SAFETY: reallocates key array in `cx`.
            unsafe { host_realloc_huge(st.key.cast(), bytes as usize, ptr::null_mut()) }
        };
        let Ok(ptr_k) = new_k else {
            return false;
        };
        st.key = ptr_k.cast::<u64>();
        st.cap = cap;
    }
    // SAFETY: `st.n < st.cap`.
    unsafe { *st.key.add(st.n as usize) = key };
    st.n += 1;
    true
}

/// Drains buffered keys to `put` and frees `s->stream` (`sift_f2_stream_drain`).
///
/// # Safety
/// `s_raw` and `put` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_stream_drain(s_raw: *mut c_void, put: SiftStreamPutFn) {
    // SAFETY: caller guarantees `s_raw` points to a valid `F2Scan`.
    let st_p = unsafe {
        let scan = &mut *s_raw.cast::<CF2Scan>();
        let p = scan.stream;
        scan.stream = ptr::null_mut();
        p
    };
    if st_p.is_null() {
        return;
    }
    // SAFETY: copies keys into local Vec, frees stream first, then invokes `put` (no leak on longjmp).
    let keys = unsafe {
        let st = &*st_p;
        let v = if st.n == 0 || st.key.is_null() {
            Vec::new()
        } else {
            slice::from_raw_parts(st.key, st.n as usize).to_vec()
        };
        if !st.key.is_null() {
            sift_host_free(st.key.cast());
        }
        sift_host_free(st_p.cast());
        v
    };
    for k in keys {
        // SAFETY: invokes caller's `put` callback.
        unsafe { put(s_raw, k) };
    }
}

/// Sorts buffered stream keys ascending (`sift_f2_stream_finish`).
///
/// # Safety
/// `s_raw` must be a valid `F2Scan *` with non-null `stream`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_stream_finish(s_raw: *mut c_void) {
    // SAFETY: caller guarantees `s_raw` points to a valid `F2Scan`.
    let st_p = unsafe { (*s_raw.cast::<CF2Scan>()).stream };
    if st_p.is_null() {
        return;
    }
    // SAFETY: sorts `st.key[..st.n]`.
    unsafe {
        let st = &mut *st_p;
        if st.n > 1 && !st.key.is_null() {
            slice::from_raw_parts_mut(st.key, st.n as usize).sort_unstable();
        }
    }
}

/// Reads next key from `s->stream` in `dir` (`1` = forward, `-1` = backward, `0` = no movement) (`sift_f2_stream_next`).
///
/// # Safety
/// `s_raw` and `key_out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_stream_next(
    s_raw: *mut c_void,
    dir: c_int,
    key_out: *mut u64,
) -> bool {
    if dir == 0 {
        return false;
    }
    // SAFETY: caller guarantees `s_raw` and `s->stream` are valid.
    let st = unsafe { &mut *(*s_raw.cast::<CF2Scan>()).stream };
    let fwd = dir > 0;
    if !st.started {
        st.pos = if fwd { 0 } else { (st.n as i64) - 1 };
        st.started = true;
    }
    if st.pos < 0 || (st.pos as u64) >= st.n {
        return false;
    }
    let idx = st.pos as usize;
    st.pos += if fwd { 1 } else { -1 };
    // SAFETY: `idx < st.n` and `key_out` is writable.
    unsafe { *key_out = *st.key.add(idx) };
    true
}

/// Rewinds `s->stream` to the beginning (`sift_f2_stream_rewind`).
///
/// # Safety
/// `s_raw` must be a valid `F2Scan *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_stream_rewind(s_raw: *mut c_void) {
    // SAFETY: caller guarantees `s_raw` points to a valid `F2Scan`.
    let st_p = unsafe { (*s_raw.cast::<CF2Scan>()).stream };
    if !st_p.is_null() {
        // SAFETY: resets cursor fields.
        unsafe {
            (*st_p).pos = 0;
            (*st_p).started = false;
        }
    }
}

/* -------------------------------------------------------------------------
 * 3. col/f2/sink/ext_int.h NaN bitmap helpers (`ext_nan.c`)
 * ------------------------------------------------------------------------- */

/// Resets NaN bitmap for column `i` of `SiftF2Pull` (`sift_f2_pull_nan_reset`).
///
/// # Safety
/// `p_raw` must be a valid `SiftF2Pull *`.
pub unsafe extern "C" fn sift_f2_pull_nan_reset(p_raw: *mut c_void, i: c_int) {
    let idx = i as usize;
    // SAFETY: clears `p->vec[i].nan` and zeroes `p->nan[i]` when non-null.
    unsafe {
        let p = &*p_raw.cast::<CSiftF2Pull>();
        (*p.vec.add(idx)).nan = ptr::null();
        let nan_p = *p.nan.add(idx);
        if !nan_p.is_null() {
            ptr::write_bytes(nan_p, 0, VEC_WORDS);
        }
    }
}

/// Marks or clears row `j` in column `i`'s NaN bitmap (`sift_f2_pull_put_nan`).
///
/// # Safety
/// `p_raw` must be a valid `SiftF2Pull *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pull_put_nan(
    p_raw: *mut c_void,
    i: c_int,
    j: u32,
    isnull: bool,
    tag: u8,
) {
    let idx = i as usize;
    let word = (j >> 6) as usize;
    let bit = 1u64 << (j & 63);
    // SAFETY: reads `p->nan[i]` and updates bit `j` + `p->vec[i].nan`.
    unsafe {
        let p = &*p_raw.cast::<CSiftF2Pull>();
        let nan_p = *p.nan.add(idx);
        if nan_p.is_null() {
            return;
        }
        if isnull && tag == SIFT_COLTAG_UNSURE {
            *nan_p.add(word) |= bit;
            (*p.vec.add(idx)).nan = nan_p;
        } else {
            *nan_p.add(word) &= !bit;
        }
    }
}

const _: () = {
    assert!(size_of::<CSiftTidBridge>() == 240);
    assert!(offset_of!(CSiftTidBridge, min_tid) == 120);
    assert!(offset_of!(CSiftTidBridge, max_tid) == 128);

    assert!(size_of::<CF2Scan>() == 5544);
    assert!(offset_of!(CF2Scan, cx) == 128);
    assert!(offset_of!(CF2Scan, stream) == 2344);

    assert!(size_of::<CSiftF2Pull>() == 6048);
    assert!(offset_of!(CSiftF2Pull, vec) == 5880);
    assert!(offset_of!(CSiftF2Pull, nan) == 5896);
};
