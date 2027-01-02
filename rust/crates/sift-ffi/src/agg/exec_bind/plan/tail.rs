use sift_pg_agg_exec::host::PlanTailHooks;
#[cfg(feature = "host-pg")]
use sift_pg_base::pg::borrow::PgRefOpt;
pub const PLAN_TAIL: PlanTailHooks = PlanTailHooks {
    #[cfg(feature = "host-pg")]
    sift_agg_rows_count_of: |q| crate::agg::plan::tail::topk_hooks::sift_agg_rows_count_of(q).as_ptr().cast(),
    #[cfg(feature = "host-pg")]
    sift_agg_topk_items: crate::agg::plan::tail::topk_hooks::sift_agg_topk_items,
    #[cfg(feature = "host-pg")]
    sift_agg_topk_of: crate::agg::plan::tail::topk_hooks::sift_agg_topk_of,
};
