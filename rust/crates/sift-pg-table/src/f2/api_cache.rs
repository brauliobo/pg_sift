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
pub unsafe fn sift_tbl_f2_delta_visible(v: *mut c_void, xmin: u32, cid: u32) -> bool {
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

/// Direct C-ABI entrypoint `sift_tbl_f2_vis_row`.
///
/// # Safety
/// `v` and `gb` must be valid pointers; `pdel` may be null.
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

/// Direct C-ABI entrypoint `sift_tbl_f2_vis_granule`.
///
/// # Safety
/// `v`, `gb`, and `sel` must be valid pointers; `pdel` may be null.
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

/// Direct C-ABI entrypoint `sift_tbl_f2_predicate_scan`.
///
/// # Safety
/// `rel` and `snap` must be valid pointers.
pub unsafe extern "C" fn sift_tbl_f2_predicate_scan(rel: *mut c_void, snap: *mut c_void) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_void(rel, |eb| {
            crate::f2::mvcc::sift_rs_tbl_f2_predicate_scan(rel, snap, eb)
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

/// Direct C-ABI entrypoint `sift_f2_gcache_get`.
///
/// # Safety
/// All pointers must be valid.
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
pub fn sift_f2_gcache_frame_new(cx: *mut c_void) -> *mut c_void {
    crate::f2::gcache_fb::sift_rs_f2_gcache_frame_new(cx)
}

/// Direct C-ABI entrypoint `sift_f2_gcache_frame_free`.
///
/// # Safety
/// `f` must be null or returned by `sift_f2_gcache_frame_new`.
pub unsafe fn sift_f2_gcache_frame_free(f: *mut c_void) {
    // SAFETY: forwards to infallible Rust cleanup.
    unsafe { crate::f2::gcache_fb::sift_rs_f2_gcache_frame_free(f) }
}

/// Direct C-ABI entrypoint `sift_f2_gcache_cell_str`.
///
/// # Safety
/// All required pointers must be valid.
pub unsafe fn sift_f2_gcache_cell_str(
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
pub unsafe fn sift_f2_gcache_cell_f8(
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
pub unsafe fn sift_f2_gcache_row_pack_block(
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
pub unsafe fn sift_f2_gcache_forget(loc: *const RelFileLocator) {
    // SAFETY: forwards to infallible Rust eviction.
    unsafe { crate::f2::gcache_fb::sift_rs_f2_gcache_forget(loc) }
}
