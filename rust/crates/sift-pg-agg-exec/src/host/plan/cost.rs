crate::agg_exec_hooks! {
    plan_cost: PlanCostHooks;
    [] safe fn sift_card_mean(cs: &core::ffi::c_void) -> f64;
}
