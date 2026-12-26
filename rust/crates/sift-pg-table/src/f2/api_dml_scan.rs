//! Direct C-ABI entrypoints for F2 table AM lifecycle, DML, scan pruning,
//! parallel scan, and table scans (`sift_tbl_f2_*`).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::ffi::CItemPointerData;

use crate::common::{rs_out, rs_void};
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
use crate::pg_leaf::dml::dml_rel_ctx as sift_pg_tbl_dml_rel_ctx;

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
        rs_void(rel, |eb| {
            crate::am::am_entry::sift_rs_tbl_f2_relation_set_new_filelocator(
                rel,
                newloc,
                persistence,
                freeze_xid,
                minmulti,
                eb,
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
    unsafe {
        rs_void(rel, |eb| {
            crate::am::am_entry::sift_rs_tbl_f2_relation_truncate(rel, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_relation_copy_data`.
///
/// # Safety
/// `rel` and `newloc` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_relation_copy_data(rel: *mut c_void, newloc: *const c_void) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_void(rel, |eb| {
            crate::am::am_entry::sift_rs_tbl_f2_relation_copy_data(rel, newloc, eb)
        })
    }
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
        rs_void(rel, |eb| {
            crate::am::am_entry::sift_rs_tbl_f2_relation_estimate_size(
                rel,
                attr_widths,
                pages,
                tuples,
                allvisfrac,
                eb,
            )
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
        rs_out(old_tbl, 0.0f64, |out, eb| {
            crate::am::am_entry::sift_rs_tbl_f2_rewrite_rows(old_tbl, new_tbl, oldest, out, eb)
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
        rs_void(old_tbl, |eb| {
            crate::am::am_entry::sift_rs_tbl_f2_relation_copy_for_cluster(
                old_tbl,
                new_tbl,
                oldest,
                xid_cutoff,
                multi_cutoff,
                num_tuples,
                tups_vac,
                tups_dead,
                eb,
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
        rs_out(tbl, 0.0f64, |out, eb| {
            crate::am::am_entry::sift_rs_tbl_f2_index_build_range_scan(
                tbl, idx, info, allow_sync, progress, start_blk, numblks, cb, cb_state, scan, out,
                eb,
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

/// Direct C-ABI entrypoint `sift_tbl_f2_stage_bulk`.
///
/// # Safety
/// `rel` and `store` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_stage_bulk(
    rel: *mut c_void,
    store: *mut c_void,
) -> *mut c_void {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_out(rel, ptr::null_mut(), |out, eb| {
            crate::f2::dml::sift_rs_tbl_f2_stage_bulk(rel, store, out, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_bulk_insert`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_bulk_insert(
    rel: *mut c_void,
    store: *mut c_void,
    slots: *mut *mut c_void,
    nslots: c_int,
    cid: u32,
    frozen: bool,
) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_void(rel, |eb| {
            crate::f2::dml::sift_rs_tbl_f2_bulk_insert(rel, store, slots, nslots, cid, frozen, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_tid_next`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_tid_next(
    rel: *mut c_void,
    store: *mut c_void,
    tid: *mut c_void,
) {
    // SAFETY: reads relation context and invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        let (mut relid, mut sub, mut is_temp, mut vm_rmgr) = (0u32, 0u32, false, false);
        sift_pg_tbl_dml_rel_ctx(rel, &mut relid, &mut sub, &mut is_temp, &mut vm_rmgr);
        rs_void(rel, |eb| {
            crate::f2::dml::sift_rs_tbl_f2_tid_next(
                rel, relid, sub, is_temp, vm_rmgr, store, tid, eb,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_tid_ensure`.
///
/// # Safety
/// `rel` and `store` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_tid_ensure(rel: *mut c_void, store: *mut c_void, nrows: u64) {
    // SAFETY: reads relation context and invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        let (mut relid, mut sub, mut is_temp, mut vm_rmgr) = (0u32, 0u32, false, false);
        sift_pg_tbl_dml_rel_ctx(rel, &mut relid, &mut sub, &mut is_temp, &mut vm_rmgr);
        rs_void(rel, |eb| {
            crate::f2::dml::sift_rs_tbl_f2_tid_ensure(
                rel, relid, sub, is_temp, vm_rmgr, store, nrows, eb,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_publish_staged`.
///
/// # Safety
/// `rel` and `store` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_publish_staged(
    rel: *mut c_void,
    store: *mut c_void,
    tid: u64,
    by: CSiftStageBy,
    token: u32,
) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_void(rel, |eb| {
            crate::f2::dml::sift_rs_tbl_f2_publish_staged(
                rel,
                store,
                tid,
                (&raw const by).cast(),
                token,
                eb,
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
        rs_void(rel, |eb| {
            crate::f2::dml::sift_rs_tbl_f2_tuple_insert(rel, slot, cid, options, eb)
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
        rs_void(rel, |eb| {
            crate::f2::dml::sift_rs_tbl_f2_multi_insert(rel, slots, nslots, cid, options, eb)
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
    unsafe {
        rs_void(rel, |eb| {
            crate::f2::dml::sift_rs_tbl_f2_finish_bulk_insert(rel, eb)
        })
    }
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
        rs_void(rel, |eb| {
            crate::f2::dml::sift_rs_tbl_f2_tuple_insert_speculative(rel, slot, cid, token, eb)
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
        rs_void(rel, |eb| {
            crate::f2::dml::sift_rs_tbl_f2_tuple_complete_speculative(rel, slot, succeeded, eb)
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
        rs_out(rel, false, |out, eb| {
            crate::f2::dml::sift_rs_tbl_f2_fetch_row_scoped(rel, tid, snap, slot, out, eb)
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
        rs_out(rel, 0, |out, eb| {
            crate::f2::dml::sift_rs_tbl_f2_tuple_delete(
                rel, tid, cid, snap, cross, wait, tmfd, moving, out, eb,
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
        rs_out(rel, 0, |out, eb| {
            crate::f2::dml::sift_rs_tbl_f2_tuple_update(
                rel, otid, slot, cid, snap, cross, wait, tmfd, lockmode, upd_idx, out, eb,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_bulk_begin`.
///
/// # Safety
/// `b` and `rel` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_bulk_begin(b: *mut c_void, rel: *mut c_void) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_void(rel, |eb| {
            crate::f2::dml::sift_rs_tbl_f2_bulk_begin(b, rel, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_bulk_add`.
///
/// # Safety
/// All pointers must be valid; `b` begins with `Relation rel`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_bulk_add(
    b: *mut c_void,
    slot: *mut c_void,
    xmin: u32,
    cmin: u32,
    tid: *mut c_void,
    key: *mut u8,
) {
    // SAFETY: `SiftTblF2Bulk` starts with `Relation rel` at offset 0.
    unsafe {
        let rel = *b.cast::<*mut c_void>();
        rs_void(rel, |eb| {
            crate::f2::dml::sift_rs_tbl_f2_bulk_add(b, slot, xmin, cmin, tid, key, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_bulk_end`.
///
/// # Safety
/// `b` must be valid and begin with `Relation rel`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_bulk_end(b: *mut c_void) {
    // SAFETY: `SiftTblF2Bulk` starts with `Relation rel` at offset 0.
    unsafe {
        let rel = *b.cast::<*mut c_void>();
        rs_void(rel, |eb| crate::f2::dml::sift_rs_tbl_f2_bulk_end(b, eb))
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

/// Direct C-ABI entrypoint `sift_tbl_f2_prune_slab`.
///
/// # Safety
/// `p` and `tv` must be valid pointers (or null for `p`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_prune_slab(p: *const c_void, tv: *const c_void) -> bool {
    // SAFETY: forwards to infallible Rust pruner.
    unsafe { crate::f2::scan_prune::sift_rs_tbl_f2_prune_slab(p, tv) }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_prune_spans`.
///
/// # Safety
/// All required pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_tbl_f2_prune_spans(
    p: *const c_void,
    rel: *mut c_void,
    store: *mut c_void,
    entry: *const c_void,
    has_col_delta: bool,
    d: *const c_void,
    spans: *mut c_void,
) -> c_int {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_out(rel, 0, |out, eb| {
            crate::f2::scan_prune::sift_rs_tbl_f2_prune_spans(
                p,
                rel,
                store,
                entry,
                has_col_delta,
                d,
                spans,
                out,
                eb,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_prune_granule`.
///
/// # Safety
/// All required pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_prune_granule(
    p: *const c_void,
    rel: *mut c_void,
    store: *const c_void,
    pin: *mut c_void,
    g: u32,
    gm: *const c_void,
) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_out(rel, false, |out, eb| {
            crate::f2::scan_prune::sift_rs_tbl_f2_prune_granule(p, rel, store, pin, g, gm, out, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_prune_rows`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_prune_rows(
    p: *const c_void,
    gb: *mut c_void,
    sel: *mut u64,
) -> u16 {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_out(ptr::null_mut(), 0u16, |out, eb| {
            crate::f2::scan_prune::sift_rs_tbl_f2_prune_rows(p, gb, sel, out, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_prune_init`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_tbl_f2_prune_init() {
    crate::f2::scan_prune::sift_rs_tbl_f2_prune_init();
}

/// Direct C-ABI entrypoint `sift_scan_freeze_required`.
///
/// # Safety
/// `rel` and `store` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scan_freeze_required(rel: *mut c_void, store: *mut c_void) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_out(rel, false, |out, eb| {
            crate::f2::scan_prune::sift_rs_scan_freeze_required(rel, store, out, eb)
        })
    }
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

/// Direct C-ABI entrypoint `sift_tbl_f2_read_root`.
///
/// # Safety
/// `rel` must be a valid PostgreSQL `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_read_root(rel: *mut c_void) -> CScanRoot {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_out(
            rel,
            crate::f2::scan_prune::CScanRoot::default(),
            |out, eb| crate::f2::scan_prune::sift_rs_tbl_f2_read_root(rel, out, eb),
        )
    }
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
        rs_out(rel, false, |out, eb| {
            crate::f2::scan_prune::sift_rs_scan_next_partition(rel, root, cursor, work, out, eb)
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
    unsafe {
        rs_out(rel, 0usize, |out, eb| {
            crate::f2::scan::sift_rs_tbl_f2_parallelscan_estimate(rel, out, eb)
        })
    }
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
    unsafe {
        rs_out(rel, 0usize, |out, eb| {
            crate::f2::scan::sift_rs_tbl_f2_parallelscan_initialize(rel, pscan, out, eb)
        })
    }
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
        rs_out(rel, ptr::null_mut(), |out, eb| {
            crate::f2::scan::sift_rs_tbl_f2_scan_begin(rel, snap, nkeys, key, pscan, flags, out, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_scan_set_snapshot`.
///
/// # Safety
/// `scan` and `snap` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_scan_set_snapshot(scan: *mut c_void, snap: *mut c_void) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        let rel = sift_pg_tbl_scan_rel(scan);
        rs_void(rel, |eb| {
            crate::f2::scan::sift_rs_tbl_f2_scan_set_snapshot(scan, snap, eb)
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
        rs_void(rel, |eb| crate::f2::scan::sift_rs_tbl_f2_scan_end(scan, eb))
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
        rs_void(rel, |eb| {
            crate::f2::scan::sift_rs_tbl_f2_scan_rescan(scan, eb)
        })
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
        rs_out(rel, false, |out, eb| {
            crate::f2::scan::sift_rs_tbl_f2_scan_getnextslot(scan, dir, slot, out, eb)
        })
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
        rs_void(rel, |eb| {
            crate::f2::scan::sift_rs_tbl_f2_scan_set_tidrange(scan, mn, mx, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_validate_window`.
///
/// # Safety
/// `scan`, `lo`, and `hi` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_validate_window(
    scan: *mut c_void,
    lo: *mut c_void,
    hi: *mut c_void,
) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        let rel = sift_pg_tbl_scan_rel(scan);
        rs_void(rel, |eb| {
            crate::f2::scan::sift_rs_tbl_f2_validate_window(scan, lo, hi, eb)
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
        rs_out(rel, false, |out, eb| {
            crate::f2::scan::sift_rs_tbl_f2_scan_analyze_next_block(scan, stream, out, eb)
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
        rs_out(rel, false, |out, eb| {
            crate::f2::scan::sift_rs_tbl_f2_scan_analyze_next_tuple(
                scan, liverows, deadrows, slot, out, eb,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_scan_page`.
///
/// # Safety
/// `scan` must be a valid `TableScanDesc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_scan_page(scan: *mut c_void, create: bool) -> *mut c_void {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        let rel = sift_pg_tbl_scan_rel(scan);
        rs_out(rel, ptr::null_mut(), |out, eb| {
            crate::f2::scan::sift_rs_tbl_f2_scan_page(scan, create, out, eb)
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
        rs_out(rel, false, |out, eb| {
            crate::f2::scan::sift_rs_tbl_f2_tuple_tid_valid(scan, t.block(), t.ip_posid, out, eb)
        })
    }
}
