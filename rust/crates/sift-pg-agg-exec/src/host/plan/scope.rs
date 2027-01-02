//! Hooks into `sift-ffi`'s plan side.

crate::agg_exec_hooks! {
    plan_scope: PlanScopeHooks;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_scope_route_free(r: *mut crate::shared::plan::scope_route_cache::CSiftAggScopeRoute);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_scope_route_bind_star(spec: *mut core::ffi::c_void, sources: *mut crate::abi::win_topn::CSiftAggScanSrc, nsources: core::ffi::c_int, star: *mut core::ffi::c_void, snap: *mut sift_abi::HostSnap, cx: *mut core::ffi::c_void);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_scope_route_clear_star(spec: *mut core::ffi::c_void, sources: *mut crate::abi::win_topn::CSiftAggScanSrc, nsources: core::ffi::c_int);
    #[cfg(feature = "host-pg")] [] safe fn sift_agg_scope_route_explain(r: &crate::shared::plan::scope_route_cache::CSiftAggScopeRoute, indexoid: u32, es: &sift_abi::PgExplainState) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [] safe fn sift_agg_scope_routers_equal(a: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_abi::PgNode>>, b: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_abi::PgNode>>) -> bool;
}
