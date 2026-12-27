//! Hooks into `sift-ffi`'s plan side.

crate::agg_exec_hooks! {
    plan_join: PlanJoinHooks;
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_agg_resid_filter(r: *mut core::ffi::c_void, dim: core::ffi::c_int, cols: *const *const crate::shared::exec_abi_vec::CSiftVec, bs: *mut crate::abi::vec::CSiftBatchSel);
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_agg_resid_filter_head(r: *mut core::ffi::c_void, dim: core::ffi::c_int, n: core::ffi::c_int, cols: *const *const crate::shared::exec_abi_vec::CSiftVec, bs: *mut crate::abi::vec::CSiftBatchSel);
    #[cfg(feature = "host-pg")] [] safe fn sift_agg_resid_free(r: *mut core::ffi::c_void);
    #[cfg(feature = "host-pg")] [] safe fn sift_agg_resid_new(cx: *mut core::ffi::c_void, x: *const crate::abi::spec::CSiftAggExt) -> *mut core::ffi::c_void;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_series_expand(input: *const crate::shared::plan::join_series::CSiftSeriesIn, cur: *mut sift_planner::join::exec::CSiftSeriesCursor, row: *mut u32, val: *mut i64, valid: *mut u64, cap: u32) -> u32;
    #[cfg(feature = "host-pg")] [extern "C" ] safe fn sift_series_in(typid: u32, step: i64, left: bool) -> crate::shared::plan::join_series::CSiftSeriesIn;
}
