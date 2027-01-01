use super::{SIFT_L2_REL_OFF, SiftScopeL2RootC};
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
