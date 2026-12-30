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
        if spec.is_null() || group.is_null() {
            return false;
        }
        let Some(offer) = crate::views::OfferView::from_raw(o) else {
            return false;
        };
        let Some(gd) = offer.gd() else {
            return false;
        };
        if offer.vis() != SIFT_GVIS_SETTLED
            || !offer.raw().dead.is_null()
            || offer.pend_hit()
            || offer.has_patch()
            || offer.preds().len() > 1
        {
            return false;
        }
        let mut constant_groups = false;
        if !crate::abi_readers::spec_count_star_simple(spec.cast(), &mut constant_groups) {
            return false;
        }
        let total = u32::from(gd.nrows);
        let mut count = total;
        if let Some(pred0) = offer.preds().first() {
            let decided0 = offer.decided().first().copied().unwrap_or(false);
            if !decided0 {
                let (Some(&zone), Some(&exc0)) =
                    (offer.zones().first(), offer.exceptions().first())
                else {
                    return false;
                };
                let op = pred0.op;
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
