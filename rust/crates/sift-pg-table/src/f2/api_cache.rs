use crate::common::{rs_out, rs_void};
use crate::f2::gcache::CStrCell;
use crate::leaf::mvcc::vis_rel;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_pg_base::pg::frame::pg_result_out;
use sift_shm::RelFileLocator;
/* ---- MVCC visibility ---- */
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_vis_begin(
    v: *mut c_void,
    rel: *mut sift_abi::HostRel,
    snap: *mut sift_abi::HostSnap,
) {
    unsafe { crate::f2::mvcc::sift_rs_tbl_f2_vis_begin(v, rel, snap) }
}
pub unsafe fn sift_tbl_f2_delta_visible(v: *mut c_void, xmin: u32, cid: u32) -> bool {
    unsafe { crate::f2::mvcc::sift_rs_tbl_f2_delta_visible(v, xmin, cid) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_pending_index_head(
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    pd_head: u32,
    snap: *mut sift_abi::HostSnap,
) -> *mut c_void {
    unsafe {
        crate::common::tbl_pg_ptr(rel, || {
            crate::leaf::mvcc::pending_index_head_res(rel, part_id, pd_head, snap)
        })
    }
}
pub unsafe extern "C" fn sift_tbl_f2_vis_row(
    v: *mut c_void,
    gb: *mut c_void,
    row: u16,
    pdel: *const c_void,
) -> bool {
    unsafe {
        let rel = vis_rel(v);
        rs_out(rel.cast(), false, |out, eb| {
            crate::f2::mvcc::sift_rs_tbl_f2_vis_row(v, gb, row, pdel, out, eb)
        })
    }
}
pub unsafe extern "C" fn sift_tbl_f2_vis_granule(
    v: *mut c_void,
    gb: *mut c_void,
    pdel: *const c_void,
    sel: *mut u64,
) -> u16 {
    unsafe {
        let rel = vis_rel(v);
        crate::common::tbl_pg_out(rel.cast(), 0u16, |out| {
            crate::f2::mvcc::sift_rs_tbl_f2_vis_granule(v, gb, pdel, sel, out)
        })
    }
}
pub unsafe extern "C" fn sift_tbl_f2_predicate_scan(
    rel: *mut sift_abi::HostRel,
    snap: *mut sift_abi::HostSnap,
) {
    unsafe {
        rs_void(rel, |eb| {
            crate::f2::mvcc::sift_rs_tbl_f2_predicate_scan(rel, snap, eb)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_tuple_satisfies_snapshot(
    rel: *mut sift_abi::HostRel,
    slot: *mut sift_abi::HostSlot,
    snap: *mut sift_abi::HostSnap,
) -> bool {
    unsafe {
        crate::common::tbl_pg_out(rel, false, |out| {
            crate::leaf::mvcc::tuple_satisfies_try(rel, slot, snap, out)
        })
    }
}
/* ---- chain cache ---- */
/* ---- granule / frame / row-pack cache ---- */
pub unsafe extern "C" fn sift_f2_gcache_get(
    rel: *mut sift_abi::HostRel,
    store: *mut crate::types::CSiftF2Store,
    pin: *mut c_void,
    g: u32,
) -> *mut c_void {
    unsafe {
        pg_result_out(rel, ptr::null_mut(), |out| {
            crate::f2::gcache::sift_rs_f2_gcache_get(rel, store, pin, g, out)
        })
    }
}
pub fn sift_f2_gcache_frame_new(cx: *mut sift_abi::HostMemCtx) -> *mut c_void {
    crate::f2::gcache_fb::sift_rs_f2_gcache_frame_new(cx)
}
pub unsafe fn sift_f2_gcache_frame_free(f: *mut c_void) {
    unsafe { crate::f2::gcache_fb::sift_rs_f2_gcache_frame_free(f) }
}
pub unsafe fn sift_f2_gcache_cell_str(
    rel: *mut sift_abi::HostRel,
    gb: *const c_void,
    phys: c_int,
    row: u16,
    keep: *mut c_void,
    cell: &mut CStrCell,
) -> bool {
    unsafe {
        crate::common::tbl_pg_out(rel, false, |out| {
            crate::f2::gcache_fb::sift_rs_f2_gcache_cell_str(rel, gb, phys, row, keep, cell, out)
        })
    }
}
pub unsafe fn sift_f2_gcache_cell_f8(
    rel: *mut sift_abi::HostRel,
    gb: *const c_void,
    phys: c_int,
    row: u16,
    keep: *mut c_void,
    val: &mut f64,
) -> bool {
    unsafe {
        crate::common::tbl_pg_out(rel, false, |out| {
            crate::f2::gcache_fb::sift_rs_f2_gcache_cell_f8(rel, gb, phys, row, keep, val, out)
        })
    }
}
pub unsafe fn sift_f2_gcache_row_pack_block(
    rel: *mut sift_abi::HostRel,
    pin: *mut c_void,
    blk: u32,
) -> *const c_void {
    unsafe {
        crate::common::tbl_pg_out(rel, ptr::null(), |out| {
            crate::f2::gcache_fb::sift_rs_f2_gcache_row_pack_block(rel, pin, blk, out)
        })
    }
}
pub unsafe fn sift_f2_gcache_forget(loc: &RelFileLocator) {
    unsafe { crate::f2::gcache_fb::sift_rs_f2_gcache_forget(loc) }
}
