pub use crate::cd::xlog::CSiftColDeltaAnchor;
use core::ffi::{c_int, c_void};
use sift_pg_base::guard::opt_slice_mut;
use sift_table_f2::col_delta::chain;
use sift_table_f2::col_delta::chain::McGenTracker;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CPlaced {
    pub tid: u64,
    pub part_gen: u64,
    pub granule_id: u32,
    pub row: u16,
    pub pad: u16,
}
const _: () = assert!(core::mem::size_of::<CPlaced>() == 24);
pub unsafe fn sift_rs_cddir_apply_tail_anchor(
    anchor: *mut CSiftColDeltaAnchor,
    dblk: u32,
    ntot: u32,
    rec_flags: u16,
    rec_min_xid: u64,
    rec_max_xid: u64,
) {
    let Some(a) = (unsafe { anchor.as_mut() }) else {
        return;
    };
    let upd = chain::cddir_apply_tail_anchor(
        chain::AnchorXidState {
            flags: a.flags,
            min_xid: a.min_xid,
            max_xid: a.max_xid,
        },
        dblk,
        ntot,
        chain::AnchorXidState {
            flags: rec_flags,
            min_xid: rec_min_xid,
            max_xid: rec_max_xid,
        },
    );
    a.delta_head_blkno = upd.delta_head_blkno;
    a.npages = upd.npages;
    a.flags = upd.flags;
    a.min_xid = upd.min_xid;
    a.max_xid = upd.max_xid;
}
pub use chain::cd_page_append_room as sift_rs_cd_page_append_room;
pub use chain::disk_new_page_use_data_alloc as sift_rs_disk_new_page_data_alloc;
pub use chain::replace_segment_release_valid as sift_rs_replace_segment_release_valid;
pub fn sift_rs_all_gens_present_sorted(pre_live: &[u64], live: &[u64]) -> bool {
    let (pre, lv) = (pre_live, live);
    chain::all_gens_present_sorted(pre, lv)
}
pub use chain::stage_plan_record_flags as sift_rs_stage_plan_record_flags;
pub fn sift_rs_mc_gens_new() -> *mut c_void {
    Box::into_raw(Box::new(McGenTracker::<*mut c_void>::new())).cast()
}
pub unsafe fn sift_rs_mc_gens_find(
    ptr: *mut McGenTracker<*mut c_void>,
    part_gen: u64,
    granule_id: u32,
) -> *mut c_void {
    let Some(tr) = (unsafe { ptr.as_mut() }) else {
        return core::ptr::null_mut();
    };
    tr.find_and_bump(part_gen, granule_id)
        .copied()
        .unwrap_or(core::ptr::null_mut())
}
pub unsafe fn sift_rs_mc_gens_insert(
    ptr: *mut McGenTracker<*mut c_void>,
    part_gen: u64,
    collector: *mut c_void,
    granule_id: u32,
) {
    if let Some(tr) = unsafe { ptr.as_mut() } {
        let _ = tr.get_or_insert(part_gen, granule_id, || collector);
    }
}
pub unsafe fn sift_rs_mc_gens_snapshot(
    ptr: *const c_void,
    pg_out: &mut [u64],
    col_out: *mut *mut c_void,
    mg_out: &mut [u32],
    cap: c_int,
) -> c_int {
    let cap_n = cap.max(0) as usize;
    let (Some(tr), pgs, cols, mgs) = (unsafe {
        (
            ptr.cast::<McGenTracker<*mut c_void>>().as_ref(),
            pg_out,
            opt_slice_mut(col_out, cap_n),
            mg_out,
        )
    }) else {
        return 0;
    };
    let items = tr.as_slice();
    let n = items.len().min(pgs.len()).min(cols.len()).min(mgs.len());
    for i in 0..n {
        pgs[i] = items[i].0;
        cols[i] = items[i].1;
        mgs[i] = items[i].2;
    }
    n as c_int
}
pub unsafe fn sift_rs_mc_gens_free(ptr: *mut McGenTracker<*mut c_void>) {
    if !ptr.is_null() {
        let _ = unsafe { Box::from_raw(ptr) };
    }
}
pub unsafe fn sift_rs_mc_gens_len(ptr: *const McGenTracker<*mut c_void>) -> c_int {
    unsafe { ptr.as_ref() }.map_or(0, |t| t.len() as c_int)
}
