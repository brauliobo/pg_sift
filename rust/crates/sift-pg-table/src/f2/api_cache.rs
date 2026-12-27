//! Direct C-ABI entrypoints for F2 MVCC visibility, pending-delete / col-delta
//! chain cache, and granule / frame / row-pack cache (`sift_tbl_f2_vis_*`,
//! `sift_pend_del_log*`, `sift_col_delta_log*`, `sift_f2_gcache_*`).

use core::ffi::{c_int, c_void};
use core::ptr;
use sift_pg_base::pg::frame::pg_result_out;

use sift_shm::RelFileLocator;

use crate::common::{rs_out, rs_void};
use crate::f2::gcache::CStrCell;

use crate::pg_leaf::mvcc::vis_rel;

/* ---- MVCC visibility ---- */

/// Direct C-ABI entrypoint `sift_tbl_f2_vis_begin`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_vis_begin(
    v: *mut c_void,
    rel: *mut sift_abi::HostRel,
    snap: *mut sift_abi::HostSnap,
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
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    pd_head: u32,
    snap: *mut sift_abi::HostSnap,
) -> *mut c_void {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        crate::common::tbl_pg_ptr(rel, || {
            crate::pg_leaf::mvcc::pending_index_head_res(rel, part_id, pd_head, snap)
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
        let rel = vis_rel(v);
        rs_out(rel.cast(), false, |out, eb| {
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
        let rel = vis_rel(v);
        crate::common::tbl_pg_out(rel.cast(), 0u16, |out| {
            crate::f2::mvcc::sift_rs_tbl_f2_vis_granule(v, gb, pdel, sel, out)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_predicate_scan`.
///
/// # Safety
/// `rel` and `snap` must be valid pointers.
pub unsafe extern "C" fn sift_tbl_f2_predicate_scan(
    rel: *mut sift_abi::HostRel,
    snap: *mut sift_abi::HostSnap,
) {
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
    rel: *mut sift_abi::HostRel,
    slot: *mut sift_abi::HostSlot,
    snap: *mut sift_abi::HostSnap,
) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        crate::common::tbl_pg_out(rel, false, |out| {
            crate::pg_leaf::mvcc::tuple_satisfies_try(rel, slot, snap, out)
        })
    }
}

/* ---- chain cache ---- */

/// Direct C-ABI entrypoint `sift_col_delta_log`.
///
/// # Safety
/// `rel`, `entry`, and `tv` must be valid pointers.
pub unsafe fn sift_col_delta_log(
    rel: *mut sift_abi::HostRel,
    entry: *const c_void,
    tv: *const c_void,
    appends: u64,
) -> *const c_void {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        crate::common::tbl_pg_out(rel, ptr::null(), |out| {
            crate::f2::chain_cache::sift_rs_col_delta_log(rel, entry, tv, appends, out)
        })
    }
}

/* ---- granule / frame / row-pack cache ---- */

/// Direct C-ABI entrypoint `sift_f2_gcache_get`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_f2_gcache_get(
    rel: *mut sift_abi::HostRel,
    store: *mut crate::types::CSiftF2Store,
    pin: *mut c_void,
    g: u32,
) -> *mut c_void {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        pg_result_out(rel, ptr::null_mut(), |out| {
            crate::f2::gcache::sift_rs_f2_gcache_get(rel, store, pin, g, out)
        })
    }
}

/// Direct C-ABI entrypoint `sift_f2_gcache_frame_new`.
pub fn sift_f2_gcache_frame_new(cx: *mut sift_abi::HostMemCtx) -> *mut c_void {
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
    rel: *mut sift_abi::HostRel,
    gb: *const c_void,
    phys: c_int,
    row: u16,
    keep: *mut c_void,
    cell: &mut CStrCell,
) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        crate::common::tbl_pg_out(rel, false, |out| {
            crate::f2::gcache_fb::sift_rs_f2_gcache_cell_str(rel, gb, phys, row, keep, cell, out)
        })
    }
}

/// Direct C-ABI entrypoint `sift_f2_gcache_cell_f8`.
///
/// # Safety
/// All required pointers must be valid.
pub unsafe fn sift_f2_gcache_cell_f8(
    rel: *mut sift_abi::HostRel,
    gb: *const c_void,
    phys: c_int,
    row: u16,
    keep: *mut c_void,
    val: &mut f64,
) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        crate::common::tbl_pg_out(rel, false, |out| {
            crate::f2::gcache_fb::sift_rs_f2_gcache_cell_f8(rel, gb, phys, row, keep, val, out)
        })
    }
}

/// Direct C-ABI entrypoint `sift_f2_gcache_row_pack_block`.
///
/// # Safety
/// `rel` and `pin` must be valid pointers.
pub unsafe fn sift_f2_gcache_row_pack_block(
    rel: *mut sift_abi::HostRel,
    pin: *mut c_void,
    blk: u32,
) -> *const c_void {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        crate::common::tbl_pg_out(rel, ptr::null(), |out| {
            crate::f2::gcache_fb::sift_rs_f2_gcache_row_pack_block(rel, pin, blk, out)
        })
    }
}

/// Direct C-ABI entrypoint `sift_f2_gcache_forget`.
///
/// # Safety
/// `loc` must be a valid `RelFileLocator` pointer.
pub unsafe fn sift_f2_gcache_forget(loc: &RelFileLocator) {
    // SAFETY: forwards to infallible Rust eviction.
    unsafe { crate::f2::gcache_fb::sift_rs_f2_gcache_forget(loc) }
}
