//! Direct C-ABI entrypoints for F2 MVCC visibility, pending-delete / col-delta
//! chain cache, and granule / frame / row-pack cache (`sift_tbl_f2_vis_*`,
//! `sift_pend_del_log*`, `sift_col_delta_log*`, `sift_f2_gcache_*`).

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_shm::RelFileLocator;

use crate::cd::xlog::CSiftColDeltaAnchor;
use crate::common::{rs_out, rs_void};
use crate::f2::gcache::CStrCell;

use crate::pg_leaf::mvcc::vis_rel as sift_pg_tbl_vis_rel;

/* ---- MVCC visibility ---- */

/// Direct C-ABI entrypoint `sift_tbl_f2_vis_begin`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_vis_begin(
    v: *mut c_void,
    rel: *mut c_void,
    snap: *mut c_void,
) {
    // SAFETY: initializes `SiftTblVis`.
    unsafe { crate::f2::mvcc::sift_rs_tbl_f2_vis_begin(v, rel, snap) }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_delta_visible`.
///
/// # Safety
/// `v` must be a valid `SiftTblVis`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_delta_visible(v: *mut c_void, xmin: u32, cid: u32) -> bool {
    // SAFETY: checks delta visibility against `v`.
    unsafe { crate::f2::mvcc::sift_rs_tbl_f2_delta_visible(v, xmin, cid) }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_pending_index_head`.
///
/// # Safety
/// `rel` and `snap` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_pending_index_head(
    rel: *mut c_void,
    part_id: u64,
    pd_head: u32,
    snap: *mut c_void,
) -> *mut c_void {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_out(rel, ptr::null_mut(), |out, eb| {
            crate::f2::mvcc::sift_rs_tbl_f2_pending_index_head(rel, part_id, pd_head, snap, out, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_pending_dead`.
///
/// # Safety
/// `v` and `entry` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_pending_dead(
    v: *mut c_void,
    entry: *const c_void,
    tid: u64,
) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        let rel = sift_pg_tbl_vis_rel(v);
        rs_out(rel, false, |out, eb| {
            crate::f2::mvcc::sift_rs_tbl_f2_pending_dead(v, entry, tid, out, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_vis_row`.
///
/// # Safety
/// `v` and `gb` must be valid pointers; `pdel` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_vis_row(
    v: *mut c_void,
    gb: *mut c_void,
    row: u16,
    pdel: *const c_void,
) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        let rel = sift_pg_tbl_vis_rel(v);
        rs_out(rel, false, |out, eb| {
            crate::f2::mvcc::sift_rs_tbl_f2_vis_row(v, gb, row, pdel, out, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_vis_point`.
///
/// # Safety
/// `v`, `gb`, and `entry` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_vis_point(
    v: *mut c_void,
    gb: *mut c_void,
    row: u16,
    entry: *const c_void,
) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        let rel = sift_pg_tbl_vis_rel(v);
        rs_out(rel, false, |out, eb| {
            crate::f2::mvcc::sift_rs_tbl_f2_vis_point(v, gb, row, entry, out, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_vis_inserts`.
///
/// # Safety
/// `v`, `gb`, and `sel` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_vis_inserts(
    v: *mut c_void,
    gb: *mut c_void,
    sel: *mut u64,
) -> u16 {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        let rel = sift_pg_tbl_vis_rel(v);
        rs_out(rel, 0u16, |out, eb| {
            crate::f2::mvcc::sift_rs_tbl_f2_vis_inserts(v, gb, sel, out, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_vis_failed_inserts`.
///
/// # Safety
/// `gb` and `sel` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_vis_failed_inserts(gb: *const c_void, sel: *const u64) -> u16 {
    // SAFETY: forwards to infallible Rust counter.
    unsafe { crate::f2::mvcc::sift_rs_tbl_f2_vis_failed_inserts(gb, sel) }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_vis_deletes`.
///
/// # Safety
/// `v`, `gb`, and `sel` must be valid pointers; `pdel` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_vis_deletes(
    v: *mut c_void,
    gb: *mut c_void,
    pdel: *const c_void,
    sel: *mut u64,
) -> u16 {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        let rel = sift_pg_tbl_vis_rel(v);
        rs_out(rel, 0u16, |out, eb| {
            crate::f2::mvcc::sift_rs_tbl_f2_vis_deletes(v, gb, pdel, sel, out, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_vis_granule`.
///
/// # Safety
/// `v`, `gb`, and `sel` must be valid pointers; `pdel` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_vis_granule(
    v: *mut c_void,
    gb: *mut c_void,
    pdel: *const c_void,
    sel: *mut u64,
) -> u16 {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        let rel = sift_pg_tbl_vis_rel(v);
        rs_out(rel, 0u16, |out, eb| {
            crate::f2::mvcc::sift_rs_tbl_f2_vis_granule(v, gb, pdel, sel, out, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_vis_scan_dirty_row`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_vis_scan_dirty_row(
    v: *mut c_void,
    store: *mut *mut c_void,
    gb: *mut c_void,
    row: u16,
    entry: *const c_void,
    manifest_ver: u64,
    relocated: *mut c_void,
    use_relocated: *mut bool,
) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        let rel = sift_pg_tbl_vis_rel(v);
        rs_out(rel, false, |out, eb| {
            crate::f2::mvcc::sift_rs_tbl_f2_vis_scan_dirty_row(
                v,
                rel,
                store,
                gb,
                row,
                entry,
                manifest_ver,
                relocated,
                use_relocated,
                out,
                eb,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_predicate_scan`.
///
/// # Safety
/// `rel` and `snap` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_predicate_scan(rel: *mut c_void, snap: *mut c_void) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_void(rel, |eb| {
            crate::f2::mvcc::sift_rs_tbl_f2_predicate_scan(rel, snap, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_predicate_point`.
///
/// # Safety
/// `rel` and `snap` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_predicate_point(
    rel: *mut c_void,
    tid: u64,
    snap: *mut c_void,
) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_void(rel, |eb| {
            crate::f2::mvcc::sift_rs_tbl_f2_predicate_point(rel, tid, snap, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_conflict_in`.
///
/// # Safety
/// `rel` must be a valid pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_conflict_in(rel: *mut c_void, tid: u64) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_void(rel, |eb| {
            crate::f2::mvcc::sift_rs_tbl_f2_conflict_in(rel, tid, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_filter_page`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_filter_page(
    vis: *mut c_void,
    vblock: u32,
    offmask: *mut u64,
    pdel: *mut *mut c_void,
    cx: *mut c_void,
) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        let rel = sift_pg_tbl_vis_rel(vis);
        rs_void(rel, |eb| {
            crate::f2::mvcc::sift_rs_tbl_f2_filter_page(vis, vblock, offmask, pdel, cx, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_locate_visible`.
///
/// # Safety
/// All required pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_locate_visible(
    rel: *mut c_void,
    store: *mut *mut c_void,
    tid: u64,
    vis: *mut c_void,
    hold_gb: bool,
    loc: *mut c_void,
    manifest_ver: *mut u64,
    waiting: *mut bool,
    packed: *mut c_void,
) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_out(rel, false, |out, eb| {
            crate::f2::mvcc::sift_rs_tbl_f2_locate_visible(
                rel,
                store,
                tid,
                vis,
                hold_gb,
                loc,
                manifest_ver,
                waiting,
                packed,
                out,
                eb,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_tuple_satisfies_snapshot`.
///
/// # Safety
/// `rel`, `slot`, and `snap` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_tuple_satisfies_snapshot(
    rel: *mut c_void,
    slot: *mut c_void,
    snap: *mut c_void,
) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_out(rel, false, |out, eb| {
            crate::f2::mvcc::sift_rs_tbl_f2_tuple_satisfies_snapshot(rel, slot, snap, out, eb)
        })
    }
}

/* ---- chain cache ---- */

/// Direct C-ABI entrypoint `sift_pend_del_log`.
///
/// # Safety
/// `rel` and `entry` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pend_del_log(
    rel: *mut c_void,
    entry: *const c_void,
    captured_version: u64,
    epoch: u64,
) -> *const c_void {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_out(rel, ptr::null(), |out, eb| {
            crate::f2::chain_cache::sift_rs_pend_del_log(
                rel,
                entry,
                captured_version,
                epoch,
                out,
                eb,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_col_delta_log_fits`.
///
/// # Safety
/// `rel`, `entry`, and `anchor` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_log_fits(
    rel: *mut c_void,
    entry: *const c_void,
    anchor: *const CSiftColDeltaAnchor,
) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_out(rel, false, |out, eb| {
            crate::f2::chain_cache::sift_rs_col_delta_log_fits(rel, entry, anchor, out, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_col_delta_log`.
///
/// # Safety
/// `rel`, `entry`, and `tv` must be valid pointers.
pub unsafe extern "C" fn sift_col_delta_log(
    rel: *mut c_void,
    entry: *const c_void,
    tv: *const c_void,
    appends: u64,
) -> *const c_void {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_out(rel, ptr::null(), |out, eb| {
            crate::f2::chain_cache::sift_rs_col_delta_log(rel, entry, tv, appends, out, eb)
        })
    }
}

/* ---- granule / frame / row-pack cache ---- */

/// Direct C-ABI entrypoint `sift_f2_gcache_has`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_gcache_has(
    rel: *mut c_void,
    store: *mut c_void,
    pin: *mut c_void,
    g: u32,
) -> bool {
    // SAFETY: forwards to infallible Rust cache probe.
    unsafe { crate::f2::gcache::sift_rs_f2_gcache_has(rel, store, pin, g) }
}

/// Direct C-ABI entrypoint `sift_f2_gcache_get`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_gcache_get(
    rel: *mut c_void,
    store: *mut c_void,
    pin: *mut c_void,
    g: u32,
) -> *mut c_void {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_out(rel, ptr::null_mut(), |out, eb| {
            crate::f2::gcache::sift_rs_f2_gcache_get(rel, store, pin, g, out, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_f2_gcache_frame_new`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_f2_gcache_frame_new(cx: *mut c_void) -> *mut c_void {
    crate::f2::gcache_fb::sift_rs_f2_gcache_frame_new(cx)
}

/// Direct C-ABI entrypoint `sift_f2_gcache_frame_free`.
///
/// # Safety
/// `f` must be null or returned by `sift_f2_gcache_frame_new`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_gcache_frame_free(f: *mut c_void) {
    // SAFETY: forwards to infallible Rust cleanup.
    unsafe { crate::f2::gcache_fb::sift_rs_f2_gcache_frame_free(f) }
}

/// Direct C-ABI entrypoint `sift_f2_gcache_cell_str`.
///
/// # Safety
/// All required pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_gcache_cell_str(
    rel: *mut c_void,
    gb: *const c_void,
    phys: c_int,
    row: u16,
    keep: *mut c_void,
    cell: *mut CStrCell,
) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_out(rel, false, |out, eb| {
            crate::f2::gcache_fb::sift_rs_f2_gcache_cell_str(
                rel, gb, phys, row, keep, cell, out, eb,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_f2_gcache_cell_f8`.
///
/// # Safety
/// All required pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_gcache_cell_f8(
    rel: *mut c_void,
    gb: *const c_void,
    phys: c_int,
    row: u16,
    keep: *mut c_void,
    val: *mut f64,
) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_out(rel, false, |out, eb| {
            crate::f2::gcache_fb::sift_rs_f2_gcache_cell_f8(rel, gb, phys, row, keep, val, out, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_f2_gcache_row_pack_block`.
///
/// # Safety
/// `rel` and `pin` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_gcache_row_pack_block(
    rel: *mut c_void,
    pin: *mut c_void,
    blk: u32,
) -> *const c_void {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_out(rel, ptr::null(), |out, eb| {
            crate::f2::gcache_fb::sift_rs_f2_gcache_row_pack_block(rel, pin, blk, out, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_f2_gcache_forget`.
///
/// # Safety
/// `loc` must be a valid `RelFileLocator` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_gcache_forget(loc: *const RelFileLocator) {
    // SAFETY: forwards to infallible Rust eviction.
    unsafe { crate::f2::gcache_fb::sift_rs_f2_gcache_forget(loc) }
}

/// Direct C-ABI entrypoint `sift_f2_locate_cached_read`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_locate_cached_read(
    rel: *mut c_void,
    store: *mut c_void,
    tid: u64,
    loc: *mut c_void,
) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_out(rel, false, |out, eb| {
            crate::f2::gcache_fb::sift_rs_f2_locate_cached_read(rel, store, tid, loc, out, eb)
        })
    }
}
