pub(crate) use crate::leaf::ops::sift_f2e_pg_group_merge_count;
use core::ffi::c_void;
use sift_abi::col::{SIFT_COL_CMP_ISNULL, SIFT_COL_CMP_NOTNULL};
use sift_host::SiftError;
use sift_pg_f2_storage::consts::SIFT_GVIS_SETTLED;
use sift_pg_f2_storage::host::GranuleOffer;
pub(crate) unsafe fn sift_agg_preagg_count(
    spec: *const sift_abi::handles::SiftAggSpec,
    group: *mut c_void,
    o: &GranuleOffer<'_>,
) -> Result<bool, SiftError> {
    unsafe {
        if spec.is_null() || group.is_null() {
            return Ok(false);
        }
        let Some(gd) = o.gd() else {
            return Ok(false);
        };
        if o.vis() != SIFT_GVIS_SETTLED || o.has_dead() || o.pend_hit() || o.has_patch() || o.preds().len() > 1 {
            return Ok(false);
        }
        let mut constant_groups = false;
        if !crate::abi_readers::spec_count_star_simple(spec.cast(), &mut constant_groups) {
            return Ok(false);
        }
        let total = u32::from(gd.nrows);
        let mut count = total;
        if let Some(pred0) = o.preds().first() {
            let decided0 = o.decided().first().copied().unwrap_or(false);
            if !decided0 {
                let (Some(&Some(zone)), Some(&exc0)) = (o.zones().first(), o.exceptions().first()) else {
                    return Ok(false);
                };
                let op = pred0.op;
                if exc0 || (op != SIFT_COL_CMP_ISNULL && op != SIFT_COL_CMP_NOTNULL) {
                    return Ok(false);
                }
                let nnull = zone.nnull;
                count = if op == SIFT_COL_CMP_ISNULL { nnull } else { total.saturating_sub(nnull) };
            }
        }
        if count > 0 || !constant_groups {
            sift_f2e_pg_group_merge_count(group, count)?;
        }
        Ok(true)
    }
}
