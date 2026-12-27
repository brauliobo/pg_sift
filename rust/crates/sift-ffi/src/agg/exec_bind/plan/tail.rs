//! plan targets of the aggregate executor's host table.

use sift_pg_agg_exec::host::PlanTailHooks;

pub const PLAN_TAIL: PlanTailHooks = PlanTailHooks {
    #[cfg(feature = "host-pg")]
    sift_agg_rows_count_of: crate::agg::plan::tail::topk_hooks::sift_agg_rows_count_of,
    #[cfg(feature = "host-pg")]
    sift_agg_topk_items: crate::agg::plan::tail::topk_hooks::sift_agg_topk_items,
    #[cfg(feature = "host-pg")]
    sift_agg_topk_of: crate::agg::plan::tail::topk_hooks::sift_agg_topk_of,
};
