//! Thin C-ABI FFI shims exposing `#![forbid(unsafe_code)]` column-delta
//! chain, directory, trail, placement, fold-digest, watch, and flush helpers
//! from `sift_table_f2::col_delta::{chain_ops, watch, fold_idx}` to the thin
//! PostgreSQL hooks in `src/table/f2/col_delta/*.c`.

use core::ffi::{c_int, c_void};

use crate::guard::{opt_slice, opt_slice_mut};
pub use crate::r3_tbl2_ffi::cd_xlog::CSiftColDeltaAnchor;
use sift_table_f2::col_delta::chain_ops::{self, McGenTracker, TidRemapMap};

/// C-ABI layout matching `Placed` (`src/table/f2/col_delta/fold_store.h`, 24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CPlaced {
    pub tid: u64,
    pub part_gen: u64,
    pub granule_id: u32,
    pub row: u16,
    pub pad: u16,
}

const _: () = assert!(core::mem::size_of::<CPlaced>() == 24);

/// Updates `anchor` in place for a CDDIR append to a PartTail page.
///
/// # Safety
/// `anchor` must be valid when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cddir_apply_tail_anchor(
    anchor: *mut CSiftColDeltaAnchor,
    dblk: u32,
    ntot: u32,
    rec_flags: u16,
    rec_min_xid: u64,
    rec_max_xid: u64,
) {
    // SAFETY: caller guarantees `anchor` is valid when non-null.
    let Some(a) = (unsafe { anchor.as_mut() }) else {
        return;
    };
    let upd = chain_ops::cddir_apply_tail_anchor(
        a.flags,
        a.min_xid,
        a.max_xid,
        dblk,
        ntot,
        rec_flags,
        rec_min_xid,
        rec_max_xid,
    );
    a.delta_head_blkno = upd.delta_head_blkno;
    a.npages = upd.npages;
    a.flags = upd.flags;
    a.min_xid = upd.min_xid;
    a.max_xid = upd.max_xid;
}

/// Returns writable byte room remaining on a column-delta data page.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_cd_page_append_room(page_flags: u16, page_used: u32) -> u32 {
    chain_ops::cd_page_append_room(page_flags, page_used)
}

/// Decides whether `disk_new_page` allocates from data FSM rather than meta FSM.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_disk_new_page_data_alloc(
    is_index: bool,
    total_bytes: u64,
    depth: u16,
    meta_has_spare: bool,
) -> bool {
    chain_ops::disk_new_page_use_data_alloc(is_index, total_bytes, depth, meta_has_spare)
}

/// Validates directory replacement bounds during `replace_segment`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_replace_segment_release_valid(
    nstruct_release: c_int,
    t_ndir: c_int,
    d_nreplace: c_int,
    replace_blk0: u32,
    dir_blk_at_ndir: u32,
) -> bool {
    chain_ops::replace_segment_release_valid(
        nstruct_release,
        t_ndir,
        d_nreplace,
        replace_blk0,
        dir_blk_at_ndir,
    )
}

/// Checks whether every `pre_live` generation is present in sorted `live`.
///
/// # Safety
/// Slices must be valid for their counts when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_all_gens_present_sorted(
    pre_live: *const u64,
    npre: c_int,
    live: *const u64,
    nlive: c_int,
) -> bool {
    // SAFETY: caller guarantees slices are readable for their counts.
    let (pre, lv) = unsafe {
        (
            opt_slice(pre_live, npre.max(0) as usize),
            opt_slice(live, nlive.max(0) as usize),
        )
    };
    chain_ops::all_gens_present_sorted(pre, lv)
}

/// Computes stage plan record flags (`SIFT_CDENT_FLAG_SUBXID | SIFT_CDENT_FLAG_NOOP`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_stage_plan_record_flags(
    plan_flags: u8,
    nest_level: c_int,
    nchanged: c_int,
) -> u8 {
    chain_ops::stage_plan_record_flags(plan_flags, nest_level, nchanged)
}

/// Opaque handle for O(1) fallback TID remapping (`cdf_table_fallback`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_tid_remap_new() -> *mut c_void {
    Box::into_raw(Box::new(TidRemapMap::new())).cast::<c_void>()
}

/// Frees a `TidRemapMap` handle.
///
/// # Safety
/// `ptr` must be null or returned by `sift_rs_tid_remap_new` and not yet freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_tid_remap_free(ptr: *mut c_void) {
    if !ptr.is_null() {
        // SAFETY: `ptr` was created by `Box::into_raw` in `sift_rs_tid_remap_new`.
        let _ = unsafe { Box::from_raw(ptr.cast::<TidRemapMap>()) };
    }
}

