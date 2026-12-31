use sift_pg_agg_exec::host::PlanJoinHooks;
pub const PLAN_JOIN: PlanJoinHooks = PlanJoinHooks {
    #[cfg(feature = "host-pg")]
    sift_agg_resid_filter: crate::agg::plan::join::lookup_found::sift_agg_resid_filter,
    #[cfg(feature = "host-pg")]
    sift_agg_resid_filter_head: crate::agg::plan::join::lookup_found::sift_agg_resid_filter_head,
    #[cfg(feature = "host-pg")]
    sift_agg_resid_free: |a0| {
        if let Some(r) = unsafe { a0.cast::<crate::agg::plan::join::lookup_found::CSiftAggResid>().as_ref() } {
            crate::agg::plan::join::lookup_found::sift_agg_resid_free(r);
        }
    },
    #[cfg(feature = "host-pg")]
    sift_agg_resid_new: |a0, a1| {
        let (Some(cx), Some(ext)) = (unsafe { (sift_pg_base::pg::borrow::PgRef::from_raw(a0), a1.as_ref()) }) else {
            return core::ptr::null_mut();
        };
        crate::agg::plan::join::lookup_found::sift_agg_resid_new(cx, ext).cast()
    },
    #[cfg(feature = "host-pg")]
    sift_series_expand: crate::agg::plan::join::series::sift_series_expand,
    #[cfg(feature = "host-pg")]
    sift_series_in: crate::agg::plan::join::series::sift_series_in,
};
