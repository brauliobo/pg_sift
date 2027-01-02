//! Hooks into `sift-ffi`'s plan side.

#[cfg(feature = "host-pg")]
use sift_pg_base::{
    pg::borrow::PgRef,
    sys::pg::{Plan, PlanState},
};

crate::agg_exec_hooks! {
    plan_node: PlanNodeHooks;
    #[cfg(feature = "host-pg")] [] safe fn arm_state(state: PgRef<'_, PlanState>) -> Result<(Option<PgRef<'_, PlanState>>, PgRef<'_, Plan>), sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [] safe fn arm_scan(state: PgRef<'_, PlanState>) -> Result<(bool, Option<PgRef<'_, PlanState>>), sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [] safe fn arm_tree(plan: PgRef<'_, Plan>) -> Result<(bool, bool), sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [] safe fn arm_details(plan: PgRef<'_, Plan>) -> Result<(u32,u32,bool), sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [] safe fn scan_plan_qual(state: &sift_abi::handles::SiftAggState) -> Result<bool, sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [] safe fn exec_agg_bind_params(st: Option<PgRef<'_, sift_abi::PgNode>>);
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_rs_col_scan_opfamily_clause(root: *mut sift_abi::HostPlannerInfo, ix: *const sift_abi::HostIndexOptInfo, clause: *const core::ffi::c_void, relid: u32) -> Result<bool, sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [] safe fn sift_agg_key_generic(spec: &crate::abi::spec::CSiftAggSpec, col: &crate::shared::exec_vexpr_expr_str::CSiftAggCol) -> bool;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_native_datum(v: *const crate::shared::exec_abi_vec::CSiftVec, r: u16, typid: u32, scale: core::ffi::c_int) -> usize;
    #[cfg(feature = "host-pg")] [extern "C" ] safe fn sift_agg_vec_datum(v: Option<&crate::shared::exec_abi_vec::CSiftVec>, r: u16, typid: u32, scale: core::ffi::c_int, isnull: Option<&mut bool>) -> usize;
    #[cfg(feature = "host-pg")] [] safe fn sift_agg_numeric_from_words(words: &[u64], negative: bool, scale: core::ffi::c_int) -> usize;
    #[cfg(feature = "host-pg")] [extern "C" ] safe fn sift_agg_numeric_nan() -> usize;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_refuse_nan(v: *const crate::shared::exec_abi_vec::CSiftVec, bs: *const crate::abi::vec::CSiftBatchSel);
    #[cfg(feature = "host-pg")] [extern "C" ] safe fn sift_agg_result_vec_type(typid: u32) -> u32;
    #[cfg(feature = "host-pg")] [extern "C" ] safe fn sift_agg_type_native(typid: u32) -> bool;
    #[cfg(feature = "host-pg")] [] safe fn sift_agg_vec_type_of(typid: u32) -> u32;
    #[cfg(feature = "host-pg")] [] safe fn sift_agg_explain_grouping(spec: &crate::abi::spec::CSiftAggSpec, keys: &[&core::ffi::CStr], es: &sift_abi::PgExplainState) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [] safe fn sift_agg_explain_parallel_strategy(strategy: core::ffi::c_int) -> *const core::ffi::c_char;
    #[cfg(feature = "host-pg")] [] safe fn sift_agg_deparse_planning(root: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::PlannerInfo>, e: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::Node>, prefix: bool) -> Result<String, sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_explain(es: *mut sift_abi::PgExplainState, st_ptr: *const crate::abi::spec::CSiftAggExplainStats, simd: *const core::ffi::c_char, workers_launched: core::ffi::c_int, workers_planned: core::ffi::c_int);
    #[cfg(feature = "host-pg")] [] safe fn sift_agg_agg_linear(spec: &crate::abi::spec::CSiftAggSpec, a: &crate::abi::spec::CSiftAggCall) -> Option<crate::group::cube_approx::CSiftAggLinear>;
    #[cfg(feature = "host-pg")] [] safe fn sift_agg_fifo_close(f: &mut crate::pipe::stream_exec::CSiftAggFifo) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [] safe fn pipe_is_pure(p: sift_pg_base::pg::borrow::PgRef<'_, crate::abi::spec::CSiftAggPipe>, no_gate: bool) -> bool;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_vec_col(spec: *const crate::abi::spec::CSiftAggSpec, v: core::ffi::c_int) -> *const crate::shared::exec_vexpr_expr_str::CSiftAggCol;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_vec_fclause(spec: *const crate::abi::spec::CSiftAggSpec, v: core::ffi::c_int) -> core::ffi::c_int;
    #[cfg(all(feature = "host-pg", feature = "testing"))] [] safe fn sift_agg_choose_workers_test(input: &sift_abi::handles::SiftCostInputs, selectivity: f64, is_preagg: bool, is_streaming: bool, fixed_cost: f64, max_workers: core::ffi::c_int, startup_out: &mut f64, total_out: &mut f64) -> core::ffi::c_int;
    #[cfg(all(feature = "host-pg", feature = "testing"))] [unsafe] unsafe fn zone_open_session() -> Option<core::ptr::NonNull<sift_abi::handles::ZoneOff>>;
}
