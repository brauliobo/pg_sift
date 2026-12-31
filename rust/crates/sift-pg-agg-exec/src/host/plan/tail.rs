//! Hooks into `sift-ffi`'s plan side.

crate::agg_exec_hooks! {
    plan_tail: PlanTailHooks;
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_agg_rows_count_of(q: *const sift_pg_base::sys::pg::Query) -> *mut sift_abi::PgList;
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_agg_topk_items(q: *const sift_pg_base::sys::pg::Query, scan_tlist: *const sift_abi::PgList, s: *mut crate::abi::spec::CSiftAggSpec) -> bool;
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_agg_topk_of(q: *const sift_pg_base::sys::pg::Query) -> u32;
}
