use super::{SIFT_L2_REL_OFF, SiftScopeL2RootC, SiftScopePoolC, SiftScopeSortC};
use core::ffi::c_void;
#[inline]
pub(crate) unsafe fn sift_f2a_rjob_free(job: *mut crate::cube::abi::RustRefreshJob) {
    unsafe { crate::f2::cube::pfree(job) };
}
#[inline]
pub(crate) fn sift_f2a_scpool_set_limit(p: &mut SiftScopePoolC, limit: u64) {
    p.limit = limit;
}
#[inline]
pub(crate) unsafe fn sift_f2a_scsort_len(s: *const SiftScopeSortC) -> u64 {
    unsafe { (&*s).n as u64 }
}
#[inline]
pub(crate) unsafe fn sift_f2a_scsort_cap(s: *const SiftScopeSortC) -> u64 {
    unsafe { (&*s).cap as u64 }
}
#[inline]
pub(crate) fn sift_f2a_refresh_mpost_hit_cb() -> *const c_void {
    (crate::f2::cube::refresh::sift_rs_f2a_refresh_mpost_hit as *const u8).cast()
}
#[inline]
pub(crate) fn sift_f2a_l2_month_dir_off(r: &SiftScopeL2RootC) -> u64 {
    let rr = r;
    if (rr.flags & SIFT_L2_REL_OFF) != 0 {
        let base = ((rr.reserved1[1] >> 32) << 32) | u64::from(rr.all_cube_off);
        base + u64::from(rr.month_dir_off)
    } else {
        u64::from(rr.month_dir_off)
    }
}
#[inline]
pub(crate) fn sift_f2a_ring_offset(r: &SiftScopeL2RootC) -> u64 {
    let rr = r;
    (u64::from(rr.reserved0) << 32) | u64::from(rr.topk_off)
}