/// Resolves `orig_tid` through the remap table (returns `orig_tid` if unmapped).
///
/// # Safety
/// `ptr` must be null or a valid `TidRemapMap` handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_tid_remap_resolve(ptr: *const c_void, orig_tid: u64) -> u64 {
    // SAFETY: caller guarantees `ptr` is valid when non-null.
    unsafe { ptr.cast::<TidRemapMap>().as_ref() }.map_or(orig_tid, |m| m.resolve(orig_tid))
}

/// Records `orig_tid -> new_tid` in the remap table.
///
/// # Safety
/// `ptr` must be null or a valid `TidRemapMap` handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_tid_remap_record(ptr: *mut c_void, orig_tid: u64, new_tid: u64) {
    // SAFETY: caller guarantees `ptr` is valid when non-null.
    if let Some(m) = unsafe { ptr.cast::<TidRemapMap>().as_mut() } {
        m.record(orig_tid, new_tid);
    }
}

/// Opaque per-gen collector tracker for `sift_r3_mc_build_slot_try`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_mc_gens_new() -> *mut c_void {
    Box::into_raw(Box::new(McGenTracker::<*mut c_void>::new())).cast::<c_void>()
}

/// Looks up an existing collector for `part_gen` and updates its max `granule_id`.
/// Returns null if `part_gen` has not been inserted yet (non-throwing).
///
/// # Safety
/// `ptr` must be null or a valid tracker handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_mc_gens_find(
    ptr: *mut c_void,
    part_gen: u64,
    granule_id: u32,
) -> *mut c_void {
    // SAFETY: caller guarantees `ptr` is valid when non-null.
    let Some(tr) = (unsafe { ptr.cast::<McGenTracker<*mut c_void>>().as_mut() }) else {
        return core::ptr::null_mut();
    };
    tr.find_and_bump(part_gen, granule_id)
        .copied()
        .unwrap_or(core::ptr::null_mut())
}

/// Inserts a newly allocated collector for `(part_gen, granule_id)` (non-throwing).
///
/// # Safety
/// `ptr` must be a valid tracker handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_mc_gens_insert(
    ptr: *mut c_void,
    part_gen: u64,
    collector: *mut c_void,
    granule_id: u32,
) {
    // SAFETY: caller guarantees `ptr` is valid when non-null.
    if let Some(tr) = unsafe { ptr.cast::<McGenTracker<*mut c_void>>().as_mut() } {
        let _ = tr.get_or_insert(part_gen, granule_id, || collector);
    }
}

/// Copies tracked `(part_gen, collector, max_granule)` entries into caller arrays (up to `cap`)
/// without dropping the tracker.
///
/// # Safety
/// `ptr` and non-null output arrays must be valid for `cap` elements.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_mc_gens_snapshot(
    ptr: *const c_void,
    pg_out: *mut u64,
    col_out: *mut *mut c_void,
    mg_out: *mut u32,
    cap: c_int,
) -> c_int {
    let cap_n = cap.max(0) as usize;
    // SAFETY: caller guarantees `ptr` is valid when non-null and output slices have length `cap_n`.
    let (Some(tr), pgs, cols, mgs) = (unsafe {
        (
            ptr.cast::<McGenTracker<*mut c_void>>().as_ref(),
            opt_slice_mut(pg_out, cap_n),
            opt_slice_mut(col_out, cap_n),
            opt_slice_mut(mg_out, cap_n),
        )
    }) else {
        return 0;
    };
    let items = tr.as_slice();
    let n = items.len().min(pgs.len()).min(cols.len()).min(mgs.len());
    for i in 0..n {
        pgs[i] = items[i].0;
        cols[i] = items[i].1;
        mgs[i] = items[i].2;
    }
    n as c_int
}

/// Frees a `McGenTracker` handle (callers release individual collectors in C).
///
/// # Safety
/// `ptr` must be null or returned by `sift_rs_mc_gens_new` and not yet freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_mc_gens_free(ptr: *mut c_void) {
    if !ptr.is_null() {
        // SAFETY: `ptr` was allocated by `sift_rs_mc_gens_new`.
        let _ = unsafe { Box::from_raw(ptr.cast::<McGenTracker<*mut c_void>>()) };
    }
}

/// Returns the number of tracked generations in `ptr`.
///
/// # Safety
/// `ptr` must be null or a valid tracker handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_mc_gens_len(ptr: *const c_void) -> c_int {
    // SAFETY: caller guarantees `ptr` is valid when non-null.
    unsafe { ptr.cast::<McGenTracker<*mut c_void>>().as_ref() }.map_or(0, |t| t.len() as c_int)
}
