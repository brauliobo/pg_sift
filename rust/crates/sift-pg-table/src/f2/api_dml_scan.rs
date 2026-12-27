//! Direct C-ABI entrypoints for F2 table AM lifecycle, DML, scan pruning,
//! parallel scan, and table scans (`sift_tbl_f2_*`).

use core::ffi::{c_char, c_int, c_void};

use sift_abi::ffi::CItemPointerData;

use crate::common::rs_void;
use crate::f2::scan_prune::CScanRoot;

#[inline]
pub fn item_ptr_bound_pack(t: CItemPointerData) -> u64 {
    (u64::from(t.block()) << 16) | u64::from(t.ip_posid)
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftStageBy {
    pub xid: u32,
    pub cid: u32,
    pub sub: u32,
    pub provisional: bool,
    pub unchanged: bool,
    pub _pad: [u8; 2],
    pub row_bounds: *const c_void,
}

use crate::pg_leaf::aux::scan_rel as sift_pg_tbl_scan_rel;
use crate::pg_leaf::dml::dml_rel_ctx;

/* ---- table AM lifecycle ---- */

/// Direct C-ABI entrypoint `sift_tbl_f2_relation_set_new_filelocator`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_relation_set_new_filelocator(
    rel: *mut c_void,
    newloc: *const c_void,
    persistence: c_char,
    freeze_xid: *mut u32,
    minmulti: *mut u32,
) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        crate::common::tbl_pg_void(rel, || {
            crate::am::am_entry::sift_rs_tbl_f2_relation_set_new_filelocator(
                rel,
                newloc,
                persistence,
                freeze_xid,
                minmulti,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_relation_nontransactional_truncate`.
///
/// # Safety
/// `rel` must be a valid PostgreSQL `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_relation_nontransactional_truncate(rel: *mut c_void) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe { crate::common::tbl_pg_void(rel, || crate::pg_leaf::am::am_truncate_try(rel)) }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_relation_copy_data`.
///
/// # Safety
/// `rel` and `newloc` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_relation_copy_data(rel: *mut c_void, newloc: *const c_void) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe { crate::common::tbl_pg_void(rel, || crate::pg_leaf::am::am_copy_data_try(rel, newloc)) }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_relation_estimate_size`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_relation_estimate_size(
    rel: *mut c_void,
    attr_widths: *mut i32,
    pages: *mut u32,
    tuples: *mut f64,
    allvisfrac: *mut f64,
) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        crate::common::tbl_pg_void(rel, || {
            crate::pg_leaf::am::am_estimate_size_try(rel, attr_widths, pages, tuples, allvisfrac)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_rewrite_rows`.
///
/// # Safety
/// `old_tbl` and `new_tbl` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_rewrite_rows(
    old_tbl: *mut c_void,
    new_tbl: *mut c_void,
    oldest: u32,
) -> f64 {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        crate::common::tbl_pg_out(old_tbl, 0.0f64, |out| {
            crate::pg_leaf::am::am_rewrite_rows_try(old_tbl, new_tbl, oldest, out)
        })
    }
}

/// Normalized C-ABI target for PG17/18/19 `sift_tbl_f2_relation_copy_for_cluster`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_tbl_f2_copy_for_cluster_rs(
    old_tbl: *mut c_void,
    new_tbl: *mut c_void,
    oldest: u32,
    xid_cutoff: *mut u32,
    multi_cutoff: *mut u32,
    num_tuples: *mut f64,
    tups_vac: *mut f64,
    tups_dead: *mut f64,
) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        crate::common::tbl_pg_void(old_tbl, || {
            crate::pg_leaf::am::am_copy_for_cluster_try(
                old_tbl,
                new_tbl,
                oldest,
                xid_cutoff,
                multi_cutoff,
                num_tuples,
                tups_vac,
                tups_dead,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_index_build_range_scan`.
///
/// # Safety
/// All required pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_tbl_f2_index_build_range_scan(
    tbl: *mut c_void,
    idx: *mut c_void,
    info: *mut c_void,
    allow_sync: bool,
    _anyvisible: bool,
    progress: bool,
    start_blk: u32,
    numblks: u32,
    cb: *const c_void,
    cb_state: *mut c_void,
    scan: *mut c_void,
) -> f64 {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        crate::common::tbl_pg_out(tbl, 0.0f64, |out| {
            crate::pg_leaf::am::am_index_build_try(
                tbl, idx, info, allow_sync, progress, start_blk, numblks, cb, cb_state, scan, out,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_index_validate_scan`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_index_validate_scan(
    tbl: *mut c_void,
    idx: *mut c_void,
    info: *mut c_void,
    snap: *mut c_void,
    state: *mut c_void,
) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_void(tbl, |eb| {
            crate::am::am_entry::sift_rs_tbl_f2_index_validate_scan(tbl, idx, info, snap, state, eb)
        })
    }
}

/* ---- DML ---- */

/// Direct C-ABI entrypoint `sift_tbl_f2_tid_ensure`.
///
/// # Safety
/// `rel` and `store` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_tid_ensure(rel: *mut c_void, store: *mut c_void, nrows: u64) {
    // SAFETY: reads relation context and invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        let (mut relid, mut sub, mut is_temp, mut vm_rmgr) = (0u32, 0u32, false, false);
        dml_rel_ctx(rel, &mut relid, &mut sub, &mut is_temp, &mut vm_rmgr);
        crate::common::tbl_pg_void(rel, || {
            crate::f2::dml::sift_rs_tbl_f2_tid_ensure(
                rel, relid, sub, is_temp, vm_rmgr, store, nrows,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_publish_staged`.
///
/// # Safety
/// `rel` and `store` must be valid pointers.
pub unsafe fn sift_tbl_f2_publish_staged(
    rel: *mut c_void,
    store: *mut c_void,
    tid: u64,
    by: CSiftStageBy,
    token: u32,
) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        crate::common::tbl_pg_void(rel, || {
            crate::pg_leaf::dml::dml_publish_staged_try(
                rel,
                store,
                tid,
                (&raw const by).cast(),
                token,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_tuple_insert`.
///
/// # Safety
/// `rel` and `slot` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_tuple_insert(
    rel: *mut c_void,
    slot: *mut c_void,
    cid: u32,
    options: c_int,
    _bistate: *mut c_void,
) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        crate::common::tbl_pg_void(rel, || {
            crate::pg_leaf::dml::dml_tuple_insert_try(rel, slot, cid, options)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_multi_insert`.
///
/// # Safety
/// `rel` and `slots` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_multi_insert(
    rel: *mut c_void,
    slots: *mut *mut c_void,
    nslots: c_int,
    cid: u32,
    options: c_int,
    _bistate: *mut c_void,
) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        crate::common::tbl_pg_void(rel, || {
            crate::pg_leaf::dml::dml_multi_insert_try(rel, slots, nslots, cid, options)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_finish_bulk_insert`.
///
/// # Safety
/// `rel` must be a valid pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_finish_bulk_insert(rel: *mut c_void, _options: c_int) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe { crate::common::tbl_pg_void(rel, || crate::pg_leaf::dml::dml_finish_bulk_try(rel)) }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_tuple_insert_speculative`.
///
/// # Safety
/// `rel` and `slot` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_tuple_insert_speculative(
    rel: *mut c_void,
    slot: *mut c_void,
    cid: u32,
    _options: c_int,
    _bistate: *mut c_void,
    token: u32,
) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        crate::common::tbl_pg_void(rel, || {
            crate::pg_leaf::dml::dml_insert_spec_try(rel, slot, cid, token)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_tuple_complete_speculative`.
///
/// # Safety
/// `rel` and `slot` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_tuple_complete_speculative(
    rel: *mut c_void,
    slot: *mut c_void,
    _token: u32,
    succeeded: bool,
) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        crate::common::tbl_pg_void(rel, || {
            crate::pg_leaf::dml::dml_complete_spec_try(rel, slot, succeeded)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_fetch_row_scoped`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_fetch_row_scoped(
    rel: *mut c_void,
    tid: *mut c_void,
    snap: *mut c_void,
    slot: *mut c_void,
) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        crate::common::tbl_pg_out(rel, false, |out| {
            crate::pg_leaf::dml::dml_fetch_row_scoped_try(rel, tid, snap, slot, out)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_tuple_delete`.
///
/// # Safety
/// All required pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_tbl_f2_tuple_delete(
    rel: *mut c_void,
    tid: *mut c_void,
    cid: u32,
    snap: *mut c_void,
    cross: *mut c_void,
    wait: bool,
    tmfd: *mut c_void,
    moving: bool,
) -> c_int {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        crate::common::tbl_pg_val(rel, || {
            crate::pg_leaf::dml::dml_tuple_delete_try(
                rel, tid, cid, snap, cross, wait, tmfd, moving,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_tuple_update`.
///
/// # Safety
/// All required pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_tbl_f2_tuple_update(
    rel: *mut c_void,
    otid: *mut c_void,
    slot: *mut c_void,
    cid: u32,
    snap: *mut c_void,
    cross: *mut c_void,
    wait: bool,
    tmfd: *mut c_void,
    lockmode: *mut c_int,
    upd_idx: *mut c_int,
) -> c_int {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        crate::common::tbl_pg_val(rel, || {
            crate::pg_leaf::dml::dml_tuple_update_try(
                rel, otid, slot, cid, snap, cross, wait, tmfd, lockmode, upd_idx,
            )
        })
    }
}

/* ---- scan prune & parallel helpers ---- */

/// Direct C-ABI entrypoint `sift_tbl_f2_prune_part`.
///
/// # Safety
/// `p` and `d` must be valid pointers (or null for `p`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_prune_part(
    p: *const c_void,
    has_col_delta: bool,
    d: *const c_void,
) -> bool {
    // SAFETY: forwards to infallible Rust pruner.
    unsafe { crate::f2::scan_prune::sift_rs_tbl_f2_prune_part(p, has_col_delta, d) }
}

/// Direct C-ABI entrypoint `sift_scan_freeze_parts`.
///
/// # Safety
/// `par` and `view` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scan_freeze_parts(par: *mut c_void, view: *const c_void, end: usize) {
    // SAFETY: forwards to infallible Rust freezer.
    unsafe { crate::f2::scan_prune::sift_rs_scan_freeze_parts(par, view, end) }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_parallelscan_reinitialize`.
///
/// # Safety
/// `pscan` must be a valid `ParallelTableScanDesc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_parallelscan_reinitialize(
    _rel: *mut c_void,
    pscan: *mut c_void,
) {
    // SAFETY: forwards to infallible Rust reinitializer.
    unsafe { crate::f2::scan_prune::sift_rs_tbl_f2_parallelscan_reinitialize(pscan) }
}

/// Direct C-ABI entrypoint `sift_scan_next_partition`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scan_next_partition(
    rel: *mut c_void,
    root: CScanRoot,
    cursor: *mut c_void,
    work: *mut c_void,
) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        crate::common::tbl_pg_out(rel, false, |out| {
            crate::pg_leaf::scan_prune::sp_next_partition_try(rel, root, cursor, work, out)
        })
    }
}

/* ---- scan entrypoints ---- */

/// Direct C-ABI entrypoint `sift_tbl_f2_parallelscan_estimate`.
///
/// # Safety
/// `rel` must be a valid pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_parallelscan_estimate(rel: *mut c_void) -> usize {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe { crate::common::tbl_pg_val(rel, || crate::pg_leaf::scan::sc_par_estimate_try(rel)) }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_parallelscan_initialize`.
///
/// # Safety
/// `rel` and `pscan` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_parallelscan_initialize(
    rel: *mut c_void,
    pscan: *mut c_void,
) -> usize {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe { crate::common::tbl_pg_val(rel, || crate::pg_leaf::scan::sc_par_init_try(rel, pscan)) }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_scan_begin`.
///
/// # Safety
/// All required pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_scan_begin(
    rel: *mut c_void,
    snap: *mut c_void,
    nkeys: c_int,
    key: *mut c_void,
    pscan: *mut c_void,
    flags: u32,
) -> *mut c_void {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        crate::common::tbl_pg_ptr(rel, || {
            crate::pg_leaf::scan::sc_begin_try(rel, snap, nkeys, key, pscan, flags)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_scan_end`.
///
/// # Safety
/// `scan` must be a valid `TableScanDesc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_scan_end(scan: *mut c_void) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        let rel = sift_pg_tbl_scan_rel(scan);
        crate::common::tbl_pg_void(rel, || crate::pg_leaf::scan::sc_end_try(scan))
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_scan_rescan`.
///
/// # Safety
/// `scan` must be a valid `TableScanDesc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_scan_rescan(
    scan: *mut c_void,
    _key: *mut c_void,
    _set_params: bool,
    _allow_strat: bool,
    _allow_sync: bool,
    _allow_pagemode: bool,
) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        let rel = sift_pg_tbl_scan_rel(scan);
        crate::common::tbl_pg_void(rel, || crate::pg_leaf::scan::sc_rescan_try(scan))
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_scan_getnextslot`.
///
/// # Safety
/// `scan` and `slot` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_scan_getnextslot(
    scan: *mut c_void,
    dir: c_int,
    slot: *mut c_void,
) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        let rel = sift_pg_tbl_scan_rel(scan);
        crate::common::tbl_pg_val(rel, || crate::pg_leaf::scan::sc_next_try(scan, dir, slot))
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_scan_set_tidrange`.
///
/// # Safety
/// `scan`, `mintid`, and `maxtid` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_scan_set_tidrange(
    scan: *mut c_void,
    mintid: *const CItemPointerData,
    maxtid: *const CItemPointerData,
) {
    // SAFETY: packs bounds and invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        let rel = sift_pg_tbl_scan_rel(scan);
        let mn = item_ptr_bound_pack(*mintid);
        let mx = item_ptr_bound_pack(*maxtid);
        crate::common::tbl_pg_void(rel, || {
            crate::pg_leaf::scan::sc_set_tidrange_try(scan, mn, mx)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_scan_getnextslot_tidrange`.
///
/// # Safety
/// `scan` and `slot` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_scan_getnextslot_tidrange(
    scan: *mut c_void,
    dir: c_int,
    slot: *mut c_void,
) -> bool {
    // SAFETY: delegates directly to `sift_tbl_f2_scan_getnextslot`.
    unsafe { sift_tbl_f2_scan_getnextslot(scan, dir, slot) }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_scan_analyze_next_block`.
///
/// # Safety
/// `scan` and `stream` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_scan_analyze_next_block(
    scan: *mut c_void,
    stream: *mut c_void,
) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        let rel = sift_pg_tbl_scan_rel(scan);
        crate::common::tbl_pg_val(rel, || {
            crate::pg_leaf::scan::sc_analyze_next_block_try(scan, stream)
        })
    }
}

/// Normalized C-ABI target for PG17/18/19 `sift_tbl_f2_scan_analyze_next_tuple`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_scan_analyze_next_tuple_rs(
    scan: *mut c_void,
    liverows: *mut f64,
    deadrows: *mut f64,
    slot: *mut c_void,
) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        let rel = sift_pg_tbl_scan_rel(scan);
        crate::common::tbl_pg_val(rel, || {
            crate::pg_leaf::scan::sc_analyze_next_tuple_try(scan, liverows, deadrows, slot)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_tuple_tid_valid`.
///
/// # Safety
/// `scan` and `tid` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_tuple_tid_valid(
    scan: *mut c_void,
    tid: *const CItemPointerData,
) -> bool {
    // SAFETY: unpacks block/offset and invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        let rel = sift_pg_tbl_scan_rel(scan);
        let t = *tid;
        crate::common::tbl_pg_val(rel, || {
            crate::pg_leaf::scan::sc_tid_valid_try(scan, t.block(), t.ip_posid)
        })
    }
}
