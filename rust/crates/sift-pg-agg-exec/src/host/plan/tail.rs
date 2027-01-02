//! Hooks into `sift-ffi`'s plan side.

crate::agg_exec_hooks! {
    plan_tail: PlanTailHooks;
    #[cfg(feature = "host-pg")] [] safe fn sift_agg_rows_count_of(q: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_abi::PgNode>>) -> *mut sift_abi::PgList;
    #[cfg(feature = "host-pg")] [] safe fn sift_agg_topk_items(q: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::Query>>, scan_tlist: sift_pg_base::pg::borrow::PgListRef<'_, sift_pg_base::sys::pg::TargetEntry>, s: &mut crate::abi::spec::CSiftAggSpec) -> bool;
    #[cfg(feature = "host-pg")] [] safe fn sift_agg_topk_of(q: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_abi::PgNode>>) -> u32;
}
