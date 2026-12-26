//! Direct C-ABI entrypoints for F2 lazy TupleTableSlot, point/index fetch,
//! VACUUM, and vacuum spool runs (`sift_f2_slot_*`, `sift_tbl_f2_*`, `sift_vac_*`).

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::ffi::CItemPointerData;

use crate::common::{rs_out, rs_void};
use crate::f2::api_dml_scan::item_ptr_bound_pack;
use sift_pg_core::sys::common::CFullTransactionId;

use crate::pg_leaf::slot_fetch::fetch_rel as sift_pg_tbl_fetch_rel;

/* ---- lazy TupleTableSlot ---- */

/// Direct C-ABI entrypoint `sift_f2_slot_patch_datum`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_slot_patch_datum(
    store: *const c_void,
    att: *mut c_void,
    kind: c_int,
    scale: u8,
    patch: *const c_void,
    cx: *mut c_void,
) -> usize {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_out(ptr::null_mut(), 0usize, |out, eb| {
            crate::f2::slot_fetch::sift_rs_f2_slot_patch_datum(
                store, att, kind, scale, patch, cx, out, eb,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_f2_slot_getattr_single`.
///
/// # Safety
/// `slot` and `isnull` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_slot_getattr_single(
    slot: *mut c_void,
    attnum: c_int,
    isnull: *mut bool,
) -> usize {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_out(ptr::null_mut(), 0usize, |out, eb| {
            crate::f2::slot_fetch::sift_rs_f2_slot_getattr_single(slot, attnum, isnull, out, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_f2_slot_store`.
///
/// # Safety
/// All required pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2_slot_store(
    slot: *mut c_void,
    rel: *mut c_void,
    store: *mut c_void,
    gb: *mut c_void,
    row: u16,
    map: *mut c_void,
    gm: *const c_void,
    rowcx: *mut c_void,
    frames: *mut *mut c_void,
) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_void(rel, |eb| {
            crate::f2::slot_fetch::sift_rs_f2_slot_store(
                slot, rel, store, gb, row, map, gm, rowcx, frames, eb,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_f2_slot_store_packed`.
///
/// # Safety
/// All required pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2_slot_store_packed(
    slot: *mut c_void,
    rel: *mut c_void,
    store: *mut c_void,
    pin: *mut c_void,
    granule_id: u32,
    row: u16,
    blk: *const c_void,
    blk_row: u32,
    tid: u64,
    gb: *mut c_void,
    map: *mut c_void,
    gm: *const c_void,
    rowcx: *mut c_void,
) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_void(rel, |eb| {
            crate::f2::slot_fetch::sift_rs_f2_slot_store_packed(
                slot, rel, store, pin, granule_id, row, blk, blk_row, tid, gb, map, gm, rowcx, eb,
            )
        })
    }
}

/* ---- index / point fetch ---- */

/// Direct C-ABI entrypoint `sift_tbl_f2_flush_host_pending`.
///
/// # Safety
/// `rel` must be a valid PostgreSQL `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_flush_host_pending(rel: *mut c_void) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_out(rel, false, |out, eb| {
            crate::f2::slot_fetch::sift_rs_tbl_f2_flush_host_pending(rel, out, eb)
        })
    }
}

/// Normalized C-ABI target for PG17/18/19 `sift_tbl_f2_index_fetch_begin`.
///
/// # Safety
/// `rel` must be a valid PostgreSQL `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_index_fetch_begin_rs(rel: *mut c_void) -> *mut c_void {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_out(rel, ptr::null_mut(), |out, eb| {
            crate::f2::slot_fetch::sift_rs_tbl_f2_index_fetch_begin(rel, out, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_index_fetch_reset`.
///
/// # Safety
/// `data` must be a valid `IndexFetchTableData`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_index_fetch_reset(data: *mut c_void) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        let rel = sift_pg_tbl_fetch_rel(data);
        rs_void(rel, |eb| {
            crate::f2::slot_fetch::sift_rs_tbl_f2_index_fetch_reset(data, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_index_fetch_end`.
///
/// # Safety
/// `data` must be a valid `IndexFetchTableData`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_index_fetch_end(data: *mut c_void) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        let rel = sift_pg_tbl_fetch_rel(data);
        rs_void(rel, |eb| {
            crate::f2::slot_fetch::sift_rs_tbl_f2_index_fetch_end(data, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_fetch_filter_page`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_fetch_filter_page(
    data: *mut c_void,
    snap: *mut c_void,
    vblock: u32,
    offmask: *mut u64,
) -> c_int {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        let rel = sift_pg_tbl_fetch_rel(data);
        rs_out(rel, 0, |out, eb| {
            crate::f2::slot_fetch::sift_rs_tbl_f2_fetch_filter_page(
                data, snap, vblock, offmask, out, eb,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_index_fetch_tuple`.
///
/// # Safety
/// All required pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_index_fetch_tuple(
    scan: *mut c_void,
    tid: *const CItemPointerData,
    snap: *mut c_void,
    slot: *mut c_void,
    call_again: *mut bool,
    all_dead: *mut bool,
) -> bool {
    // SAFETY: packs TID and invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        let rel = sift_pg_tbl_fetch_rel(scan);
        let packed = item_ptr_bound_pack(*tid);
        rs_out(rel, false, |out, eb| {
            crate::f2::slot_fetch::sift_rs_tbl_f2_index_fetch_tuple(
                scan, packed, snap, slot, call_again, all_dead, out, eb,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_fetch_order`.
///
/// # Safety
/// `scan` and `tid` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_fetch_order(
    scan: *mut c_void,
    tid: *const CItemPointerData,
) -> u64 {
    // SAFETY: packs TID and invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        let rel = sift_pg_tbl_fetch_rel(scan);
        let packed = item_ptr_bound_pack(*tid);
        rs_out(rel, 0u64, |out, eb| {
            crate::f2::slot_fetch::sift_rs_tbl_f2_fetch_order(scan, packed, out, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_tuple_fetch_row_version`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_tuple_fetch_row_version(
    rel: *mut c_void,
    tid: *const CItemPointerData,
    snap: *mut c_void,
    slot: *mut c_void,
) -> bool {
    // SAFETY: packs TID and invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        let packed = item_ptr_bound_pack(*tid);
        rs_out(rel, false, |out, eb| {
            crate::f2::slot_fetch::sift_rs_tbl_f2_tuple_fetch_row_version(
                rel, packed, snap, slot, out, eb,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_store_locked_row`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_store_locked_row(
    rel: *mut c_void,
    store: *mut c_void,
    loc: *mut c_void,
    slot: *mut c_void,
) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_out(rel, false, |out, eb| {
            crate::f2::slot_fetch::sift_rs_tbl_f2_store_locked_row(rel, store, loc, slot, out, eb)
        })
    }
}

/* ---- vacuum & vacuum runs ---- */

/// Direct C-ABI entrypoint `sift_vac_needs_compaction`.
///
/// # Safety
/// `d` must be a valid `SiftPartDesc` pointer.
pub unsafe extern "C" fn sift_vac_needs_compaction(
    d: *const c_void,
    target: CFullTransactionId,
    dead_scale: f64,
    keep_dead: bool,
) -> bool {
    // SAFETY: forwards to infallible Rust predicate.
    unsafe {
        crate::f2::vacuum::sift_rs_vac_needs_compaction(d, target.value, dead_scale, keep_dead)
    }
}

/// Direct C-ABI entrypoint `sift_vac_part_mem`.
///
/// # Safety
/// `d` must be a valid `SiftPartDesc` pointer.
pub unsafe extern "C" fn sift_vac_part_mem(d: *const c_void) -> u64 {
    // SAFETY: forwards to infallible Rust estimator.
    unsafe { crate::f2::vacuum::sift_rs_vac_part_mem(d) }
}

/// Direct C-ABI entrypoint `sift_vac_cutoff_fx`.
pub extern "C" fn sift_vac_cutoff_fx(next: CFullTransactionId, xid: u32) -> CFullTransactionId {
    CFullTransactionId {
        value: crate::f2::vacuum::sift_rs_vac_cutoff_fx(next.value, xid),
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_vacuum_dead_tids`.
///
/// # Safety
/// `vc` and `tids` (when `ntids > 0`) must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_vacuum_dead_tids(
    vc: *mut c_void,
    tids: *const u64,
    ntids: u32,
) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_void(ptr::null_mut(), |eb| {
            crate::f2::vacuum::sift_rs_tbl_f2_vacuum_dead_tids(vc, tids, ntids, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_vac_compact_chunks`.
///
/// # Safety
/// All required pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_vac_compact_chunks(
    rel: *mut c_void,
    store: *mut c_void,
    entry: *const c_void,
    parts: *const c_void,
    np: c_int,
    gens: *const u64,
    ngens: c_int,
    keep_dead: bool,
    oldest: CFullTransactionId,
    rewrite_left: *mut u64,
) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_void(rel, |eb| {
            crate::f2::vacuum::sift_rs_vac_compact_chunks(
                rel,
                store,
                entry,
                parts,
                np,
                gens,
                ngens,
                keep_dead,
                oldest.value,
                rewrite_left,
                eb,
            )
        })
    }
}

/// Direct C-ABI runner for `sift_vac_stage`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_vac_stage_run_c(
    rel: *mut c_void,
    ctx: *mut c_void,
    left: *mut u64,
    plan: *mut bool,
    deferred: *mut bool,
) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_out(rel, false, |out, eb| {
            crate::f2::vacuum::sift_rs_vac_stage_run(ctx, left, plan, deferred, out, eb)
        })
    }
}

/// Direct C-ABI runner for `sift_vac_settle`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_vac_settle_run_c(
    rel: *mut c_void,
    ctx: *mut c_void,
    keep_dead: bool,
    left: *mut u64,
) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_out(rel, false, |out, eb| {
            crate::f2::vacuum::sift_rs_vac_settle_run(ctx, keep_dead, left, out, eb)
        })
    }
}

/// Direct C-ABI runner for `sift_tbl_f2_relation_vacuum` / `sift_tbl_f2_vacuum`.
///
/// # Safety
/// `rel` and `ctx` must be valid pointers.
pub unsafe extern "C" fn sift_tbl_f2_vacuum_run_c(rel: *mut c_void, ctx: *mut c_void) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_void(rel, |eb| {
            crate::f2::vacuum::sift_rs_tbl_f2_vacuum_run(ctx, eb)
        })
    }
}

/// Direct C-ABI runner for `sift_vac_runs_finish`.
///
/// # Safety
/// All required pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_vac_runs_finish_rs(
    pool: *mut c_void,
    file0: *mut c_void,
    file1: *mut c_void,
    runs_n: u32,
    by_key: bool,
    mixed: bool,
    item_size: usize,
) -> *mut c_void {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            crate::f2::vac_dml_scan::sift_rs_f2_vac_runs_finish(
                pool, file0, file1, runs_n, by_key, mixed, item_size, out, eb,
            )
        })
    }
}
