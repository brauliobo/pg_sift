#[cfg(feature = "host-pg")]
use sift_abi::handles::ParamListInfoData;
crate::agg_exec_hooks! {
    plan_qual: PlanQualHooks;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_bq_filter(bq: *mut sift_abi::handles::SiftAggBq, bs: *mut sift_abi::handles::SiftBatchSel);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_bq_open(cx: *mut sift_abi::HostMemCtx, q: *const sift_abi::PgList, inp: *const sift_abi::handles::SiftAggInput, col: *const core::ffi::c_void, arg: *mut core::ffi::c_void, ex: *const sift_abi::handles::SiftAggExec, ord: bool) -> *mut sift_abi::handles::SiftAggBq;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_doc_chain(e: *const sift_abi::handles::Expr, path: *mut *mut sift_abi::PgList) -> *const sift_abi::handles::Var;
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_agg_qual_eval_null_test(guard: *const sift_abi::handles::NullTest, params: *mut sift_abi::handles::ParamListInfoData, result: *mut bool) -> bool;
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_agg_qual_optional_param(clause: *const sift_abi::handles::Expr, guard_out: *mut *mut sift_abi::handles::NullTest) -> *mut sift_abi::handles::Expr;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_qual_scankeys(ps: *mut sift_abi::handles::PlanState, jsonqual: *mut sift_abi::PgList, index: *mut sift_abi::HostRel, quals: *mut sift_abi::PgList, extra: core::ffi::c_int, keys: *mut *mut sift_abi::handles::ScanKeyData, nkeys: *mut core::ffi::c_int, rtkeys: *mut *mut sift_abi::handles::IndexRuntimeKeyInfo, nrt: *mut core::ffi::c_int);
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_agg_source_over_quals(cx: *mut sift_abi::HostMemCtx, inner: *mut sift_abi::handles::SiftAggSource, inp: *const sift_abi::handles::SiftAggInput, sq: *const core::ffi::c_void) -> *mut sift_abi::handles::SiftAggSource;
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_agg_split_quals(cx: *mut sift_abi::HostMemCtx, root: *mut sift_abi::HostPlannerInfo, quals: *const sift_abi::PgList, relid: u32, params: *mut sift_abi::handles::ParamListInfoData, inp: *mut sift_abi::handles::SiftAggInput, out: *mut core::ffi::c_void) -> bool;
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_agg_split_quals_columns(inp: *mut sift_abi::handles::SiftAggInput, sq: *const core::ffi::c_void);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_bind_params(spec_ptr: *mut crate::abi::spec::CSiftAggSpec, params: *mut ParamListInfoData);
}
