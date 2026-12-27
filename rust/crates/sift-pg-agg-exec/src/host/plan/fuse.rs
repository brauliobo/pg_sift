//! Hooks into `sift-ffi`'s plan side.

crate::agg_exec_hooks! {
    plan_fuse: PlanFuseHooks;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_fuse_detach(arm: *mut crate::shared::plan::fuse_scope::CSiftAggFuseArm);
}
