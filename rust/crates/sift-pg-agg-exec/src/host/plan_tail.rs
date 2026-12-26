//! Hooks into `sift-ffi`'s plan side.

crate::agg_exec_hooks! {
    plan_tail: PlanTailHooks;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_rows_count_of(q: *const core::ffi::c_void) -> *mut core::ffi::c_void;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_topk_items(q: *const core::ffi::c_void, scan_tlist: *const core::ffi::c_void, s: *mut crate::abi::spec::CSiftAggSpec) -> bool;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_topk_of(q: *const core::ffi::c_void) -> u32;
}
