use sift_pg_agg_exec::host::PlanCostHooks;
pub const PLAN_COST: PlanCostHooks = PlanCostHooks {
    sift_card_mean: |a0| unsafe { crate::agg::plan::cost::model::sift_card_mean(core::ptr::from_ref(a0).cast()) },
};
