//! Direct C-ABI entrypoints for F2 lazy TupleTableSlot, point/index fetch,
//! VACUUM, and vacuum spool runs (`sift_f2_slot_*`, `sift_tbl_f2_*`, `sift_vac_*`).

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::ffi::CItemPointerData;

use crate::f2::api_dml_scan::item_ptr_bound_pack;
use sift_pg_core::sys::common::CFullTransactionId;

use crate::pg_leaf::slot_fetch::fetch_rel;

/* ---- lazy TupleTableSlot ---- */

/// Direct C-ABI entrypoint `sift_f2_slot_patch_datum`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_slot_patch_datum(
    store: *const crate::types::CSiftF2Store,
    att: *mut c_void,
    kind: c_int,
    scale: u8,
    patch: *const c_void,
    cx: *mut c_void,
) -> usize {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        crate::common::tbl_pg_out(ptr::null_mut(), 0usize, |out| {
            crate::f2::slot_fetch::sift_rs_f2_slot_patch_datum(
                store, att, kind, scale, patch, cx, out,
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
    slot: *mut sift_abi::HostSlot,
    attnum: c_int,
    isnull: *mut bool,
) -> usize {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        crate::common::tbl_pg_out(ptr::null_mut(), 0usize, |out| {
            crate::pg_leaf::slot_fetch::sl_getattr_single_try(slot.cast(), attnum, isnull, out)
        })
    }
}

/* ---- index / point fetch ---- */

/// Normalized C-ABI target for PG17/18/19 `sift_tbl_f2_index_fetch_begin`.
///
/// # Safety
/// `rel` must be a valid PostgreSQL `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_index_fetch_begin_rs(
    rel: *mut sift_abi::HostRel,
) -> *mut c_void {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        crate::common::tbl_pg_out(rel, ptr::null_mut(), |out| {
            crate::pg_leaf::slot_fetch::ft_index_begin_try(rel, out)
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
        let rel = fetch_rel(data);
        crate::common::tbl_pg_void(rel.cast(), || {
            crate::pg_leaf::slot_fetch::ft_index_reset_try(data)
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
        let rel = fetch_rel(data);
        crate::common::tbl_pg_void(rel.cast(), || {
            crate::pg_leaf::slot_fetch::ft_index_end_try(data)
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
    snap: *mut sift_abi::HostSnap,
    vblock: u32,
    offmask: *mut u64,
) -> c_int {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        let rel = fetch_rel(data);
        crate::common::tbl_pg_out(rel.cast(), 0, |out| {
            crate::pg_leaf::slot_fetch::ft_filter_page_try(data, snap.cast(), vblock, offmask, out)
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
    snap: *mut sift_abi::HostSnap,
    slot: *mut sift_abi::HostSlot,
    call_again: *mut bool,
    all_dead: *mut bool,
) -> bool {
    // SAFETY: packs TID and invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        let rel = fetch_rel(scan);
        let packed = item_ptr_bound_pack(*tid);
        crate::common::tbl_pg_out(rel.cast(), false, |out| {
            crate::f2::slot_fetch::sift_rs_tbl_f2_index_fetch_tuple(
                scan, packed, snap, slot, call_again, all_dead, out,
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
        let rel = fetch_rel(scan);
        let packed = item_ptr_bound_pack(*tid);
        crate::common::tbl_pg_out(rel.cast(), 0u64, |out| {
            crate::pg_leaf::slot_fetch::ft_fetch_order_try(scan, packed, out)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_store_locked_row`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_tbl_f2_store_locked_row(
    rel: *mut sift_abi::HostRel,
    store: *mut crate::types::CSiftF2Store,
    loc: *mut c_void,
    slot: *mut sift_abi::HostSlot,
) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        crate::common::tbl_pg_out(rel, false, |out| {
            crate::f2::slot_fetch::sift_rs_tbl_f2_store_locked_row(rel, store, loc, slot, out)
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
pub unsafe extern "C" fn sift_tbl_f2_vacuum_dead_tids(
    vc: *mut c_void,
    tids: *const u64,
    ntids: u32,
) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        crate::common::tbl_pg_void(ptr::null_mut(), || {
            crate::pg_leaf::vac::vac_dead_tids_try(vc, tids, ntids)
        })
    }
}

/// Direct C-ABI entrypoint `sift_vac_compact_chunks`.
///
/// # Safety
/// All required pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_vac_compact_chunks(
    rel: *mut sift_abi::HostRel,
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
        sift_pg_base::pg::frame::pg_result(rel, || {
            crate::pg_leaf::vac::vac_compact_chunks_try(
                rel.cast(),
                store,
                entry,
                parts,
                np,
                gens,
                ngens,
                keep_dead,
                oldest.value,
                rewrite_left,
            )
        })
    }
}

/// Direct C-ABI runner for `sift_vac_stage`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_vac_stage_run_c(
    rel: *mut sift_abi::HostRel,
    ctx: *mut c_void,
    left: *mut u64,
    plan: *mut bool,
    deferred: *mut bool,
) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        crate::common::tbl_pg_out(rel, false, |out| {
            crate::f2::vacuum::sift_rs_vac_stage_run(ctx, left, plan, deferred, out)
        })
    }
}

/// Direct C-ABI runner for `sift_vac_settle`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_vac_settle_run_c(
    rel: *mut sift_abi::HostRel,
    ctx: *mut c_void,
    keep_dead: bool,
    left: *mut u64,
) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        crate::common::tbl_pg_out(rel, false, |out| {
            crate::f2::vacuum::sift_rs_vac_settle_run(ctx, keep_dead, left, out)
        })
    }
}

/// Direct C-ABI runner for `sift_tbl_f2_relation_vacuum` / `sift_tbl_f2_vacuum`.
///
/// # Safety
/// `rel` and `ctx` must be valid pointers.
pub unsafe extern "C" fn sift_tbl_f2_vacuum_run_c(rel: *mut sift_abi::HostRel, ctx: *mut c_void) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe { crate::common::tbl_pg_void(rel, || crate::f2::vacuum::sift_rs_tbl_f2_vacuum_run(ctx)) }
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
        crate::common::tbl_pg_out(ptr::null_mut(), ptr::null_mut(), |out| {
            crate::f2::vac_dml_scan::sift_rs_f2_vac_runs_finish(
                pool, file0, file1, runs_n, by_key, mixed, item_size, out,
            )
        })
    }
}
