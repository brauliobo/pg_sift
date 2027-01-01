use sift_pg_agg_exec::host::PlanTailHooks;
#[cfg(feature = "host-pg")]
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
pub const PLAN_TAIL: PlanTailHooks = PlanTailHooks {
    #[cfg(feature = "host-pg")]
    sift_agg_rows_count_of: |q| unsafe {
        crate::agg::plan::tail::topk_hooks::sift_agg_rows_count_of(PgRef::from_raw(q.cast())).as_ptr().cast()
    },
    #[cfg(feature = "host-pg")]
    sift_agg_topk_items: |q, l, s| unsafe {
        crate::agg::plan::tail::topk_hooks::sift_agg_topk_items(
            PgRef::from_raw(q),
            PgListRef::from_raw(l.cast()),
            &mut *s,
        )
    },
    #[cfg(feature = "host-pg")]
    sift_agg_topk_of: |q| unsafe { crate::agg::plan::tail::topk_hooks::sift_agg_topk_of(PgRef::from_raw(q.cast())) },
};
