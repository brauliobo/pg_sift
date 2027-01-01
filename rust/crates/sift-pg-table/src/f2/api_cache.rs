use crate::leaf::mvcc::{RowDeletes, predicate_scan_try, row_vis_res};
use core::ffi::c_void;
use core::ptr;
use sift_abi::handles::SiftPendDelIndex;
use sift_pg_base::pg::frame::pg_result_out;
/* ---- MVCC visibility ---- */
pub unsafe extern "C" fn sift_tbl_f2_vis_begin(
    v: *mut sift_abi::handles::SiftTblVis,
    rel: *mut sift_abi::HostRel,
    snap: *mut sift_abi::HostSnap,
) {
    unsafe {
        let out = &mut *v.cast::<core::mem::MaybeUninit<crate::types::CSiftTblVis>>();
        let vis = out.write(sift_pg_base::zero::FromZeros::new_zeroed());
        crate::f2::mvcc::sift_rs_tbl_f2_vis_begin(vis, &*rel, &*snap);
    }
}
pub unsafe extern "C" fn sift_tbl_f2_pending_index_head(
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    pd_head: u32,
    snap: *mut sift_abi::HostSnap,
) -> *mut SiftPendDelIndex {
    unsafe {
        crate::common::tbl_pg_ptr(rel, || crate::leaf::mvcc::pending_index_head_res(&*rel, part_id, pd_head, &*snap))
            .cast()
    }
}
pub unsafe fn sift_tbl_f2_vis_row(v: *mut c_void, gb: *mut c_void, row: u16, pdel: *const c_void) -> bool {
    unsafe {
        let vis = &mut *v.cast::<crate::types::CSiftTblVis>();
        crate::common::tbl_pg_val(vis.rel, || {
            row_vis_res(
                vis,
                &*gb.cast(),
                row,
                RowDeletes::Pending(pdel.cast::<crate::types::CSiftPendDelIndex>().as_ref()),
            )
        })
    }
}
pub unsafe fn sift_tbl_f2_vis_granule(v: *mut c_void, gb: *mut c_void, pdel: *const c_void, sel: *mut u64) -> u16 {
    unsafe {
        let vis = &mut *v.cast::<crate::types::CSiftTblVis>();
        crate::common::tbl_pg_val(vis.rel, || {
            crate::f2::mvcc::sift_rs_tbl_f2_vis_granule(
                vis,
                &*gb.cast(),
                pdel.cast::<crate::types::CSiftPendDelIndex>().as_ref(),
                &mut *sel.cast(),
            )
        })
    }
}
pub unsafe fn sift_tbl_f2_predicate_scan(rel: *mut sift_abi::HostRel, snap: *mut sift_abi::HostSnap) {
    unsafe { crate::common::tbl_pg_void(rel, || predicate_scan_try(&*rel, &*snap)) }
}
pub unsafe extern "C" fn sift_tbl_f2_tuple_satisfies_snapshot(
    rel: *mut sift_abi::HostRel,
    slot: *mut sift_abi::HostSlot,
    snap: *mut sift_abi::HostSnap,
) -> bool {
    unsafe {
        crate::common::tbl_pg_out(rel, false, |out| crate::leaf::mvcc::tuple_satisfies_try(&*rel, &*slot, &*snap, out))
    }
}
/* ---- chain cache ---- */
/* ---- granule / frame / row-pack cache ---- */
pub unsafe extern "C" fn sift_f2_gcache_get(
    rel: *mut sift_abi::HostRel,
    store: *mut crate::types::CSiftF2Store,
    pin: *mut sift_abi::handles::SiftF2PartPin,
    g: u32,
) -> *mut c_void {
    unsafe {
        pg_result_out(rel, ptr::null_mut(), |out| {
            crate::f2::gcache::sift_rs_f2_gcache_get(rel, store, pin.cast(), g, out)
        })
    }
}
pub use crate::f2::gcache_fb::sift_rs_f2_gcache_forget as sift_f2_gcache_forget;
pub use crate::f2::gcache_fb::sift_rs_f2_gcache_frame_free as sift_f2_gcache_frame_free;
pub use crate::f2::gcache_fb::sift_rs_f2_gcache_frame_new as sift_f2_gcache_frame_new;
