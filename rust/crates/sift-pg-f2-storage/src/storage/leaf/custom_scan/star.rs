use core::ffi::c_void;
use sift_abi::handles::{
    Const, Expr, NestLoopParam, OpExpr, Param, ParamListInfoData, PlanState, ScanKeyData,
    SiftAggBq, SiftAggCall, SiftAggCol, SiftAggDerive, SiftAggElemEval, SiftAggExt, SiftAggGSink,
    SiftAggGroup, SiftAggInput, SiftAggPgExpr, SiftAggPgIn, SiftAggPgItem, SiftAggPipe,
    SiftAggPipeGate, SiftAggRecFn, SiftAggRowTests, SiftAggScanStats, SiftAggSpec, SiftAggStarRun,
    SiftAggStreamIn, SiftAggXElem, SiftBatchSel, SiftColPred, SiftColValue, SiftParPlan,
    SiftParWordShape, SiftPendDelIndex, SiftScopeRouter, SiftStarPush, SiftUnEmit, SiftUnLayout,
    SiftUnPairBuf, SiftUnnestIn, SiftVec, SiftVxOut, UnRun,
};
use sift_abi::{SiftErrBuf, SiftStatus};
sift_pg_base::pg_status! {
    pub fn sift_pg_f2exec_agg_star_open_raw(p_0: *mut c_void, p_1: *mut c_void);
    pub fn sift_pg_f2exec_agg_star_next_raw(p_0: *mut c_void, b_0: *mut bool);
    pub fn sift_pg_f2exec_agg_star_attach(p_0: *mut c_void, p_1: *mut c_void);
    pub(super) fn sift_pg_f2exec_outer_plan_state(p_0: *mut *mut c_void, p_1: *mut *mut sift_abi::PgList, p_2: *mut *mut PlanState, p_3: *mut *mut PlanState, p_4: *mut *mut PlanState, p_5: *mut *mut PlanState, p_6: *mut *mut sift_abi::PgList, p_7: *mut *mut sift_abi::PgList, p_8: *mut *mut sift_abi::PgList, p_9: *mut *mut ParamListInfoData, w_0: *mut u32, w_1: *mut u32, w_2: *mut u32, w_3: *mut u32, s_0: *mut i32, s_1: *mut i32);
    pub(super) fn sift_pg_f2exec_exec_rt_fetch(p_0: *mut *mut PlanState, w_0: *mut u32, w_1: *mut u32, b_0: *mut bool);
    pub(super) fn sift_pg_f2exec_paramno(p_0: *mut *mut NestLoopParam, s_0: *mut i32, s_1: *mut i32, s_2: *mut i32, b_0: *mut bool);
    pub(super) fn sift_pg_f2exec_int_key(p_0: *mut *mut ParamListInfoData, i_0: *mut i64, u_0: *mut u64, w_0: *mut u32, s_1: *mut i32, b_0: *mut bool);
    pub(super) fn sift_pg_f2exec_int_key_202_1(i_0: *mut i64, u_0: u64, w_1: u32);
    pub(super) fn sift_pg_f2exec_agg_pgexpr_exec(p_0: *mut sift_abi::PgNode, b_0: *mut bool);
    #[link_name = "sift_pg_f2scan_agg_pgexpr_item"]
    pub(super) fn sift_pg_f2exec_agg_pgexpr_item(p_0: *mut SiftAggSpec, p_1: *mut SiftAggDerive, p_2: *mut SiftAggPgItem);
    pub(super) fn sift_pg_f2exec_agg_pgexpr_reset_cache(p_0: *mut SiftAggPgExpr);
    pub(super) fn sift_pg_f2exec_agg_pgexpr_open(p_0: *mut *mut sift_abi::HostMemCtx, p_1: *mut PlanState, p_2: *mut Expr, p_3: *mut sift_abi::PgList, p_4: *mut SiftAggPgIn, s_1: i32);
    pub(super) fn sift_pg_f2exec_agg_pgexpr_eval_one(p_0: *mut SiftAggPgExpr, p_1: *mut *const sift_abi::handles::SiftVec);
    pub(super) fn sift_pg_f2exec_agg_folds_overflow(p_0: *mut *mut SiftAggCall, w_0: *mut u32, w_1: *mut u32, b_0: *mut bool, b_1: *mut bool, b_2: *mut bool);
    pub(super) fn sift_pg_f2exec_set_covers_i64(p_0: *mut i64, i_0: i64, i_1: i64, w_1: u32, b_0: *mut bool);
    pub(super) fn sift_pg_f2exec_agg_star_scan_keys(p_0: *mut *mut c_void, p_1: *mut sift_abi::HostRel, p_2: *mut ScanKeyData, s_1: i32, s_2: i32, s_3: *mut i32);
    pub(super) fn sift_pg_f2exec_sink(p_0: *mut SiftAggPipe, p_1: *mut SiftBatchSel);
    #[link_name = "sift_pg_f2scan_agg_vet_begin"]
    pub fn sift_pg_f2exec_agg_vet_begin(p_0: *mut c_void, p_1: *mut sift_abi::HostRel, p_2: *mut sift_abi::HostSnap, p_3: *mut c_void);
    pub(super) fn sift_pg_f2exec_agg_bq_open(p_0: *mut *mut c_void, p_1: *mut SiftAggInput, p_2: *mut c_void, p_3: *mut c_void);
    pub(super) fn sift_pg_f2exec_agg_bq_filter(p_0: *mut SiftAggBq, p_1: *mut SiftBatchSel);
    pub(super) fn sift_pg_f2exec_agg_elem_eval(p_0: *mut SiftAggElemEval, p_1: *mut SiftVec, p_2: *mut SiftUnnestIn, p_3: *mut u64, w_1: u32, w_2: u32);
    pub(super) fn sift_pg_f2exec_agg_elem_col_vec(p_0: *mut SiftAggXElem, p_1: *mut c_void, p_2: *mut u64, p_3: *mut sift_abi::HostMemCtx, p_4: *mut *mut SiftVec, w_1: u32, w_2: u32, s_1: i32);
    pub(super) fn sift_pg_f2exec_f2_agg_zone_tests(p_0: *mut *mut c_void, p_1: *mut sift_abi::HostRel, p_2: *mut SiftAggStarRun, p_3: *mut SiftAggScanStats, s_1: *mut i32);
    pub(super) fn sift_pg_f2exec_un_setup(p_0: *mut SiftUnEmit, p_1: *mut SiftUnLayout, p_2: *mut SiftAggGroup, p_3: *mut SiftAggStarRun);
    pub(super) fn sift_pg_f2exec_un_emit_pairs(p_0: *mut SiftUnEmit, p_1: *mut SiftVec, p_2: *mut SiftVec, w_1: u32);
    pub(super) fn sift_pg_f2exec_un_pair_buf_flush(p_0: *mut SiftUnPairBuf, p_1: *mut SiftUnEmit, p_2: *mut SiftVec);
    pub(super) fn sift_pg_f2exec_un_pair_buf_push(p_0: *mut SiftUnPairBuf, p_1: *mut SiftUnEmit, p_2: *mut SiftVec, p_3: *mut SiftVec, w_1: u32, w_2: u32);
    pub(super) fn sift_pg_f2exec_un_emit_chunk_batched(p_0: *mut SiftUnPairBuf, p_1: *mut SiftUnEmit, p_2: *mut SiftVec, p_3: *mut SiftVec, p_4: *mut u64, p_5: *mut *mut sift_abi::PgErrorData, w_0: *mut u32, w_1: u32, w_2: u32);
    pub(super) fn sift_pg_f2exec_un_month_column(p_0: *mut SiftUnEmit, p_1: *mut SiftVec, p_2: *mut u64, p_3: *mut sift_abi::HostMemCtx, p_4: *mut *mut SiftVec, w_1: u32, s_1: i32);
    pub(super) fn sift_pg_f2exec_un_pairs_new(p_0: *mut *mut c_void, w_1: u32, s_1: i32, s_2: i32);
    pub(super) fn sift_pg_f2exec_agg_exec_context(p_0: *mut *mut c_void);
    pub(super) fn sift_pg_f2exec_agg_recfn_new(p_0: *mut *mut c_void, p_1: *mut sift_abi::PgList);
    pub(super) fn sift_pg_f2exec_exec_prepare_expr(p_0: *mut *mut sift_abi::handles::Expr, p_1: *mut sift_abi::PgExecutorState);
    pub(super) fn sift_pg_f2exec_agg_late_probe_open(p_0: *mut *mut sift_abi::PgList, p_1: *mut sift_abi::PgList, p_2: *mut sift_abi::PgExecutorState, p_3: *mut SiftAggRecFn);
    pub(super) fn sift_pg_f2exec_agg_recfn_free(p_0: *mut SiftAggRecFn);
    pub(super) fn sift_pg_f2exec_agg_row_tests_open_exec(p_0: *mut UnRun, p_1: *mut c_void, p_2: *mut c_void);
    pub(super) fn sift_pg_f2exec_agg_row_tests_eval_mask(p_0: *mut UnRun, p_1: *mut SiftAggStreamIn, w_1: u32);
    pub(super) fn sift_pg_f2exec_vx_out_init(p_0: *mut SiftVxOut, p_1: *mut sift_abi::HostMemCtx);
    pub(super) fn sift_pg_f2exec_pdel_lookup(p_0: *mut *mut SiftPendDelIndex, p_1: *mut c_void);
    pub(super) fn sift_pg_f2exec_agg_spec_vatt_col(p_0: *mut SiftAggSpec, p_1: *mut *mut SiftAggCol, w_1: u32, s_1: i32, s_2: i32);
    pub(super) fn sift_pg_f2exec_f2_agg_doc_cache_get(p_0: *mut *mut c_void, p_1: *mut sift_abi::HostMemCtx, u_0: u64, s_1: i32);
    pub(super) fn sift_pg_f2exec_agg_json_payload_member(p_0: *mut core::ffi::c_char, p_1: *mut sift_abi::PgList, p_2: *mut sift_abi::HostMemCtx, p_3: *mut *mut core::ffi::c_char, w_1: u32, w_2: *mut u32, b_0: *mut bool);
    pub(super) fn sift_pg_f2exec_agg_json_array_length(p_0: *mut core::ffi::c_char, p_1: *mut sift_abi::HostMemCtx, i_0: *mut i64, w_1: u32, b_0: *mut bool);
    pub(super) fn sift_pg_f2exec_agg_json_array_length_raise(p_0: *mut core::ffi::c_char, p_1: *mut sift_abi::HostMemCtx, w_1: u32);
    pub(super) fn sift_pg_f2exec_agg_recfn_open(p_0: *mut SiftAggRecFn, p_1: *mut sift_abi::HostMemCtx, p_2: *mut *mut sift_abi::PgErrorData, u_0: u64);
    pub(super) fn sift_pg_f2exec_agg_recfn_next(p_0: *mut SiftAggRecFn, p_1: *mut sift_abi::HostMemCtx, p_2: *mut SiftVec, w_0: *mut u32);
    pub(super) fn sift_pg_f2exec_agg_late_keep(p_0: *mut *mut c_void, p_1: *mut SiftVec, p_2: *mut c_void, w_1: u32);
    pub(super) fn sift_pg_f2exec_un_emit_late_row(p_0: *mut UnRun, p_1: *mut SiftVec, p_2: *mut SiftVec, p_3: *mut *mut sift_abi::PgErrorData, p_4: *mut sift_abi::PgErrorData, w_1: u32, s_1: i32, s_2: i32);
    pub(super) fn sift_pg_f2exec_agg_recfn_values(p_0: *mut SiftAggRecFn, p_1: *mut sift_abi::HostMemCtx, p_2: *mut SiftVec, p_3: *mut *mut sift_abi::PgErrorData, w_1: u32);
    pub(super) fn sift_pg_f2exec_agg_row_test_one(p_0: *mut SiftAggRowTests, p_1: *mut SiftVec, p_2: *mut SiftVec, p_3: *mut SiftVec, p_4: *mut *mut sift_abi::PgErrorData, p_5: *mut *mut sift_abi::PgErrorData, w_1: u32, w_2: u32, s_1: i32, b_0: *mut bool);
    pub(super) fn sift_pg_f2exec_key_value(p_0: *mut SiftColValue, u_0: u64);
    pub(super) fn sift_pg_f2exec_agg_elem_leaf_pred(p_0: *mut SiftAggXElem, p_1: *mut OpExpr, p_2: *mut SiftColPred, p_3: *mut SiftColValue, s_1: *mut i32);
    pub(super) fn sift_pg_f2exec_agg_star_elem_pushes(p_0: *mut *mut c_void, p_1: *mut SiftAggStarRun, p_2: *mut i32, p_3: *mut *const sift_abi::handles::SiftStarDim, p_4: *mut i32, p_5: *mut SiftStarPush, s_1: *mut i32, b_0: *mut bool);
    pub(super) fn sift_pg_f2exec_par_unnest_new(p_0: *mut *mut sift_abi::HostMemCtx, p_1: *mut SiftParWordShape, p_2: *mut SiftAggPipe, w_1: u32, s_1: i32, s_2: i32, s_3: i32, b_0: bool);
    pub(super) fn sift_pg_f2exec_agg_gsink_new(p_0: *mut *mut sift_abi::HostMemCtx, p_1: *mut SiftParWordShape, u_0: u64, s_1: i32);
    pub(super) fn sift_pg_f2exec_par_arenas_create(p_0: *mut *mut sift_abi::HostMemCtx, u_0: u64, s_1: i32);
    pub(super) fn sift_pg_f2exec_agg_gsink_full(p_0: *mut SiftAggGSink, p_1: *mut c_void, p_2: *mut c_void, b_0: *mut bool);
    pub(super) fn sift_pg_f2exec_f2_scan_set_scope_router(p_0: *mut sift_abi::HostIndexScan, p_1: *mut SiftScopeRouter, p_2: *mut SiftParPlan, p_3: *mut c_void, p_4: *mut c_void, u_0: u64);
    pub(super) fn sift_pg_f2exec_agg_pipe_gated(p_0: *mut UnRun, p_1: *mut SiftAggPipeGate, p_2: *mut *mut sift_abi::PgErrorData, p_3: *mut c_void, p_4: *mut c_void, b_0: bool);
    pub(super) fn sift_pg_f2exec_exec_eval_expr(p_0: *mut sift_abi::PgExecutorState, p_1: *mut Param, u_0: *mut u64, w_0: *mut u32, b_0: *mut bool, b_1: *mut bool);
    pub(super) fn sift_pg_f2exec_agg_json_exception_raise(p_0: *mut core::ffi::c_char, p_1: *mut sift_abi::HostMemCtx, w_1: u32, w_2: u32, b_0: bool);
    pub fn sift_pg_f2exec_agg_json_float_int(i_0: *mut i64, w_1: u32, s_1: *mut i32, f_0: f64);
    pub(super) fn sift_pg_f2exec_agg_json_float_int_203_3(w_1: u32, s_1: *mut i32, f_0: f64);
    pub fn sift_pg_f2exec_agg_json_exception_read(p_0: *mut c_void, p_1: *mut c_void, p_2: *mut *mut c_void, i_0: *mut i64, w_1: u32, w_2: u32, w_3: *mut u32, s_1: *mut i32, s_2: i32, b_0: bool, f_0: *mut f64);
    pub(super) fn sift_pg_f2exec_agg_member_path(p_0: *mut *mut c_void, p_1: *mut *mut Const, s_0: *mut i32, b_0: *mut bool);
    pub(super) fn sift_pg_f2exec_leaf_c_expr_mut(p_0: *mut *mut sift_abi::PgNode, p_1: *mut *mut c_void, p_2: *mut SiftAggExt, p_3: *mut c_void, p_4: *mut c_void, s_0: i32, b_0: *mut bool, b_1: *mut bool);
    pub(super) fn sift_pg_f2exec_list_nth(p_0: *mut *mut c_void, p_1: *mut *mut sift_abi::PgList, p_2: *mut *mut sift_abi::PgList, p_3: *mut *mut sift_abi::PgList, p_4: *mut *mut sift_abi::PgList, p_5: *mut *mut sift_abi::PgList, w_0: *mut u32, w_1: *mut u32, w_2: *mut u32, w_3: *mut u32, s_0: *mut i32, b_0: *mut bool, b_1: *mut bool);
    pub(super) fn sift_pg_f2exec_strcmp(p_0: *mut *mut PlanState, p_1: *mut *mut sift_abi::PgList, p_2: *mut *mut sift_abi::PgList, b_0: *mut bool, b_1: *mut bool);
    pub(super) fn sift_pg_f2exec_css(p_0: *mut *mut c_void, p_1: *mut *mut sift_abi::HostMemCtx, s_0: *mut i32, b_0: *mut bool);
    pub(super) fn sift_pg_f2exec_agg_unique_column(w_1: u32, w_2: u32, s_1: i32, b_0: *mut bool);
    pub(super) fn sift_pg_f2exec_two_fold_direct_inputs(p_0: *mut *mut sift_abi::PgList, s_1: i32);
    pub(super) fn sift_pg_f2exec_two_fold_new(p_0: *mut *mut c_void, p_1: *mut sift_abi::PgList, p_2: *mut sift_abi::PgExprContext, p_3: *mut sift_abi::HostMemCtx, p_4: *mut sift_abi::PgTupleDesc);
}
#[inline]
unsafe fn pg_try_status(err: *mut SiftErrBuf, f: impl FnOnce()) -> SiftStatus {
    match unsafe { sift_pg_base::pg::pg_try_call(f) } {
        Ok(()) => SiftStatus::Ok,
        Err(e) => crate::guard::write_err_buf(err, &e),
    }
}
pub(super) unsafe fn sift_pg_f2exec_create_executor_state(
    p_0: *mut *mut sift_abi::PgExecutorState,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_status(err, || {
            *p_0 = sift_pg_base::pg::server::CreateExecutorState();
        })
    }
}
pub(super) unsafe fn sift_pg_f2exec_free_executor_state(
    p_0: *mut sift_abi::PgExecutorState,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_status(err, || {
            sift_pg_base::pg::externs::FreeExecutorState(p_0);
        })
    }
}
