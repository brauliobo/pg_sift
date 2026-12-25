//! Live Rust FFI implementations replacing:
//! - `src/col/f2/scope/absorb.c`
//! - `src/col/f2/scope/absorb_delta.c`

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};

use super::host_palloc;
use super::over_core::CSiftMeasMask;
use super::refresh_budget::CSiftF2PartDiff;
use crate::ffi_guard;

const SIFT_SMETA_DUAL_EXCL: u32 = 16384;
const SIFT_SMETA_CODED_MEM: u32 = 2;
const SIFT_F2S_VIEW_NEW: i32 = 0;
const SIFT_F2S_VIEW_TAKEN: i32 = 2;
const SIFT_CDCOL_IS_NULL: u8 = 1;

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_absorb_live_row: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

/// Exact C ABI layout of `SiftScopeAbsorbedCell` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftScopeAbsorbedCell {
    pub granule: u32,
    pub row: u16,
    pub attnum: i16,
    pub flags: u8,
    pub pad: [u8; 7],
    pub val: u64,
}

/// Exact C ABI layout of `SiftScopeRowHit` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftScopeRowHit {
    pub member: i64,
    pub granule: u32,
    pub pad: u32,
}

/// Exact C ABI layout of `SiftScopeRowHits` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScopeRowHits {
    pub v: *mut CSiftScopeRowHit,
    pub n: u32,
    pub cap: u32,
}

const _: () = assert!(size_of::<CSiftScopeAbsorbedCell>() == 24);
const _: () = assert!(size_of::<CSiftScopeRowHit>() == 16);
const _: () = assert!(size_of::<CSiftScopeRowHits>() == 16);

use super::absorb_delta_rt::{
    sift_f2b_hook_absorb_deltas_run, sift_f2b_hook_absorbed_verify_run,
    sift_f2b_hook_diff_deltas_run, sift_f2b_hook_gran_counted_run,
    sift_f2b_hook_patch_counted_info, sift_f2b_hook_patch_counted_meas_ptrs,
    sift_f2b_hook_plan_deltas_unread_run,
};
use super::absorb_rt::{
    sift_f2b_hook_absorb_run, sift_f2b_hook_absorbable_rows, sift_f2b_hook_absorbed_rows_get,
    sift_f2b_hook_exclude_absorbed_info, sift_f2b_hook_moved_run, sift_f2b_hook_parts_meta_run,
    sift_f2b_hook_rows_set_excluded, sift_f2b_hook_view_absorbed, sift_f2b_hook_view_counts_cells,
    sift_f2b_hook_view_source_init,
};

/* ---- 1. absorb.c ---- */

/// Replaces `sift_f2s_absorbs` (`src/col/f2/scope/absorb.c`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_f2s_absorbs(smeta_flags: u32) -> bool {
    (smeta_flags & (SIFT_SMETA_DUAL_EXCL | SIFT_SMETA_CODED_MEM)) == 0
}

/// Replaces `sift_f2s_absorbable_rows` (`src/col/f2/scope/absorb.c`).
///
/// # Safety
/// `d` and `a` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_absorbable_rows(
    d: *const c_void,
    a: *const c_void,
    horizon: u64,
) -> u64 {
    // SAFETY: inspects part desc flags and absorbed span count (infallible).
    unsafe { sift_f2b_hook_absorbable_rows(d, a, horizon) }
}

/// Replaces `sift_f2s_absorb` (`src/col/f2/scope/absorb.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_absorb(
    p: *mut c_void,
    rel: *mut c_void,
    diff: *const CSiftF2PartDiff,
    hits: *mut CSiftScopeRowHits,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: runs settled delete/delta absorption inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_absorb_run(p, rel, diff, hits, out_ptr, eb) }
        })
    })
}

/// Replaces `sift_f2s_moved` (`src/col/f2/scope/absorb.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_moved(
    p: *mut c_void,
    s: *mut c_void,
    rows: *mut u64,
    n: u32,
    hits: *mut CSiftScopeRowHits,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: decodes moved rows and appends row hits inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_moved_run(p, s, rows, n, hits, eb) }
        })
    })
}

/// Replaces `sift_f2s_parts_meta` (`src/col/f2/scope/absorb.c`).
///
/// # Safety
/// `p`, `meta`, and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_f2b_parts_meta(
    p: *mut c_void,
    meta: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: reads absorbed section into `p`'s memory context.
            unsafe { sift_f2b_hook_parts_meta_run(p, meta, eb) }
        })
    })
}

/// Replaces `sift_f2s_view_absorbed` (`src/col/f2/scope/absorb.c`).
///
/// # Safety
/// `p` must be a valid `SiftF2ScopeParts` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_view_absorbed(p: *const c_void) -> *const c_void {
    // SAFETY: reads `p->absorbed` / `p->absorbed_old`.
    unsafe { sift_f2b_hook_view_absorbed(p) }
}

