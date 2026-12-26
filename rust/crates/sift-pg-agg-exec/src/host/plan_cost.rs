//! Hooks into `sift-ffi`'s plan side.

crate::agg_exec_hooks! {
    plan_cost: PlanCostHooks;
    [unsafe ] unsafe fn sift_card_mean(cs: *const core::ffi::c_void) -> f64;
}
