use sift_pg_agg_exec::host::PlanScopeHooks;
pub const PLAN_SCOPE: PlanScopeHooks = PlanScopeHooks {
    #[cfg(feature = "host-pg")]
    sift_agg_scope_route_free: crate::agg::plan::scope::route_cache::sift_agg_scope_route_free,
    #[cfg(feature = "host-pg")]
    sift_agg_scope_route_bind_star:
        crate::agg::plan::scope::route_plan::sift_agg_scope_route_bind_star,
    #[cfg(feature = "host-pg")]
    sift_agg_scope_route_clear_star:
        crate::agg::plan::scope::route_plan::sift_agg_scope_route_clear_star,
    #[cfg(feature = "host-pg")]
    sift_agg_scope_route_explain: crate::agg::plan::scope::route_plan::sift_agg_scope_route_explain,
    #[cfg(feature = "host-pg")]
    sift_agg_scope_routers_equal: |a0, a1| unsafe {
        crate::agg::plan::scope::route_plan::sift_agg_scope_routers_equal(a0.cast(), a1.cast())
    },
};
