pub(crate) use crate::leaf::ops::sift_f2e_pg_group_merge_count;
use crate::preagg::elem_month::CSiftF2GranOffer;
use core::ffi::c_void;
use sift_abi::SiftErrBuf;
use sift_abi::col::{SIFT_COL_CMP_ISNULL, SIFT_COL_CMP_NOTNULL};
use sift_pg_f2_storage::consts::SIFT_GVIS_SETTLED;
pub(crate) unsafe fn sift_agg_preagg_count(
    spec: *const sift_abi::handles::SiftAggSpec,
    group: *mut c_void,
    o: *const CSiftF2GranOffer,
) -> bool {
    unsafe {
        if spec.is_null() || group.is_null() || o.is_null() {
            return false;
        }
        let or = &*o;
        if or.gd.is_null()
            || or.vis != SIFT_GVIS_SETTLED
            || !or.dead.is_null()
            || or.pend_hit
            || !or.patch.is_null()
            || or.npreds > 1
        {
            return false;
        }
        let mut constant_groups = false;
        if !crate::abi_readers::spec_count_star_simple(spec.cast(), &mut constant_groups) {
            return false;
        }
        let total = crate::abi_readers::gd_nrows(or.gd.cast());
        let mut count = total;
        if or.npreds == 1 {
            let decided0 = if or.decided.is_null() {
                false
            } else {
                *or.decided
            };
            if !decided0 {
                if or.zones.is_null() || or.preds.is_null() || or.exceptions.is_null() {
                    return false;
                }
                let (zone, exc0, op) = (*or.zones, *or.exceptions, (*or.preds).op);
                if zone.is_null()
                    || exc0
                    || (op != SIFT_COL_CMP_ISNULL && op != SIFT_COL_CMP_NOTNULL)
                {
                    return false;
                }
                let nnull = (*zone).nnull;
                count = if op == SIFT_COL_CMP_ISNULL {
                    nnull
                } else {
                    total.saturating_sub(nnull)
                };
            }
        }
        if count > 0 || !constant_groups {
            sift_f2e_pg_group_merge_count(group, count, SiftErrBuf::uninit_header().as_mut_ptr());
        }
        true
    }
}
