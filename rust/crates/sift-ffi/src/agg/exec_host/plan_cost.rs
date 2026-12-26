//! plan targets of the aggregate executor's host table.

use sift_pg_agg_exec::host::PlanCostHooks;

pub const PLAN_COST: PlanCostHooks = PlanCostHooks {
    // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    sift_card_mean: |a0| unsafe { crate::agg::plan::cost::model::sift_card_mean(a0.cast()) },
};
