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
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_rs_gpu_bin_base(date_source: bool, stride_us: i64, origin: i64, base_out: *mut i64) -> bool;
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_rs_gpu_build_cpu_rows(raw: *const crate::shared::plan::node_gpu::CGpuRawGranule, ngran: u32, skip_out: *mut u64, nskip_out: *mut core::ffi::c_int) -> *mut core::ffi::c_void;
    #[cfg(feature = "host-pg")] [] safe fn sift_rs_gpu_cmp_op(strat: core::ffi::c_int, neg_strat: core::ffi::c_int) -> core::ffi::c_int;
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_rs_gpu_compare_type(var_typid: u32, const_typid: u32, cmp: core::ffi::c_int, type_out: *mut u32) -> bool;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_rs_gpu_cpu_rows_cb(arg: *const core::ffi::c_void, gen_id: u64, granule: u32) -> *const u64;
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_rs_gpu_dedup_gens(gens: *mut u64, ngran: u32) -> core::ffi::c_int;
    #[cfg(feature = "host-pg")] [] safe fn sift_rs_gpu_device_shape(gpu_mode: core::ffi::c_int, nderive: core::ffi::c_int, has_vqual: bool, nsets: core::ffi::c_int, nfuncs: core::ffi::c_int, naggs: core::ffi::c_int, has_jsonqual: bool, all_keys_plain: bool, all_aggs_plain: bool) -> bool;
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_rs_gpu_device_topk(having: bool, topk: u32, ntopk: core::ffi::c_int, nkeys: core::ffi::c_int, naggs: core::ffi::c_int, items: *const crate::shared::plan::node_gpu::CGpuTopkItem, nitems: core::ffi::c_int, out: *mut crate::shared::plan::node_gpu::CGpuVkTopk);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_rs_gpu_drop_cpu_rows(ptr: *mut core::ffi::c_void);
    #[cfg(feature = "host-pg")] [] safe fn sift_rs_gpu_in_list_ok(var_typid: u32, elem_typid: u32, nin: core::ffi::c_int) -> bool;
    #[cfg(feature = "host-pg")] [] safe fn sift_rs_gpu_is_text(typid: u32) -> bool;
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_rs_gpu_slot_of_leaf(leaves: *mut core::ffi::c_int, ncols: *mut core::ffi::c_int, max_cols: core::ffi::c_int, leaf: core::ffi::c_int) -> core::ffi::c_int;
    #[cfg(feature = "host-pg")] [] safe fn sift_rs_gpu_topn_forced(gpu_mode: core::ffi::c_int, nkeys: core::ffi::c_int, with_ties: bool, key0_typid: u32) -> bool;
    #[cfg(feature = "host-pg")] [] safe fn sift_rs_gpu_topn_shape(nkeys: core::ffi::c_int, with_ties: bool, key0_typid: u32) -> bool;
    #[cfg(feature = "host-pg")] [] safe fn sift_rs_gpu_vec_type(typid: u32) -> u32;
    #[cfg(feature = "host-pg")] [] safe fn sift_rs_gpu_zone_domain(typid: u32) -> bool;
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_agg_agg_linear(spec_ptr: *const crate::abi::spec::CSiftAggSpec, a_ptr: *const crate::abi::spec::CSiftAggCall, lin_ptr: *mut crate::group::cube_approx::CSiftAggLinear) -> bool;
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_agg_fifo_close(f: *mut core::ffi::c_void);
    #[cfg(feature = "host-pg")] [] safe fn pipe_is_pure(p: sift_pg_base::pg::borrow::PgRef<'_, crate::abi::spec::CSiftAggPipe>, no_gate: bool) -> bool;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_vec_col(spec: *const crate::abi::spec::CSiftAggSpec, v: core::ffi::c_int) -> *const crate::shared::exec_vexpr_expr_str::CSiftAggCol;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_vec_fclause(spec: *const crate::abi::spec::CSiftAggSpec, v: core::ffi::c_int) -> core::ffi::c_int;
}
