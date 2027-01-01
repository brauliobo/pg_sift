//! Hooks into `sift-ffi`'s plan side.

crate::agg_exec_hooks! {
    plan_node: PlanNodeHooks;
    #[cfg(feature = "host-pg")] [] safe fn arm_state(state: *mut core::ffi::c_void)->Result<(*mut core::ffi::c_void,*mut core::ffi::c_void), sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [] safe fn arm_scan(state: *mut core::ffi::c_void)->Result<(u32,*mut core::ffi::c_void), sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [] safe fn arm_tree(plan: *mut core::ffi::c_void)->Result<(bool,*mut core::ffi::c_void), sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [] safe fn arm_details(plan: *mut core::ffi::c_void)->Result<(u32,u32,bool), sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [] safe fn group_sort_ref(clause: *mut core::ffi::c_void)->Result<u32, sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [] safe fn scan_plan_qual(state: *mut core::ffi::c_void)->Result<(*mut core::ffi::c_void,*mut core::ffi::c_void), sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [] safe fn dimension_path(root: *mut sift_abi::HostPlannerInfo, rel: *mut sift_abi::HostRel)->Result<*mut sift_pg_base::sys::pg::Path, sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [] safe fn projection_context(expr_context: *mut sift_abi::PgExprContext, slot: *mut core::ffi::c_void, projection: *mut core::ffi::c_void)->Result<*mut core::ffi::c_void, sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn exec_agg_bind_params(st: *mut core::ffi::c_void);
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_rs_col_scan_opfamily_clause(root: *mut sift_abi::HostPlannerInfo, ix: *const sift_abi::HostIndexOptInfo, clause: *const core::ffi::c_void, relid: u32, out: *mut bool) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_key_generic(s: *const crate::abi::spec::CSiftAggSpec, c: *const crate::shared::exec_vexpr_expr_str::CSiftAggCol) -> bool;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_native_datum(v: *const crate::shared::exec_abi_vec::CSiftVec, r: u16, typid: u32, scale: core::ffi::c_int) -> usize;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_numeric_from_words(words: *const u64, nwords: core::ffi::c_int, negative: bool, scale: core::ffi::c_int) -> usize;
    #[cfg(feature = "host-pg")] [extern "C" ] safe fn sift_agg_numeric_nan() -> usize;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_refuse_nan(v: *const crate::shared::exec_abi_vec::CSiftVec, bs: *const crate::abi::vec::CSiftBatchSel);
    #[cfg(feature = "host-pg")] [extern "C" ] safe fn sift_agg_result_vec_type(typid: u32) -> u32;
    #[cfg(feature = "host-pg")] [extern "C" ] safe fn sift_agg_type_native(typid: u32) -> bool;
    #[cfg(feature = "host-pg")] [] safe fn sift_agg_vec_type_of(typid: u32) -> u32;
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_agg_explain_grouping(spec: *const crate::abi::spec::CSiftAggSpec, keys: *mut sift_abi::PgList, es: *mut sift_abi::PgExplainState);
    #[cfg(feature = "host-pg")] [] safe fn sift_agg_explain_parallel_strategy(strategy: core::ffi::c_int) -> *const core::ffi::c_char;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_deparse_planning(root: *mut sift_abi::HostPlannerInfo, e: *mut sift_abi::PgNode, prefix: bool) -> *mut core::ffi::c_char;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_explain(es: *mut sift_abi::PgExplainState, st_ptr: *const crate::abi::spec::CSiftAggExplainStats, simd: *const core::ffi::c_char, workers_launched: core::ffi::c_int, workers_planned: core::ffi::c_int);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_rs_gpu_cpu_rows_cb(arg: *const core::ffi::c_void, gen_id: u64, granule: u32) -> *const u64;
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_agg_agg_linear(spec_ptr: *const crate::abi::spec::CSiftAggSpec, a_ptr: *const crate::abi::spec::CSiftAggCall, lin_ptr: *mut crate::group::cube_approx::CSiftAggLinear) -> bool;
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_agg_fifo_close(f: *mut core::ffi::c_void);
    #[cfg(feature = "host-pg")] [] safe fn pipe_is_pure(p: sift_pg_base::pg::borrow::PgRef<'_, crate::abi::spec::CSiftAggPipe>, no_gate: bool) -> bool;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_vec_col(spec: *const crate::abi::spec::CSiftAggSpec, v: core::ffi::c_int) -> *const crate::shared::exec_vexpr_expr_str::CSiftAggCol;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_vec_fclause(spec: *const crate::abi::spec::CSiftAggSpec, v: core::ffi::c_int) -> core::ffi::c_int;
}
