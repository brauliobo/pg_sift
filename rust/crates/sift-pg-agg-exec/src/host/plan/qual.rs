#[cfg(feature = "host-pg")]
use sift_pg_base::sys::pg::ParamListInfoData;
crate::agg_exec_hooks! {
    plan_qual: PlanQualHooks;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_bq_filter(bq: *mut sift_abi::handles::SiftAggBq, bs: *mut sift_abi::handles::SiftBatchSel);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_bq_open(cx: *mut sift_abi::HostMemCtx, q: *const sift_abi::PgList, inp: *const sift_abi::handles::SiftAggInput, col: crate::shared::plan::abi_unnest::SiftAggBqCol, arg: *mut core::ffi::c_void, ex: *const sift_abi::handles::SiftAggExec, ord: bool) -> *mut sift_abi::handles::SiftAggBq;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_doc_chain(e: *const sift_pg_base::sys::pg::Expr, path: *mut *mut sift_abi::PgList) -> *const sift_pg_base::sys::pg::Var;
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_agg_qual_eval_null_test(guard: *const sift_pg_base::sys::pg::NullTest, params: *mut sift_pg_base::sys::pg::ParamListInfoData, result: *mut bool) -> bool;
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_agg_qual_optional_param(clause: *const sift_pg_base::sys::pg::Expr, guard_out: *mut *mut sift_pg_base::sys::pg::NullTest) -> *mut sift_pg_base::sys::pg::Expr;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_qual_scankeys(ps: *mut sift_pg_base::sys::pg::PlanState, jsonqual: *mut sift_abi::PgList, index: *mut sift_abi::HostRel, quals: *mut sift_abi::PgList, extra: core::ffi::c_int, keys: *mut *mut sift_pg_base::sys::pg::ScanKeyData, nkeys: *mut core::ffi::c_int, rtkeys: *mut *mut sift_pg_base::sys::pg::IndexRuntimeKeyInfo, nrt: *mut core::ffi::c_int);
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_agg_source_over_quals(cx: *mut sift_abi::HostMemCtx, inner: *mut sift_abi::handles::SiftAggSource, inp: *const sift_abi::handles::SiftAggInput, sq: *const core::ffi::c_void) -> *mut sift_abi::handles::SiftAggSource;
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_agg_split_quals(cx: *mut sift_abi::HostMemCtx, root: *mut sift_abi::HostPlannerInfo, quals: *const sift_abi::PgList, relid: u32, params: *mut sift_pg_base::sys::pg::ParamListInfoData, inp: *mut sift_abi::handles::SiftAggInput, out: *mut core::ffi::c_void) -> bool;
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_agg_split_quals_columns(inp: *mut sift_abi::handles::SiftAggInput, sq: *const core::ffi::c_void);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_bind_params(spec_ptr: *mut crate::abi::spec::CSiftAggSpec, params: *mut ParamListInfoData);
}
