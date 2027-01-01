#[cfg(feature = "host-pg")]
use crate::agg::plan::join::lookup_found;
use sift_pg_agg_exec::host::PlanJoinHooks;
#[cfg(feature = "host-pg")]
use sift_pg_base::pg::borrow::PgRef;
pub const PLAN_JOIN: PlanJoinHooks = {
    #[cfg(not(feature = "host-pg"))]
    {
        PlanJoinHooks {}
    }
    #[cfg(feature = "host-pg")]
    unsafe {
        PlanJoinHooks {
            sift_agg_resid_filter: |resid, dim, limit, cols, batch| {
                let res = &mut *resid.as_ptr().cast();
                match limit {
                    Some(0) => (),
                    Some(n) => lookup_found::sift_agg_resid_filter_head(res, dim, n, cols, batch),
                    None => lookup_found::sift_agg_resid_filter(res, dim, cols, batch),
                }
            },
            sift_agg_resid_free: |resid| lookup_found::sift_agg_resid_free(&*resid.as_ptr().cast()),
            sift_agg_resid_new: |cx, ext| {
                PgRef::from_raw(lookup_found::sift_agg_resid_new(PgRef::from_raw(cx.as_ptr())?, ext)?.as_ptr().cast())
            },
            sift_series_expand: |input, cur, row, val, valid| {
                crate::agg::plan::join::series::sift_series_expand(input, cur, row, val, valid)
            },
            sift_series_in: crate::agg::plan::join::series::sift_series_in,
        }
    }
};
