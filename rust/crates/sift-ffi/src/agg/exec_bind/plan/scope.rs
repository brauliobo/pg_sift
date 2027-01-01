use sift_pg_agg_exec::host::PlanScopeHooks;
#[cfg(feature = "host-pg")]
use sift_pg_base::pg::borrow::PgRef;
pub const PLAN_SCOPE: PlanScopeHooks = PlanScopeHooks {
    #[cfg(feature = "host-pg")]
    sift_agg_scope_route_free: crate::agg::plan::scope::route_cache::sift_agg_scope_route_free,
    #[cfg(feature = "host-pg")]
    sift_agg_scope_route_bind_star: crate::agg::plan::scope::route_plan::sift_agg_scope_route_bind_star,
    #[cfg(feature = "host-pg")]
    sift_agg_scope_route_clear_star: crate::agg::plan::scope::route_plan::sift_agg_scope_route_clear_star,
    #[cfg(feature = "host-pg")]
    sift_agg_scope_route_explain: crate::agg::plan::scope::route_plan::explain_route,
    #[cfg(feature = "host-pg")]
    sift_agg_scope_routers_equal: |a0, a1| unsafe {
        crate::agg::plan::scope::route_plan::sift_agg_scope_routers_equal(
            PgRef::from_raw(a0.cast()),
            PgRef::from_raw(a1.cast()),
        )
    },
};
