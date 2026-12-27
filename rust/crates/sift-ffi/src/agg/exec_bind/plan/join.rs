//! plan targets of the aggregate executor's host table.

use sift_pg_agg_exec::host::PlanJoinHooks;

pub const PLAN_JOIN: PlanJoinHooks = PlanJoinHooks {
    #[cfg(feature = "host-pg")]
        // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    sift_agg_resid_filter: |a0, a1, a2, a3| unsafe { crate::agg::plan::join::lookup_found::sift_agg_resid_filter(a0.cast(), a1, a2, a3) },
    #[cfg(feature = "host-pg")]
        // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    sift_agg_resid_filter_head: |a0, a1, a2, a3, a4| unsafe { crate::agg::plan::join::lookup_found::sift_agg_resid_filter_head(a0.cast(), a1, a2, a3, a4) },
    #[cfg(feature = "host-pg")]
    sift_agg_resid_free: |a0| crate::agg::plan::join::lookup_found::sift_agg_resid_free(a0.cast()),
    #[cfg(feature = "host-pg")]
    sift_agg_resid_new: |a0, a1| crate::agg::plan::join::lookup_found::sift_agg_resid_new(a0, a1).cast(),
    #[cfg(feature = "host-pg")]
    sift_series_expand: crate::agg::plan::join::series::sift_series_expand,
    #[cfg(feature = "host-pg")]
    sift_series_in: crate::agg::plan::join::series::sift_series_in,
};
