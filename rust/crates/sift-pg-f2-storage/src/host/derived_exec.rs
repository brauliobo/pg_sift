use core::ffi::c_char;
use sift_abi::handles::*;
use sift_abi::{
    HostIndexScan, HostMemCtx, HostMemTracker, HostRel, HostSlot, HostSnap, PgList, PgNode, SiftErrBuf, SiftStatus,
};
use sift_pg_sys::pg::{
    EState, Expr, ExprContext, ExprState, NestLoopParam, ParamListInfoData, PlanState, RawVoid, ScanKeyData,
};

macro_rules! derived_exec_host {
    ($($name:ident($($arg:ident: $ty:ty),* $(,)?);)*) => {
        #[derive(Debug)]
        pub struct DerivedExecHost {
            $(pub $name: unsafe fn($($ty,)* *mut SiftErrBuf) -> SiftStatus,)*
        }
        $(
            #[inline]
            pub unsafe fn $name($($arg: $ty,)* err: *mut SiftErrBuf) -> SiftStatus {
                unsafe { (crate::host::bindings().derived_exec.$name)($($arg,)* err) }
            }
        )*
    };
}

derived_exec_host! {
    sift_pg_f2exec_scope_legs(p_1: *mut HostRel, p_2: *mut RawVoid, p_3: *mut RawVoid, i_0: i64, b_0: *mut bool);
    sift_pg_f2exec_agg_route_keys(p_1: *mut i64, p_2: *mut RawVoid, p_3: *mut *mut i64, i_0: i64, w_0: *mut u32, w_1: u32);
    sift_pg_f2exec_agg_vec_put_datum(p_0: *mut ExprContext, p_1: *mut HostSlot, p_2: *mut ExprState, p_3: *mut SiftVec, u_0: *mut u64, w_1: u32, s_1: i32, b_0: *mut bool);
    sift_pg_f2exec_make_attrmap(p_0: *mut *mut HostRel, p_1: *mut HostRel, p_2: *mut PgNode);
    sift_pg_f2exec_scope_specs(p_0: *mut *mut HostRel, s_1: i32);
    sift_pg_f2exec_scan_key_init(p_0: *mut HostIndexScan, p_1: *mut HostSlot, u_0: u64, w_1: u32, b_0: *mut bool);
    sift_pg_f2exec_index_beginscan(p_0: *mut *mut HostRel, p_1: *mut HostRel, p_2: *mut HostSnap, s_1: i32);
    sift_pg_f2exec_agg_input_init_rel(p_0: *mut SiftAggInput, p_1: *mut HostRel, b_0: bool);
    sift_pg_f2exec_agg_bounds_of(p_0: *mut PgNode, p_1: *mut SiftAggInput, p_2: *mut SiftAggBound, w_1: u32, s_1: *mut i32);
    sift_pg_f2exec_agg_or_ranges_of(p_0: *mut PgNode, p_1: *mut SiftAggInput, p_2: *mut SiftAggRangeSet, w_1: u32, b_0: *mut bool);
    sift_pg_f2exec_agg_input_attno(p_0: *mut SiftAggInput, s_1: *mut i32);
    sift_pg_f2exec_preagg_cost_synopsis_read_meta(p_0: *mut HostRel, p_1: *mut *mut SiftColMetaPageData, p_2: *mut SiftPreaggCostSynopsis, b_0: *mut bool);
    sift_pg_f2exec_list_lookup_predicate(p_0: *mut HostRel, p_1: *mut HostRel, p_2: *mut c_char, p_3: *mut *mut PgList, b_0: *mut bool);
    sift_pg_f2exec_list_lookup_simplify_notnull_coalesce(p_0: *mut *mut HostRel, p_1: *mut PgNode);
    sift_pg_f2exec_list_lookup_notnull_tautology(p_0: *mut HostRel, p_1: *mut PgNode, b_0: *mut bool);
    sift_pg_f2exec_list_lookup_option(p_0: *mut *mut HostRel);
    sift_pg_f2exec_derived_cache_open(p_0: *mut *mut HostRel, p_1: *mut HostRel, p_2: *mut SiftColSchema, p_3: *mut c_char, p_4: *mut HostSnap, p_5: *mut HostMemCtx, p_6: *mut HostMemTracker);
    sift_pg_f2exec_derived_cache_close(p_0: *mut SiftDerivedListCache);
    sift_pg_f2exec_derived_list_matches_view(p_0: *mut SiftDerivedListPart, p_1: *mut SiftDerivedListCache, w_1: u32, b_0: *mut bool);
    sift_pg_f2exec_par_pool_wait();
    sift_pg_f2exec_preagg_stored_open_shared(p_0: *mut *mut HostRel, p_1: *mut HostRel, p_2: *mut PgList, p_3: *mut *const PgList, s_1: i32, s_2: i32);
    sift_pg_f2exec_preagg_stored_can_open(p_0: *mut HostRel, p_1: *mut HostRel, p_2: *mut HostRel, p_3: *mut PgList, s_1: i32, b_0: *mut bool);
    sift_pg_open_derived_list(p_0: *mut *mut HostRel, p_1: *mut SiftPart);
    sift_pg_f2exec_preagg_stored_close(p_0: *mut RawVoid);
    sift_pg_f2exec_preagg_stored_close_list(p_0: *mut PgList);
    sift_pg_f2exec_derived_list_close(p_0: *mut RawVoid);
    sift_pg_f2exec_derived_list_unlock(p_0: *mut RawVoid);
    sift_pg_f2exec_derived_list_release(p_0: *mut *mut SiftDerivedListPart);
    sift_pg_f2exec_derived_list_load_deps(p_0: *mut RawVoid);
    sift_pg_f2exec_derived_list_mvcc_bypass(p_0: *mut RawVoid, p_1: *mut HostSnap, b_0: *mut bool);
    sift_pg_f2exec_agg_star_open_raw(p_0: *mut RawVoid, p_1: *mut RawVoid);
    sift_pg_f2exec_agg_star_next_raw(p_0: *mut RawVoid, b_0: *mut bool);
    sift_pg_f2exec_agg_star_attach(p_0: *mut RawVoid, p_1: *mut RawVoid);
    sift_pg_f2exec_outer_plan_state(
        p_0: *mut *mut RawVoid, p_1: *mut *mut PgList, p_2: *mut *mut PlanState, p_3: *mut *mut PlanState,
        p_4: *mut *mut PlanState, p_5: *mut *mut PlanState, p_6: *mut *mut PgList, p_7: *mut *mut PgList,
        p_8: *mut *mut PgList, p_9: *mut *mut ParamListInfoData, w_0: *mut u32, w_1: *mut u32, w_2: *mut u32,
        w_3: *mut u32, s_0: *mut i32, s_1: *mut i32,
    );
    sift_pg_f2exec_exec_rt_fetch(p_0: *mut *mut PlanState, w_0: *mut u32, w_1: *mut u32, b_0: *mut bool);
    sift_pg_f2exec_paramno(p_0: *mut *mut NestLoopParam, s_0: *mut i32, s_1: *mut i32, s_2: *mut i32, b_0: *mut bool);
    sift_pg_f2exec_int_key(p_0: *mut *mut ParamListInfoData, i_0: *mut i64, u_0: *mut u64, w_0: *mut u32, s_1: *mut i32, b_0: *mut bool);
    sift_pg_f2exec_int_key_202_1(i_0: *mut i64, u_0: u64, w_1: u32);
    sift_pg_f2exec_agg_pgexpr_exec(p_0: *mut PgNode, b_0: *mut bool);
    sift_pg_f2exec_agg_pgexpr_reset_cache(p_0: *mut SiftAggPgExpr);
    sift_pg_f2exec_agg_pgexpr_open(p_0: *mut *mut HostMemCtx, p_1: *mut PlanState, p_2: *mut Expr, p_3: *mut PgList, p_4: *mut SiftAggPgIn, s_1: i32);
    sift_pg_f2exec_agg_pgexpr_eval_one(p_0: *mut SiftAggPgExpr, p_1: *mut *const SiftVec);
    sift_pg_f2exec_agg_folds_overflow(p_0: *mut *mut SiftAggCall, w_0: *mut u32, w_1: *mut u32, b_0: *mut bool, b_1: *mut bool, b_2: *mut bool);
    sift_pg_f2exec_set_covers_i64(p_0: *mut i64, i_0: i64, i_1: i64, w_1: u32, b_0: *mut bool);
    sift_pg_f2exec_agg_star_scan_keys(p_0: *mut *mut RawVoid, p_1: *mut HostRel, p_2: *mut ScanKeyData, s_1: i32, s_2: i32, s_3: *mut i32);
    sift_pg_f2exec_sink(p_0: *mut SiftAggPipe, p_1: *mut SiftBatchSel);
    sift_pg_f2exec_agg_bq_open(p_0: *mut *mut RawVoid, p_1: *mut SiftAggInput, p_2: *mut RawVoid, p_3: *mut RawVoid);
    sift_pg_f2exec_agg_bq_filter(p_0: *mut SiftAggBq, p_1: *mut SiftBatchSel);
    sift_pg_f2exec_agg_elem_eval(p_0: *mut SiftAggElemEval, p_1: *mut SiftVec, p_2: *mut SiftUnnestIn, p_3: *mut u64, w_1: u32, w_2: u32);
    sift_pg_f2exec_agg_elem_col_vec(p_0: *mut SiftAggXElem, p_1: *mut RawVoid, p_2: *mut u64, p_3: *mut HostMemCtx, p_4: *mut *mut SiftVec, w_1: u32, w_2: u32, s_1: i32);
    sift_pg_f2exec_f2_agg_zone_tests(p_0: *mut *mut RawVoid, p_1: *mut HostRel, p_2: *mut SiftAggStarRun, p_3: *mut SiftAggScanStats, s_1: *mut i32);
    sift_pg_f2exec_un_setup(p_0: *mut SiftUnEmit, p_1: *mut SiftUnLayout, p_2: *mut SiftAggGroup, p_3: *mut SiftAggStarRun);
    sift_pg_f2exec_un_emit_pairs(p_0: *mut SiftUnEmit, p_1: *mut SiftVec, p_2: *mut SiftVec, w_1: u32);
    sift_pg_f2exec_un_pair_buf_flush(p_0: *mut SiftUnPairBuf, p_1: *mut SiftUnEmit, p_2: *mut SiftVec);
    sift_pg_f2exec_un_pair_buf_push(p_0: *mut SiftUnPairBuf, p_1: *mut SiftUnEmit, p_2: *mut SiftVec, p_3: *mut SiftVec, w_1: u32, w_2: u32);
    sift_pg_f2exec_un_emit_chunk_batched(p_0: *mut SiftUnPairBuf, p_1: *mut SiftUnEmit, p_2: *mut SiftVec, p_3: *mut SiftVec, p_4: *mut u64, p_5: *mut *mut sift_abi::PgErrorData, w_0: *mut u32, w_1: u32, w_2: u32);
    sift_pg_f2exec_un_month_column(p_0: *mut SiftUnEmit, p_1: *mut SiftVec, p_2: *mut u64, p_3: *mut HostMemCtx, p_4: *mut *mut SiftVec, w_1: u32, s_1: i32);
    sift_pg_f2exec_un_pairs_new(p_0: *mut *mut RawVoid, w_1: u32, s_1: i32, s_2: i32);
    sift_pg_f2exec_agg_exec_context(p_0: *mut *mut RawVoid);
    sift_pg_f2exec_agg_recfn_new(p_0: *mut *mut RawVoid, p_1: *mut PgList);
    sift_pg_f2exec_exec_prepare_expr(p_0: *mut *mut Expr, p_1: *mut EState);
    sift_pg_f2exec_agg_late_probe_open(p_0: *mut *mut PgList, p_1: *mut PgList, p_2: *mut EState, p_3: *mut SiftAggRecFn);
    sift_pg_f2exec_agg_recfn_free(p_0: *mut SiftAggRecFn);
    sift_pg_f2exec_agg_row_tests_open_exec(p_0: *mut UnRun, p_1: *mut RawVoid, p_2: *mut RawVoid);
    sift_pg_f2exec_agg_row_tests_eval_mask(p_0: *mut UnRun, p_1: *mut SiftAggStreamIn, w_1: u32);
    sift_pg_f2exec_vx_out_init(p_0: *mut SiftVxOut, p_1: *mut HostMemCtx);
    sift_pg_f2exec_pdel_lookup(p_0: *mut *mut SiftPendDelIndex, p_1: *mut RawVoid);
    sift_pg_f2exec_agg_spec_vatt_col(p_0: *mut SiftAggSpec, p_1: *mut *mut SiftAggCol, w_1: u32, s_1: i32, s_2: i32);
    sift_pg_f2exec_f2_agg_doc_cache_get(p_0: *mut *mut RawVoid, p_1: *mut HostMemCtx, u_0: u64, s_1: i32);
    sift_pg_f2exec_agg_json_payload_member(p_0: *mut c_char, p_1: *mut PgList, p_2: *mut HostMemCtx, p_3: *mut *mut c_char, w_1: u32, w_2: *mut u32, b_0: *mut bool);
    sift_pg_f2exec_agg_json_array_length(p_0: *mut c_char, p_1: *mut HostMemCtx, i_0: *mut i64, w_1: u32, b_0: *mut bool);
}