/// Replaces `sift_f2s_view_counts_cells` (`src/col/f2/scope/absorb.c`).
///
/// # Safety
/// `p` and `s` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_view_counts_cells(p: *const c_void, s: *const c_void) -> bool {
    // SAFETY: checks absorbed delta presence (infallible).
    unsafe { sift_f2b_hook_view_counts_cells(p, s) }
}

/// Replaces `sift_f2s_absorbed_rows` (`src/col/f2/scope/absorb.c`).
///
/// # Safety
/// `p`, `s`, and `n` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_absorbed_rows(
    p: *const c_void,
    s: *const c_void,
    g: u32,
    n: *mut u32,
) -> *const u16 {
    // SAFETY: binary search in absorbed entries (infallible).
    unsafe { sift_f2b_hook_absorbed_rows_get(p, s, g, n) }
}

/// Replaces `sift_f2s_without_absorbed` (`src/col/f2/scope/absorb.c`).
///
/// # Safety
/// `p`, `s`, and `rows` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_without_absorbed(
    p: *const c_void,
    s: *const c_void,
    g: u32,
    rows: *mut u16,
    n: u32,
) -> u32 {
    let mut na = 0u32;
    // SAFETY: returns sorted ascending `u16` slice of length `na`.
    let a = unsafe { sift_f2b_hook_absorbed_rows_get(p, s, g, &mut na) };
    let mut w = 0usize;
    let mut j = 0usize;
    let na_usize = na as usize;
    for i in 0..(n as usize) {
        // SAFETY: `i < n`.
        let r = unsafe { *rows.add(i) };
        while j < na_usize {
            // SAFETY: `j < na_usize`.
            if unsafe { *a.add(j) } < r {
                j += 1;
            } else {
                break;
            }
        }
        let matched = if j < na_usize {
            // SAFETY: `j < na_usize`.
            unsafe { *a.add(j) == r }
        } else {
            false
        };
        if !matched {
            // SAFETY: `w <= i < n`.
            unsafe { *rows.add(w) = r };
            w += 1;
        }
    }
    w as u32
}

#[inline]
fn has_u16(arr: *const u16, len: u32, target: u32) -> bool {
    if arr.is_null() || len == 0 || target > u32::from(u16::MAX) {
        return false;
    }
    // SAFETY: `arr` is sorted ascending with `len` elements.
    let sl = unsafe { slice::from_raw_parts(arr, len as usize) };
    sl.binary_search(&(target as u16)).is_ok()
}

/// Replaces `sift_f2s_exclude_absorbed` (`src/col/f2/scope/absorb.c`).
///
/// # Safety
/// All pointers must be valid (`at` may be null).
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_exclude_absorbed(
    p: *const c_void,
    s: *const c_void,
    g: u32,
    at: *const u16,
    n: u32,
    r: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut view = SIFT_F2S_VIEW_NEW;
        let (mut a, mut t, mut m) = (ptr::null(), ptr::null(), ptr::null());
        let (mut na, mut nt, mut nm) = (0u32, 0u32, 0u32);
        let mut ex: *mut u8 = ptr::null_mut();
        // SAFETY: gathers absorbed/taken/moved row lists and existing `r->excluded`.
        unsafe {
            sift_f2b_hook_exclude_absorbed_info(
                p, s, g, r, &mut view, &mut a, &mut na, &mut t, &mut nt, &mut m, &mut nm, &mut ex,
            );
        }
        if na == 0 && view != SIFT_F2S_VIEW_TAKEN {
            return Ok(());
        }
        if ex.is_null() {
            ex = host_palloc((n as usize).max(1), true)? as *mut u8;
            // SAFETY: attaches `ex` to `r->excluded`.
            unsafe { sift_f2b_hook_rows_set_excluded(r, ex) };
        }
        for i in 0..(n as usize) {
            let row = if at.is_null() {
                i as u32
            } else {
                // SAFETY: `i < n`.
                u32::from(unsafe { *at.add(i) })
            };
            if has_u16(a, na, row)
                || (view == SIFT_F2S_VIEW_TAKEN && !has_u16(t, nt, row) && !has_u16(m, nm, row))
            {
                // SAFETY: `i < n`.
                unsafe { *ex.add(i) = 1 };
            }
        }
        Ok(())
    })
}

/// Replaces `sift_f2s_view_source` (`src/col/f2/scope/absorb.c`).
///
/// # Safety
/// `p` and `out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_view_source(p: *mut c_void, view: i32, out: *mut c_void) {
    // SAFETY: initializes `SiftScopeGranSource` view wrapper.
    unsafe { sift_f2b_hook_view_source_init(p, view, out) };
}

