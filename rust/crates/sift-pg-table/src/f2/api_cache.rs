use crate::leaf::mvcc::{RowDeletes, row_vis_res};
use core::ffi::c_void;
use sift_abi::handles::SiftPendDelIndex;
/* ---- MVCC visibility ---- */
pub unsafe extern "C" fn sift_tbl_f2_vis_begin(
    v: *mut sift_abi::handles::SiftTblVis,
    rel: *mut sift_abi::HostRel,
    snap: *mut sift_abi::HostSnap,
) {
    unsafe {
        let out = &mut *v.cast::<core::mem::MaybeUninit<crate::types::CSiftTblVis>>();
        let vis = out.write(sift_pg_base::zero::FromZeros::new_zeroed());
        crate::common::tbl_pg_void(rel, || crate::f2::mvcc::sift_rs_tbl_f2_vis_begin(vis, &*rel, &*snap));
    }
}
pub unsafe extern "C" fn sift_tbl_f2_pending_index_head(
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    pd_head: u32,
    snap: *mut sift_abi::HostSnap,
) -> *mut SiftPendDelIndex {
    unsafe {
        crate::common::tbl_pg_ptr(rel, || {
            crate::leaf::mvcc::pending_index_head_res(&*rel, part_id, pd_head, &*snap)
                .map(|index| index.map_or(core::ptr::null_mut(), |p| p.as_ptr()))
        })
        .cast()
    }
}
pub unsafe fn sift_tbl_f2_vis_row(
    vis: &mut crate::types::CSiftTblVis,
    gb: &crate::types::CSiftF2GranuleBuf,
    row: u16,
    pdel: Option<&crate::types::CSiftPendDelIndex>,
) -> Result<bool, sift_host::SiftError> {
    unsafe { row_vis_res(vis, gb, row, RowDeletes::Pending(pdel)) }
}
pub use crate::f2::mvcc::sift_rs_tbl_f2_vis_granule as sift_tbl_f2_vis_granule;
pub use crate::leaf::mvcc::predicate_scan_try as sift_tbl_f2_predicate_scan;
pub extern "C" fn sift_tbl_f2_tuple_satisfies_snapshot(
    rel: Option<&sift_abi::HostRel>,
    slot: Option<&sift_abi::HostSlot>,
    snap: Option<&sift_abi::HostSnap>,
) -> bool {
    let (Some(rel), Some(slot), Some(snap)) = (rel, slot, snap) else { return false };
    unsafe { crate::common::tbl_pg_val(rel.as_ptr(), || crate::leaf::mvcc::tuple_satisfies_try(rel, slot, snap)) }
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
        sift_pg_base::pg::entry::run(rel, || {
            Ok(crate::f2::gcache::sift_rs_f2_gcache_get(&*rel, &*store, &*pin.cast(), g)?.as_ptr().cast())
        })
    }
}
pub use crate::f2::gcache_fb::sift_rs_f2_gcache_forget as sift_f2_gcache_forget;
