//! Hooks into `sift-ffi`'s plan side.

crate::agg_exec_hooks! {
    plan_qual: PlanQualHooks;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_bq_filter(bq: *mut core::ffi::c_void, bs: *mut core::ffi::c_void);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_bq_open(cx: *mut core::ffi::c_void, q: *const core::ffi::c_void, inp: *const core::ffi::c_void, col: *const core::ffi::c_void, arg: *mut core::ffi::c_void, ex: *const core::ffi::c_void, ord: bool) -> *mut core::ffi::c_void;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_doc_chain(e: *const core::ffi::c_void, path: *mut *mut core::ffi::c_void) -> *const core::ffi::c_void;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_qual_eval_null_test(guard: *const core::ffi::c_void, params: *mut core::ffi::c_void, result: *mut bool) -> bool;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_qual_optional_param(clause: *const core::ffi::c_void, guard_out: *mut *mut core::ffi::c_void) -> *mut core::ffi::c_void;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_qual_scankeys(ps: *mut core::ffi::c_void, jsonqual: *mut core::ffi::c_void, index: *mut sift_abi::HostRel, quals: *mut core::ffi::c_void, extra: core::ffi::c_int, keys: *mut *mut core::ffi::c_void, nkeys: *mut core::ffi::c_int, rtkeys: *mut *mut core::ffi::c_void, nrt: *mut core::ffi::c_int);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_source_over_quals(cx: *mut core::ffi::c_void, inner: *mut core::ffi::c_void, inp: *const core::ffi::c_void, sq: *const core::ffi::c_void) -> *mut core::ffi::c_void;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_split_quals(cx: *mut core::ffi::c_void, root: *mut sift_abi::HostPlannerInfo, quals: *const core::ffi::c_void, relid: u32, params: *mut core::ffi::c_void, inp: *mut core::ffi::c_void, out: *mut core::ffi::c_void) -> bool;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_split_quals_columns(inp: *mut core::ffi::c_void, sq: *const core::ffi::c_void);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_bind_params(spec_ptr: *mut crate::abi::spec::CSiftAggSpec, params: *mut core::ffi::c_void);
}