/// Replaces `sift_f2s_absorbed_count` (`src/col/f2/scope/absorb.c`).
///
/// # Safety
/// `p` and `s` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_absorbed_count(
    p: *const c_void,
    s: *const c_void,
    g: u32,
) -> u32 {
    let mut n = 0u32;
    // SAFETY: queries absorbed row count (infallible).
    unsafe {
        let _ = sift_f2b_hook_absorbed_rows_get(p, s, g, &mut n);
    }
    n
}

/// Replaces `sift_f2s_absorbed_verify` (`src/col/f2/scope/absorb.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_absorbed_verify(
    index: *mut c_void,
    base: *mut c_void,
    m: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: verifies every absorbed row against base part deletion vectors.
            unsafe { sift_f2b_hook_absorbed_verify_run(index, base, m, eb) }
        })
    })
}

/* ---- 2. absorb_delta.c ---- */

/// Replaces `sift_f2s_patch_counted` (`src/col/f2/scope/absorb_delta.c`).
///
/// # Safety
/// All pointers must be valid (`at` may be null).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_patch_counted(
    p: *mut c_void,
    s: *mut c_void,
    g: u32,
    at: *const u16,
    n: u32,
    meas_mask: CSiftMeasMask,
    r: *mut c_void,
) {
    let mut base_meas = 0i32;
    let mut nc = 0u32;
    let mut cells_ptr: *const CSiftScopeAbsorbedCell = ptr::null();
    // SAFETY: reads absorbed cell slice for `(part_gen, g)` and base measure count.
    unsafe { sift_f2b_hook_patch_counted_info(p, s, g, &mut base_meas, &mut nc, &mut cells_ptr) };
    if nc == 0 {
        return;
    }
    // SAFETY: `cells_ptr` has `nc` elements.
    let cells = unsafe { slice::from_raw_parts(cells_ptr, nc as usize) };
    for m in 0..base_meas {
        if !meas_mask.test(m as u32) {
            continue;
        }
        let mut att = 0i16;
        let mut meas_ptr: *mut u64 = ptr::null_mut();
        let mut null_ptr: *mut u8 = ptr::null_mut();
        // SAFETY: reads delta attnum and measure/null output buffers.
        unsafe {
            sift_f2b_hook_patch_counted_meas_ptrs(p, r, m, &mut att, &mut meas_ptr, &mut null_ptr);
        }
        if meas_ptr.is_null() {
            continue;
        }
        let mut i = 0u32;
        for c in cells {
            if c.attnum != att {
                continue;
            }
            if !at.is_null() {
                while i < n {
                    // SAFETY: `i < n`.
                    if unsafe { *at.add(i as usize) } < c.row {
                        i += 1;
                    } else {
                        break;
                    }
                }
            } else {
                i = u32::from(c.row);
            }
            if i >= n {
                continue;
            }
            if !at.is_null() {
                // SAFETY: `i < n`.
                if unsafe { *at.add(i as usize) } != c.row {
                    continue;
                }
            }
            // SAFETY: `i < n` within measure buffers.
            unsafe {
                *null_ptr.add(i as usize) = u8::from((c.flags & SIFT_CDCOL_IS_NULL) != 0);
                *meas_ptr.add(i as usize) = c.val;
            }
        }
    }
}

/// Replaces `sift_f2s_gran_counted` (`src/col/f2/scope/absorb_delta.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_gran_counted(
    p: *mut c_void,
    s: *mut c_void,
    gm: *const c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: checks if granule patches match absorbed cells.
            unsafe { sift_f2b_hook_gran_counted_run(p, s, gm, ok_out, eb) }
        })
    })
}

/// Replaces `sift_f2s_absorb_deltas` (`src/col/f2/scope/absorb_delta.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_absorb_deltas(
    p: *mut c_void,
    a: *mut c_void,
    horizon: u64,
    hits: *mut CSiftScopeRowHits,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: absorbs settled plain-measure column deltas inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_absorb_deltas_run(p, a, horizon, hits, eb) }
        })
    })
}

/// Replaces `sift_f2s_diff_deltas` (`src/col/f2/scope/absorb_delta.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_diff_deltas(
    rel: *mut c_void,
    store: *const c_void,
    sc: *const c_void,
    old: *const c_void,
    mr: *const c_void,
    d: *mut CSiftF2PartDiff,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: appends partitions with unread settled column deltas into `d`.
            unsafe { sift_f2b_hook_diff_deltas_run(rel, store, sc, old, mr, d, eb) }
        })
    })
}

/// Replaces `sift_f2s_plan_deltas_unread` (`src/col/f2/scope/absorb_delta.c`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_plan_deltas_unread(
    base: *mut c_void,
    index: *mut c_void,
    meta: *const c_void,
    plan: *const c_void,
    min_absorb: u64,
    unread_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: checks plan partitions for unread deltas or absorbable deletes.
            unsafe {
                sift_f2b_hook_plan_deltas_unread_run(
                    base, index, meta, plan, min_absorb, unread_out, eb,
                )
            }
        })
    })
}
