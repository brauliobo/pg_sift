//! C-ABI FFI cutover for `src/col/f2/agg/preagg_count.c` (`col/f2/agg/preagg.h`):
//! - `sift_agg_preagg_count`

pub(crate) use crate::f2e_f2agg_ffi::leaf_f2e::sift_f2e_pg_group_merge_count;
use core::ffi::c_void;

use crate::f2e_f2agg_ffi::preagg_elem_month::CSiftF2GranOffer;
use sift_abi::SiftErrBuf;
use sift_abi::col::{SIFT_COLOP_ISNULL, SIFT_COLOP_NOTNULL};

#[allow(unused_imports)]
use crate::f2::consts::SIFT_GVIS_SETTLED;

/// Answers a settled unpatched granule's `COUNT(*)` (with optional `IS NULL`/`IS NOT NULL`)
/// directly from its zone `nnull` (`sift_agg_preagg_count`).
///
/// # Safety
/// `spec`, `group`, and `o` must be valid pointers.
pub(crate) unsafe fn sift_agg_preagg_count(
    spec: *const c_void,
    group: *mut c_void,
    o: *const CSiftF2GranOffer,
) -> bool {
    if spec.is_null() || group.is_null() || o.is_null() {
        return false;
    }
    // SAFETY: `o` is non-null.
    let or = unsafe { &*o };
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
    // SAFETY: non-throwing C spec predicate check.
    if !unsafe { crate::f2e_f2agg_ffi::spec_count_star_simple(spec, &mut constant_groups) } {
        return false;
    }
    // SAFETY: non-throwing accessor for `or.gd->nrows`.
    let total = unsafe { crate::f2e_f2agg_ffi::gd_nrows(or.gd.cast()) };
    let mut count = total;

    if or.npreds == 1 {
        let decided0 = if or.decided.is_null() {
            false
        } else {
            // SAFETY: `or.decided` has `or.npreds == 1` entry.
            unsafe { *or.decided }
        };
        if !decided0 {
            if or.zones.is_null() || or.preds.is_null() || or.exceptions.is_null() {
                return false;
            }
            // SAFETY: `or.npreds == 1`.
            let zone = unsafe { *or.zones };
            // SAFETY: `or.npreds == 1`.
            let exc0 = unsafe { *or.exceptions };
            // SAFETY: `or.npreds == 1`.
            let op = unsafe { (*or.preds).op };
            if zone.is_null() || exc0 || (op != SIFT_COLOP_ISNULL && op != SIFT_COLOP_NOTNULL) {
                return false;
            }
            // SAFETY: `zone` is non-null.
            let nnull = unsafe { (*zone).nnull };
            count = if op == SIFT_COLOP_ISNULL {
                nnull
            } else {
                total.saturating_sub(nnull)
            };
        }
    }
    if count > 0 || !constant_groups {
        // SAFETY: PG_TRY-guarded C hook merges single count accumulator into `group`.
        unsafe {
            sift_f2e_pg_group_merge_count(group, count, SiftErrBuf::uninit_header().as_mut_ptr())
        };
    }
    true
}
