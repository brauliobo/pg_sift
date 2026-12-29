use core::ffi::c_void;
use sift_abi::handles::{
    ExprState, PlanState, ScanKeyData, Tuplesortstate, Tuplestorestate, TwoPreaggCtx, UnRun,
};
use sift_abi::{SiftErrBuf, SiftStatus};
mod paths;
use paths::*;
mod explain;
use explain::*;
mod star;
use star::*;
mod keys;
use keys::*;
leaf_request!(AggBoundsOf(index1, oid1, arg0, arg1, arg2), sift_pg_f2exec_agg_bounds_of, in arg0: *mut sift_abi::PgNode, in arg1: *mut sift_abi::handles::SiftAggInput, in arg2: *mut sift_abi::handles::SiftAggBound, in oid1: u32, out index1: i32);
leaf_request!(AggBqFilter(arg0, arg1), sift_pg_f2exec_agg_bq_filter, in arg0: *mut sift_abi::handles::SiftAggBq, in arg1: *mut sift_abi::handles::SiftBatchSel);
leaf_request!(AggBqOpen(arg0, arg1, arg2, arg3), sift_pg_f2exec_agg_bq_open, out arg0: *mut c_void, in arg1: *mut sift_abi::handles::SiftAggInput, in arg2: *mut c_void, in arg3: *mut c_void);
leaf_request!(AggElemColVec, sift_pg_f2exec_agg_elem_col_vec, in arg0: *mut sift_abi::handles::SiftAggXElem, in arg1: *mut c_void, in arg2: *mut u64, in arg3: *mut sift_abi::HostMemCtx, out arg4: *mut sift_abi::handles::SiftVec, in oid1: u32, in oid2: u32, in index1: i32);
leaf_request!(AggElemEval(oid1, oid2, arg0, arg1, arg2, arg3), sift_pg_f2exec_agg_elem_eval, in arg0: *mut sift_abi::handles::SiftAggElemEval, in arg1: *mut sift_abi::handles::SiftVec, in arg2: *mut sift_abi::handles::SiftUnnestIn, in arg3: *mut u64, in oid1: u32, in oid2: u32);
leaf_request!(AggElemLeafPred(arg0, arg1, arg2, arg3), sift_pg_f2exec_agg_elem_leaf_pred, in arg0: *mut sift_abi::handles::SiftAggXElem, in arg1: *mut sift_abi::handles::OpExpr, in arg2: *mut sift_abi::handles::SiftColPred, in arg3: *mut sift_abi::handles::SiftColValue, out index1: i32);
leaf_request!(AggExecContext(arg0), sift_pg_f2exec_agg_exec_context, out arg0: *mut c_void);
leaf_request!(AggGenkeysIntern(index1, value0, arg0), sift_pg_f2exec_agg_genkeys_intern, in arg0: *mut sift_abi::handles::SiftAggGenKeys, out number0: i64, in value0: u64, in index1: i32);
leaf_request!(AggGenkeysNew(arg0, arg1), sift_pg_f2exec_agg_genkeys_new, out arg0: *mut sift_abi::HostMemCtx, in arg1: *mut sift_abi::handles::SiftAggSpec);
leaf_request!(AggGroupUpdateDistCells(index1, flag0, arg0, arg1, arg2, arg3), sift_pg_f2exec_agg_group_update_dist_cells, in arg0: *mut sift_abi::handles::SiftAggGroup, in arg1: *mut sift_abi::handles::SiftBatchSel, in arg2: *mut *mut sift_abi::handles::SiftVec, in arg3: *mut *mut sift_abi::handles::SiftVec, in index1: i32, in flag0: bool);
leaf_request!(AggGsinkFull(flag0, arg0, arg1, arg2), sift_pg_f2exec_agg_gsink_full, in arg0: *mut sift_abi::handles::SiftAggGSink, in arg1: *mut c_void, in arg2: *mut c_void, out flag0: bool);
leaf_request!(AggInputAttno(index1, arg0), sift_pg_f2exec_agg_input_attno, in arg0: *mut sift_abi::handles::SiftAggInput, out index1: i32);
leaf_request!(AggInputInitRel(flag0, arg0, arg1), sift_pg_f2exec_agg_input_init_rel, in arg0: *mut sift_abi::handles::SiftAggInput, in arg1: *mut sift_abi::HostRel, in flag0: bool);
leaf_request!(AggJsonArrayLength(oid1, arg0, arg1), sift_pg_f2exec_agg_json_array_length, in arg0: *mut core::ffi::c_char, in arg1: *mut sift_abi::HostMemCtx, out number0: i64, in oid1: u32, out flag0: bool);
leaf_request!(AggJsonArrayLengthRaise(oid1, arg0, arg1), sift_pg_f2exec_agg_json_array_length_raise, in arg0: *mut core::ffi::c_char, in arg1: *mut sift_abi::HostMemCtx, in oid1: u32);
leaf_request!(AggJsonExceptionRaise(oid1, oid2, flag0, arg0, arg1), sift_pg_f2exec_agg_json_exception_raise, in arg0: *mut core::ffi::c_char, in arg1: *mut sift_abi::HostMemCtx, in oid1: u32, in oid2: u32, in flag0: bool);
leaf_request!(AggJsonPayloadMember(oid1, arg0, arg1, arg2), sift_pg_f2exec_agg_json_payload_member, in arg0: *mut core::ffi::c_char, in arg1: *mut sift_abi::PgList, in arg2: *mut sift_abi::HostMemCtx, out arg3: *mut core::ffi::c_char, in oid1: u32, out oid2: u32, out flag0: bool);
leaf_request!(AggLateKeep(oid1, arg0, arg1, arg2), sift_pg_f2exec_agg_late_keep, out arg0: *mut c_void, in arg1: *mut sift_abi::handles::SiftVec, in arg2: *mut c_void, in oid1: u32);
leaf_request!(AggOrRangesOf(oid1, arg0, arg1, arg2), sift_pg_f2exec_agg_or_ranges_of, in arg0: *mut sift_abi::PgNode, in arg1: *mut sift_abi::handles::SiftAggInput, in arg2: *mut sift_abi::handles::SiftAggRangeSet, in oid1: u32, out flag0: bool);
leaf_request!(AggPgexprEvalOne(arg0, arg1), sift_pg_f2exec_agg_pgexpr_eval_one, in arg0: *mut sift_abi::handles::SiftAggPgExpr, in arg1: *mut *const sift_abi::handles::SiftVec);
leaf_request!(AggPgexprExec(arg0), sift_pg_f2exec_agg_pgexpr_exec, in arg0: *mut sift_abi::PgNode, out flag0: bool);
leaf_request!(AggPgexprItem(arg0, arg1, arg2), sift_pg_f2exec_agg_pgexpr_item, in arg0: *mut sift_abi::handles::SiftAggSpec, in arg1: *mut sift_abi::handles::SiftAggDerive, in arg2: *mut sift_abi::handles::SiftAggPgItem);
leaf_request!(AggPgexprOpen(index1, arg0, arg1, arg2, arg3, arg4), sift_pg_f2exec_agg_pgexpr_open, out arg0: *mut sift_abi::HostMemCtx, in arg1: *mut sift_abi::handles::PlanState, in arg2: *mut sift_abi::handles::Expr, in arg3: *mut sift_abi::PgList, in arg4: *mut sift_abi::handles::SiftAggPgIn, in index1: i32);
leaf_request!(AggPgexprResetCache(arg0), sift_pg_f2exec_agg_pgexpr_reset_cache, in arg0: *mut sift_abi::handles::SiftAggPgExpr);
leaf_request!(AggPipeGated(flag0, arg0, arg1, arg2, arg3, arg4), sift_pg_f2exec_agg_pipe_gated, in arg0: *mut sift_abi::handles::UnRun, in arg1: *mut sift_abi::handles::SiftAggPipeGate, in arg2: *mut *mut sift_abi::PgErrorData, in arg3: *mut c_void, in arg4: *mut c_void, in flag0: bool);
leaf_request!(AggProjAmExplain(index1, arg0, arg1), sift_pg_f2exec_agg_proj_am_explain, in arg0: *mut sift_abi::HostRel, in arg1: *mut sift_abi::PgExplainState, in index1: i32);
leaf_request!(AggRangeJoinPeriods(arg0, arg1, arg2, arg3), sift_pg_f2exec_agg_range_join_periods, in arg0: *mut sift_abi::HostPlannerInfo, in arg1: *mut sift_abi::HostRelOptInfo, in arg2: *mut sift_abi::handles::SiftAggSpec, in arg3: *mut i16, out flag0: bool, out cost0: f64, out cost1: f64);
leaf_request!(AggRecfnNext(arg0, arg1, arg2), sift_pg_f2exec_agg_recfn_next, in arg0: *mut sift_abi::handles::SiftAggRecFn, in arg1: *mut sift_abi::HostMemCtx, in arg2: *mut sift_abi::handles::SiftVec, out oid0: u32);
leaf_request!(AggRecfnOpen(value0, arg0, arg1, arg2), sift_pg_f2exec_agg_recfn_open, in arg0: *mut sift_abi::handles::SiftAggRecFn, in arg1: *mut sift_abi::HostMemCtx, in arg2: *mut *mut sift_abi::PgErrorData, in value0: u64);
leaf_request!(AggRecfnValues(oid1, arg0, arg1, arg2, arg3), sift_pg_f2exec_agg_recfn_values, in arg0: *mut sift_abi::handles::SiftAggRecFn, in arg1: *mut sift_abi::HostMemCtx, in arg2: *mut sift_abi::handles::SiftVec, in arg3: *mut *mut sift_abi::PgErrorData, in oid1: u32);
leaf_request!(AggRowTestOne, sift_pg_f2exec_agg_row_test_one, in arg0: *mut sift_abi::handles::SiftAggRowTests, in arg1: *mut sift_abi::handles::SiftVec, in arg2: *mut sift_abi::handles::SiftVec, in arg3: *mut sift_abi::handles::SiftVec, in arg4: *mut *mut sift_abi::PgErrorData, in arg5: *mut *mut sift_abi::PgErrorData, in oid1: u32, in oid2: u32, in index1: i32, out flag0: bool);
leaf_request!(AggRowTestsEvalMask(oid1, arg0, arg1), sift_pg_f2exec_agg_row_tests_eval_mask, in arg0: *mut sift_abi::handles::UnRun, in arg1: *mut sift_abi::handles::SiftAggStreamIn, in oid1: u32);
leaf_request!(AggRowTestsOpenExec(arg0, arg1, arg2), sift_pg_f2exec_agg_row_tests_open_exec, in arg0: *mut sift_abi::handles::UnRun, in arg1: *mut c_void, in arg2: *mut c_void);
leaf_request!(AggScopeRepairReason(flag0, flag1), sift_pg_f2exec_agg_scope_repair_reason, out arg0: *mut core::ffi::c_char, in flag0: bool, in flag1: bool);
leaf_request!(AggSourceEnter(arg0, arg1, flag0), sift_pg_f2exec_agg_source_enter, in arg0: *mut sift_abi::HostRel, in arg1: *mut sift_abi::HostSnap, in flag0: bool);
leaf_request!(AggSpecVattCol(index1, index2, oid1, arg0, arg1), sift_pg_f2exec_agg_spec_vatt_col, in arg0: *mut sift_abi::handles::SiftAggSpec, out arg1: *mut sift_abi::handles::SiftAggCol, in oid1: u32, in index1: i32, in index2: i32);
leaf_request!(AggStarElemPushes(arg0, arg1, arg2, arg3, arg4, arg5), sift_pg_f2exec_agg_star_elem_pushes, out arg0: *mut c_void, in arg1: *mut sift_abi::handles::SiftAggStarRun, in arg2: *mut i32, in arg3: *mut *const sift_abi::handles::SiftStarDim, in arg4: *mut i32, in arg5: *mut sift_abi::handles::SiftStarPush, out index1: i32, out flag0: bool);
leaf_request!(AggStarOpen(arg0, flag1), sift_pg_f2exec_agg_star_open, in arg0: *mut sift_abi::handles::SiftAggState, out flag0: bool, in flag1: bool);
leaf_request!(AggStarScanKeys(index1, index2, arg0, arg1, arg2), sift_pg_f2exec_agg_star_scan_keys, out arg0: *mut c_void, in arg1: *mut sift_abi::HostRel, in arg2: *mut sift_abi::handles::ScanKeyData, in index1: i32, in index2: i32, out index3: i32);
leaf_request!(AggVecPutDatum(oid1, index1, arg0, arg1, arg2, arg3), sift_pg_f2exec_agg_vec_put_datum, in arg0: *mut sift_abi::handles::ExprContext, in arg1: *mut sift_abi::HostSlot, in arg2: *mut sift_abi::handles::ExprState, in arg3: *mut sift_abi::handles::SiftVec, out value0: u64, in oid1: u32, in index1: i32, out flag0: bool);
leaf_request!(AggVetBegin(arg0, arg1, arg2, arg3), sift_pg_f2exec_agg_vet_begin, in arg0: *mut c_void, in arg1: *mut sift_abi::HostRel, in arg2: *mut sift_abi::HostSnap, in arg3: *mut c_void);
leaf_request!(AggVetFetchTid(arg0, arg1, arg2, value0), sift_pg_f2exec_agg_vet_fetch_tid, in arg0: *mut sift_abi::handles::IndexFetchTableData, in arg1: *mut sift_abi::HostSnap, in arg2: *mut sift_abi::HostSlot, in value0: u64, out flag0: bool);
leaf_request!(Analyze(arg0), sift_pg_f2exec_analyze, in arg0: *mut sift_abi::PgExplainState, out flag0: bool);
leaf_request!(BatchIterInit(value0, arg0, arg1, arg2, arg3, arg4), sift_pg_f2exec_batch_iter_init, out arg0: *mut c_void, in arg1: *mut sift_abi::handles::SiftBatchSel, in arg2: *mut *mut sift_abi::handles::SiftVec, in arg3: *mut sift_abi::handles::SiftBatchIter, in arg4: *mut sift_abi::handles::SiftBatchSel, in value0: u64, out flag0: bool);
leaf_request!(ClauselistSelectivity(arg0, arg1, arg2), sift_pg_f2exec_clauselist_selectivity, in arg0: *mut sift_abi::HostPlannerInfo, in arg1: *mut sift_abi::PgList, in arg2: *mut sift_abi::HostRelOptInfo, out cost0: f64);
leaf_request!(ContainVolatileFunctions(arg0), sift_pg_f2exec_contain_volatile_functions, out arg0: *mut c_void, out flag0: bool);
leaf_request!(CreateExecutorState, sift_pg_f2exec_create_executor_state, out arg0: *mut sift_abi::PgExecutorState);
leaf_request!(CreateStandaloneExprContext(flag0), sift_pg_f2exec_create_standalone_expr_context, out arg0: *mut sift_abi::handles::EState, in flag0: bool);
leaf_request!(CreateTemplateTupleDesc(index1), sift_pg_f2exec_create_template_tuple_desc, out arg0: *mut sift_abi::PgTupleDesc, in index1: i32);
leaf_request!(CustomPrivate(arg0), sift_pg_f2exec_custom_private, out arg0: *mut c_void, out arg1: *mut sift_abi::HostSlot, out arg2: *mut sift_abi::HostSnap, out arg3: *mut sift_abi::HostRel, out arg4: *mut sift_abi::PgExprContext, out arg5: *mut sift_abi::HostMemCtx, out arg6: *mut sift_abi::HostMemCtx, out arg7: *mut ExprState, out arg8: *mut c_void);
leaf_request!(DerivedCacheClose(arg0), sift_pg_f2exec_derived_cache_close, in arg0: *mut sift_abi::handles::SiftDerivedListCache);
leaf_request!(DerivedCacheOpen(arg0, arg1, arg2, arg3, arg4, arg5, arg6), sift_pg_f2exec_derived_cache_open, out arg0: *mut sift_abi::HostRel, in arg1: *mut sift_abi::HostRel, in arg2: *mut sift_abi::handles::SiftColSchema, in arg3: *mut core::ffi::c_char, in arg4: *mut sift_abi::HostSnap, in arg5: *mut sift_abi::HostMemCtx, in arg6: *mut sift_abi::HostMemTracker);
leaf_request!(DerivedListMatchesView(oid1, arg0, arg1), sift_pg_f2exec_derived_list_matches_view, in arg0: *mut sift_abi::handles::SiftDerivedListPart, in arg1: *mut sift_abi::handles::SiftDerivedListCache, in oid1: u32, out flag0: bool);
leaf_request!(DerivedListOpenQuery(arg0, arg1), sift_pg_f2exec_derived_list_open_query, out arg0: *mut sift_abi::HostRel, in arg1: *mut sift_abi::handles::SiftPart);
leaf_request!(EcxtScantuple(arg0, arg1), sift_pg_f2exec_ecxt_scantuple, in arg0: *mut sift_abi::handles::ExprContext, in arg1: *mut sift_abi::HostSlot);
leaf_request!(ExecClearTuple(arg0), sift_pg_f2exec_exec_clear_tuple, in arg0: *mut sift_abi::HostSlot);
leaf_request!(ExecDropSingleTupleTableSlot(arg0), sift_pg_f2exec_exec_drop_single_tuple_table_slot, in arg0: *mut sift_abi::HostSlot);
leaf_request!(ExecEvalExpr(oid0, arg0, arg1), sift_pg_f2exec_exec_eval_expr, in arg0: *mut sift_abi::handles::EState, in arg1: *mut sift_abi::handles::Param, out value0: u64, out oid0: u32, out flag0: bool, out flag1: bool);
leaf_request!(ExecEvalExprSwitchContext(arg0, arg1), sift_pg_f2exec_exec_eval_expr_switch_context, in arg0: *mut sift_abi::handles::ExprState, in arg1: *mut sift_abi::handles::ExprContext, in arg2: *mut sift_abi::handles::PlanState, out value0: u64, out flag0: bool);
leaf_request!(ExecInitExpr(arg0, arg1), sift_pg_f2exec_exec_init_expr, out arg0: *mut sift_abi::handles::Expr, in arg1: *mut sift_abi::handles::PlanState);
leaf_request!(ExecReScan(arg0), sift_pg_f2exec_exec_re_scan, in arg0: *mut PlanState);
leaf_request!(ExecRtFetch(oid0, oid1, arg0), sift_pg_f2exec_exec_rt_fetch, out arg0: *mut sift_abi::handles::PlanState, out oid0: u32, out oid1: u32, out flag0: bool);
leaf_request!(ExecScan(arg0), sift_pg_f2exec_exec_scan, out arg0: *mut c_void, in arg1: *mut c_void);
leaf_request!(ExecStoreAllNullTuple(arg0), sift_pg_f2exec_exec_store_all_null_tuple, out arg0: *mut sift_abi::HostSlot);
leaf_request!(ExecStoreVirtualTuple(arg0), sift_pg_f2exec_exec_store_virtual_tuple, out arg0: *mut sift_abi::HostSlot);
leaf_request!(ExplainPropertyBool(flag0, arg0, arg1), sift_pg_f2exec_explain_property_bool, in arg0: *mut sift_abi::PgExplainState, in arg1: *mut core::ffi::c_char, in flag0: bool);
leaf_request!(ExplainPropertyInteger(number0, arg0, arg1), sift_pg_f2exec_explain_property_integer, in arg0: *mut sift_abi::PgExplainState, in arg1: *mut core::ffi::c_char, in number0: i64);
leaf_request!(F2AggDocCacheGet(index1, value0, arg0, arg1), sift_pg_f2exec_f2_agg_doc_cache_get, out arg0: *mut c_void, in arg1: *mut sift_abi::HostMemCtx, in value0: u64, in index1: i32);
leaf_request!(F2AggZoneTests(arg0, arg1, arg2, arg3), sift_pg_f2exec_f2_agg_zone_tests, out arg0: *mut c_void, in arg1: *mut sift_abi::HostRel, in arg2: *mut sift_abi::handles::SiftAggStarRun, in arg3: *mut sift_abi::handles::SiftAggScanStats, out index1: i32);
leaf_request!(F2ScanSetScopeRouter(arg0, arg1, arg2), sift_pg_f2exec_f2_scan_set_scope_router, in arg0: *mut sift_abi::HostIndexScan, in arg1: *mut sift_abi::handles::SiftScopeRouter, in arg2: *mut sift_abi::handles::SiftParPlan, in arg3: *mut c_void, in arg4: *mut c_void, in value0: u64);
leaf_request!(F2ScopePlanKeymap(oid1, index1, arg0), sift_pg_f2exec_f2_scope_plan_keymap, out arg0: *mut sift_abi::HostRel, in oid1: u32, in index1: i32);
leaf_request!(F2SFindVarWalk(arg0, arg1), sift_pg_f2exec_f2s_find_var_walk, in arg0: *mut sift_abi::PgNode, in arg1: *mut sift_abi::handles::F2sVarFind);
leaf_request!(F2SFreshSnapshot(flag0), sift_pg_f2exec_f2s_fresh_snapshot, out arg0: *mut sift_abi::HostSnap, in flag0: bool);
leaf_request!(F2SReadMembers(arg0, arg1, arg2, arg3, arg4, arg5), sift_pg_f2exec_f2s_read_members, in arg0: *mut sift_abi::handles::SiftF2MemberRead, in arg1: *mut sift_abi::HostRel, in arg2: *mut sift_abi::HostRel, in arg3: *mut sift_abi::handles::SiftScopeSpec, in arg4: *mut sift_abi::HostSnap, in arg5: *mut sift_abi::handles::SiftKeyMap);
leaf_request!(FreeExprContext(arg0), sift_pg_f2exec_free_expr_context, in arg0: *mut sift_abi::PgExprContext);
leaf_request!(HorizonVacuumReadBegin(index1, index2, arg0, arg1, arg2), sift_pg_f2exec_horizon_vacuum_read_begin, in arg0: *mut sift_abi::HostRel, in arg1: *mut c_void, in arg2: *mut sift_abi::handles::SiftScopeMeta, in index1: i32, in index2: i32, out flag0: bool);
leaf_request!(IndexBeginscan(index1, arg0, arg1, arg2), sift_pg_f2exec_index_beginscan, out arg0: *mut sift_abi::HostRel, in arg1: *mut sift_abi::HostRel, in arg2: *mut sift_abi::HostSnap, in index1: i32);
leaf_request!(IndexEndscan(arg0), sift_pg_f2exec_index_endscan, in arg0: *mut c_void);
leaf_request!(IntKey(oid0, index1, arg0), sift_pg_f2exec_int_key, out arg0: *mut sift_abi::handles::ParamListInfoData, out number0: i64, out value0: u64, out oid0: u32, out index1: i32, out flag0: bool);
leaf_request!(IntKey2021(oid1, value0), sift_pg_f2exec_int_key_202_1, out number0: i64, in value0: u64, in oid1: u32);
leaf_request!(KeyValue(value0, arg0), sift_pg_f2exec_key_value, in arg0: *mut sift_abi::handles::SiftColValue, in value0: u64);
leaf_request!(ListLookupNotnullTautology(arg0, arg1), sift_pg_f2exec_list_lookup_notnull_tautology, in arg0: *mut sift_abi::HostRel, in arg1: *mut sift_abi::PgNode, out flag0: bool);
leaf_request!(ListLookupOption(arg0), sift_pg_f2exec_list_lookup_option, out arg0: *mut sift_abi::HostRel);
leaf_request!(ListLookupPredicate(arg0, arg1, arg2), sift_pg_f2exec_list_lookup_predicate, in arg0: *mut sift_abi::HostRel, in arg1: *mut sift_abi::HostRel, in arg2: *mut core::ffi::c_char, out arg3: *mut sift_abi::PgList, out flag0: bool);
leaf_request!(ListLookupSimplifyNotnullCoalesce(arg0, arg1), sift_pg_f2exec_list_lookup_simplify_notnull_coalesce, out arg0: *mut sift_abi::HostRel, in arg1: *mut sift_abi::PgNode);
leaf_request!(MakeAttrmap(arg0, arg1, arg2), sift_pg_f2exec_make_attrmap, out arg0: *mut sift_abi::HostRel, in arg1: *mut sift_abi::HostRel, in arg2: *mut sift_abi::PgNode);
leaf_request!(MakeNode(arg0, arg1, arg2), sift_pg_f2exec_make_node, in arg0: *mut sift_abi::HostPlannerInfo, in arg1: *mut sift_abi::HostRelOptInfo, in arg2: *mut sift_abi::PgList, in cost0: f64, in cost1: f64, in cost2: f64);
leaf_request!(MakeSingleTupleTableSlot(arg0), sift_pg_f2exec_make_single_tuple_table_slot, out arg0: *mut sift_abi::PgTupleDesc, in flag0: bool);
leaf_request!(Min(arg0, arg1, arg2, cost0), sift_pg_f2exec_min, in arg0: *mut sift_abi::HostPlannerInfo, in arg1: *mut sift_abi::HostRelOptInfo, in arg2: *mut sift_abi::HostIndexOptInfo, out cost0: f64, out cost1: f64);
leaf_request!(OuterPlanState(oid0, arg0), sift_pg_f2exec_outer_plan_state, out arg0: *mut c_void, out arg1: *mut sift_abi::PgList, out arg2: *mut sift_abi::handles::PlanState, out arg3: *mut sift_abi::handles::PlanState, out arg4: *mut sift_abi::handles::PlanState, out arg5: *mut sift_abi::handles::PlanState, out arg6: *mut sift_abi::PgList, out arg7: *mut sift_abi::PgList, out arg8: *mut sift_abi::PgList, out arg9: *mut sift_abi::handles::ParamListInfoData, out oid0: u32, out oid1: u32, out oid2: u32, out oid3: u32, out index0: i32, out index1: i32);
leaf_request!(ParPoolWait, sift_pg_f2exec_par_pool_wait,);
leaf_request!(Paramno(index0, arg0), sift_pg_f2exec_paramno, out arg0: *mut sift_abi::handles::NestLoopParam, out index0: i32, out index1: i32, out index2: i32, out flag0: bool);
leaf_request!(PathkeySortop(oid0, arg0, arg1, arg2), sift_pg_f2exec_pathkey_sortop, out arg0: *mut c_void, out arg1: *mut sift_abi::HostRelOptInfo, out arg2: *mut sift_abi::handles::PathKey, out oid0: u32, out oid1: u32, out oid2: u32, out index0: i32, out flag0: bool, out flag1: bool, out flag2: bool);
leaf_request!(PdelLookup(arg0, arg1), sift_pg_f2exec_pdel_lookup, out arg0: *mut sift_abi::handles::SiftPendDelIndex, in arg1: *mut c_void);
leaf_request!(PgCaptureError(arg0, arg1, arg2, index0, oid0), sift_pg_f2exec_pg_capture_error, in arg0: *mut sift_abi::handles::UnRun, out arg1: *mut sift_abi::PgErrorData, in arg2: *mut c_void, in oid0: u32, in index0: i32);
leaf_request!(PlannerRtFetch(oid0, arg0, arg1), sift_pg_f2exec_planner_rt_fetch, out arg0: *mut c_void, out arg1: *mut sift_abi::HostRelOptInfo, out arg2: *mut c_void, out arg3: *mut sift_abi::PgList, out oid0: u32, out index0: i32, out flag0: bool);
leaf_request!(PreaggCostSynopsisReadMeta(arg0, arg1, arg2), sift_pg_f2exec_preagg_cost_synopsis_read_meta, in arg0: *mut sift_abi::HostRel, out arg1: *mut sift_abi::handles::SiftColMetaPageData, in arg2: *mut sift_abi::handles::SiftPreaggCostSynopsis, out flag0: bool);
leaf_request!(PreaggDistSpanRead(value0, value1, arg0, arg1), sift_pg_f2exec_preagg_dist_span_read, out arg0: *mut sift_abi::HostRel, in arg1: *mut sift_abi::handles::SiftPreaggPart, in value0: u64, in value1: u64);
leaf_request!(PreaggGranNullsRead(index1, oid1, arg0, arg1, arg2), sift_pg_f2exec_preagg_gran_nulls_read, in arg0: *mut sift_abi::HostRel, in arg1: *mut sift_abi::handles::SiftPreaggPart, in arg2: *mut sift_abi::handles::SiftPreaggGranNulls, in oid1: u32, in index1: i32, out flag0: bool);
leaf_request!(PreaggStoredCanOpen(index1, arg0, arg1, arg2, arg3), sift_pg_f2exec_preagg_stored_can_open, in arg0: *mut sift_abi::HostRel, in arg1: *mut sift_abi::HostRel, in arg2: *mut sift_abi::HostRel, in arg3: *mut sift_abi::PgList, in index1: i32, out flag0: bool);
leaf_request!(PreaggStoredOpenShared(index1, index2, arg0, arg1, arg2, arg3), sift_pg_f2exec_preagg_stored_open_shared, out arg0: *mut sift_abi::HostRel, in arg1: *mut sift_abi::HostRel, in arg2: *mut sift_abi::PgList, in arg3: *mut *const sift_abi::PgList, in index1: i32, in index2: i32);
leaf_request!(ResetExprContext(arg0), sift_pg_f2exec_reset_expr_context, in arg0: *mut sift_abi::PgExprContext);
leaf_request!(ScanKeyEntryInitialize, sift_pg_f2exec_scan_key_entry_initialize, in arg0: *mut ScanKeyData, in value0: u64, in oid1: u32, in oid2: u32, in oid3: u32, in index0: i32, in index1: i32, in index2: i32);
leaf_request!(ScanKeyInit(oid1, value0, arg0, arg1), sift_pg_f2exec_scan_key_init, in arg0: *mut sift_abi::HostIndexScan, in arg1: *mut sift_abi::HostSlot, in value0: u64, in oid1: u32, out flag0: bool);
leaf_request!(ScopeKeyCode(oid1, arg0, value0), sift_pg_f2exec_scope_key_code, in arg0: *mut sift_abi::handles::SiftKeyMap, out number0: i64, in value0: u64, in oid1: u32);
leaf_request!(ScopeKeyDatum(oid1, arg0, number0), sift_pg_f2exec_scope_key_datum, in arg0: *mut sift_abi::handles::SiftKeyMap, in number0: i64, out value0: u64, in oid1: u32);
leaf_request!(ScopeSpecs(index1, arg0), sift_pg_f2exec_scope_specs, out arg0: *mut sift_abi::HostRel, in index1: i32);
leaf_request!(Sink(arg0, arg1), sift_pg_f2exec_sink, in arg0: *mut sift_abi::handles::SiftAggPipe, in arg1: *mut sift_abi::handles::SiftBatchSel);
leaf_request!(SlotGetallattrs(arg0), sift_pg_f2exec_slot_getallattrs, in arg0: *mut sift_abi::HostSlot);
leaf_request!(SlotGetattr(index1, arg0), sift_pg_f2exec_slot_getattr, in arg0: *mut sift_abi::HostSlot, out arg1: *mut sift_abi::PgTupleDesc, out value0: u64, in index1: i32, out flag0: bool);
leaf_request!(Spec(arg0), sift_pg_f2exec_spec, out arg0: *mut c_void, out arg1: *mut sift_abi::PgList, out arg2: *mut sift_abi::PgList, out arg3: *mut sift_abi::PgList, out arg4: *mut sift_abi::PgExprContext, out arg5: *mut sift_abi::HostSnap, out arg6: *mut PlanState, out arg7: *mut sift_abi::PgList, out arg8: *mut sift_abi::HostSlot, out arg9: *mut sift_abi::HostSlot, out value0: u64, out value1: u64, out index0: i32, out index1: i32, out flag0: bool);
leaf_request!(SpoolBudget(index1, arg0, arg1, value0), sift_pg_f2exec_spool_budget, out arg0: *mut sift_abi::handles::SiftSpool, in arg1: *mut c_void, in value0: u64, in index1: i32);
leaf_request!(TableBeginscan(arg0, arg1), sift_pg_f2exec_table_beginscan, out arg0: *mut sift_abi::HostRel, in arg1: *mut sift_abi::HostSnap);
leaf_request!(TableEndscan(arg0), sift_pg_f2exec_table_endscan, in arg0: *mut c_void);
leaf_request!(TableIndexFetchBegin(arg0), sift_pg_f2exec_table_index_fetch_begin, out arg0: *mut sift_abi::HostRel);
leaf_request!(TableScanGetnextslot(arg0, arg1), sift_pg_f2exec_table_scan_getnextslot, in arg0: *mut c_void, in arg1: *mut sift_abi::HostSlot, out flag0: bool);
leaf_request!(TableSlotCreate(arg0), sift_pg_f2exec_table_slot_create, out arg0: *mut sift_abi::HostRel);
leaf_request!(TtsValues(index0, arg0), sift_pg_f2exec_tts_values, out arg0: *mut sift_abi::HostSlot, out arg1: *mut bool, out arg2: *mut sift_abi::PgTupleDesc, out index0: i32);
leaf_request!(TupdescFinalize(arg0), sift_pg_f2exec_tupdesc_finalize, in arg0: *mut sift_abi::PgTupleDesc);
leaf_request!(TupleDescInitEntry(oid1, index1, index2, arg0), sift_pg_f2exec_tuple_desc_init_entry, in arg0: *mut sift_abi::PgTupleDesc, in arg1: *mut core::ffi::c_char, in oid1: u32, in index1: i32, in index2: i32);
leaf_request!(TupleDescInitEntryCollation(oid1, index1, arg0), sift_pg_f2exec_tuple_desc_init_entry_collation, in arg0: *mut sift_abi::PgTupleDesc, in oid1: u32, in index1: i32);
leaf_request!(TuplesortBeginHeap(index1, arg0, arg1, arg2, arg3, arg4), sift_pg_f2exec_tuplesort_begin_heap, out arg0: *mut sift_abi::PgTupleDesc, in arg1: *mut i16, in arg2: *mut u32, in arg3: *mut u32, in arg4: *mut bool, in index1: i32, in index2: i32);
leaf_request!(TuplesortGettupleslot(arg0, arg1), sift_pg_f2exec_tuplesort_gettupleslot, in arg0: *mut sift_abi::handles::Tuplesortstate, in arg1: *mut sift_abi::HostSlot, out flag0: bool);
leaf_request!(TuplesortPerformsort(arg0), sift_pg_f2exec_tuplesort_performsort, in arg0: *mut Tuplesortstate);
leaf_request!(TuplesortPuttupleslot(arg0, arg1), sift_pg_f2exec_tuplesort_puttupleslot, in arg0: *mut sift_abi::handles::Tuplesortstate, in arg1: *mut sift_abi::HostSlot);
leaf_request!(TuplesortSetBound(arg0, number0), sift_pg_f2exec_tuplesort_set_bound, in arg0: *mut sift_abi::handles::Tuplesortstate, in number0: i64);
leaf_request!(TuplestoreBeginHeap, sift_pg_f2exec_tuplestore_begin_heap, out arg0: *mut Tuplestorestate);
leaf_request!(TuplestorePutvalues(arg0, arg1, arg2, arg3), sift_pg_f2exec_tuplestore_putvalues, in arg0: *mut sift_abi::handles::Tuplestorestate, in arg1: *mut sift_abi::PgTupleDesc, in arg2: *mut u64, in arg3: *mut bool);
leaf_request!(TwoFoldDirectInputs(index1, arg0), sift_pg_f2exec_two_fold_direct_inputs, out arg0: *mut sift_abi::PgList, in index1: i32);
leaf_request!(TwoFoldNew(arg0, arg1, arg2, arg3, arg4), sift_pg_f2exec_two_fold_new, out arg0: *mut c_void, in arg1: *mut sift_abi::PgList, in arg2: *mut sift_abi::handles::ExprContext, in arg3: *mut sift_abi::HostMemCtx, in arg4: *mut sift_abi::PgTupleDesc);
leaf_request!(TwoHashProbe(index1, arg0, arg1), sift_pg_f2exec_two_hash_probe, out arg0: *mut c_void, in arg1: *mut sift_abi::HostSlot, in index1: i32);
leaf_request!(TwoPreaggSortStored(arg0), sift_pg_f2exec_two_preagg_sort_stored, in arg0: *mut TwoPreaggCtx);
leaf_request!(UnEmitLateRow, sift_pg_f2exec_un_emit_late_row, in arg0: *mut UnRun, in arg1: *mut sift_abi::handles::SiftVec, in arg2: *mut sift_abi::handles::SiftVec, in arg3: *mut *mut sift_abi::PgErrorData, in arg4: *mut sift_abi::PgErrorData, in oid1: u32, in index1: i32, in index2: i32);
leaf_request!(UnMonthColumn(index1, oid1, arg0, arg1, arg2, arg3, arg4), sift_pg_f2exec_un_month_column, in arg0: *mut sift_abi::handles::SiftUnEmit, in arg1: *mut sift_abi::handles::SiftVec, in arg2: *mut u64, in arg3: *mut sift_abi::HostMemCtx, out arg4: *mut sift_abi::handles::SiftVec, in oid1: u32, in index1: i32);
leaf_request!(UnPairsNew(index1, index2, oid1, arg0), sift_pg_f2exec_un_pairs_new, out arg0: *mut c_void, in oid1: u32, in index1: i32, in index2: i32);
leaf_request!(UnSetup(arg0, arg1, arg2, arg3), sift_pg_f2exec_un_setup, in arg0: *mut sift_abi::handles::SiftUnEmit, in arg1: *mut sift_abi::handles::SiftUnLayout, in arg2: *mut sift_abi::handles::SiftAggGroup, in arg3: *mut sift_abi::handles::SiftAggStarRun);
leaf_request!(VxOutInit(arg0, arg1), sift_pg_f2exec_vx_out_init, in arg0: *mut sift_abi::handles::SiftVxOut, in arg1: *mut sift_abi::HostMemCtx);
leaf_request!(AggFoldsOverflow(oid0, arg0), sift_pg_f2exec_agg_folds_overflow, out arg0: *mut sift_abi::handles::SiftAggCall, out oid0: u32, out oid1: u32, out flag0: bool, out flag1: bool, out flag2: bool);
leaf_request!(AggMemberPath(flag0, arg0), sift_pg_f2exec_agg_member_path, out arg0: *mut c_void, out arg1: *mut sift_abi::handles::Const, out index0: i32, out flag0: bool);
leaf_request!(AggRecfnNew(arg0, arg1), sift_pg_f2exec_agg_recfn_new, out arg0: *mut c_void, in arg1: *mut sift_abi::PgList);
leaf_request!(AggScopeExprGrain(oid0, arg0), sift_pg_f2exec_agg_scope_expr_grain, in arg0: *mut sift_abi::PgNode, out oid0: u32);
leaf_request!(AggScopeInputLayout(index1, index2, arg0, arg1), sift_pg_f2exec_agg_scope_input_layout, in arg0: *mut sift_abi::handles::ScopeSpec, in arg1: *mut sift_abi::handles::SiftScopeInputLayout, in index1: i32, in index2: i32);
leaf_request!(AggScopePartsKept(index1, arg0, arg1), sift_pg_f2exec_agg_scope_parts_kept, out arg0: *mut c_void, in arg1: *mut sift_abi::handles::PlanState, in index1: i32);
leaf_request!(AggScopeShow(arg0, arg1, arg2, arg3), sift_pg_f2exec_agg_scope_show, in arg0: *mut sift_abi::handles::ScopeShow, in arg1: *mut sift_abi::handles::PlanState, in arg2: *mut sift_abi::PgList, in arg3: *mut sift_abi::PgExplainState);
leaf_request!(AggScopeSpecUnpack(arg0), sift_pg_f2exec_agg_scope_spec_unpack, out arg0: *mut sift_abi::PgList);
leaf_request!(AggSpecUnpack(arg0, arg1), sift_pg_f2exec_agg_spec_unpack, out arg0: *mut sift_abi::PgList, in arg1: *mut sift_abi::handles::EState);
leaf_request!(AggUniqueColumn(oid1, oid2, index1), sift_pg_f2exec_agg_unique_column, in oid1: u32, in oid2: u32, in index1: i32, out flag0: bool);
leaf_request!(BufferIsValid(index1), sift_pg_f2exec_buffer_is_valid, in index1: i32);
leaf_request!(CscanRescan(arg0), sift_pg_f2exec_cscan_rescan, in arg0: *mut c_void);
leaf_request!(Css(arg0), sift_pg_f2exec_css, out arg0: *mut c_void, out arg1: *mut sift_abi::HostMemCtx, out index0: i32, out flag0: bool);
leaf_request!(CustomPs(arg0, arg1), sift_pg_f2exec_custom_ps, in arg0: *mut sift_abi::PgCustomScanState, in arg1: *mut sift_abi::PgList);
leaf_request!(Entity(arg0, arg1, arg2, arg3), sift_pg_f2exec_entity, in arg0: *mut sift_abi::HostScope, in arg1: *mut c_void, out arg2: *mut sift_abi::handles::SiftScopeShape, in arg3: *mut i32);
leaf_request!(ExecCopySlot(arg0, arg1), sift_pg_f2exec_exec_copy_slot, in arg0: *mut sift_abi::HostSlot, in arg1: *mut sift_abi::HostSlot, in flag0: bool);
leaf_request!(ExecEndNode(arg0), sift_pg_f2exec_exec_end_node, in arg0: *mut PlanState);
leaf_request!(ExecGetResultType(arg0), sift_pg_f2exec_exec_get_result_type, out arg0: *mut sift_abi::handles::PlanState, out index1: i32);
leaf_request!(ExecProcNode(arg0), sift_pg_f2exec_exec_proc_node, out arg0: *mut sift_abi::handles::PlanState, out flag0: bool);
leaf_request!(ExplainPropertyUinteger(value0, arg0, arg1), sift_pg_f2exec_explain_property_uinteger, in arg0: *mut sift_abi::PgExplainState, in arg1: *mut core::ffi::c_char, in value0: u64);
leaf_request!(FreeTupleDesc(arg0), sift_pg_f2exec_free_tuple_desc, in arg0: *mut sift_abi::PgTupleDesc);
leaf_request!(KeymapForget(arg0), sift_pg_f2exec_keymap_forget, in arg0: *mut sift_abi::handles::SiftKeyMap);
leaf_request!(KeymapType(oid1), sift_pg_f2exec_keymap_type, in oid1: u32, out flag0: bool);
leaf_request!(LeafCExprMut(arg0), sift_pg_f2exec_leaf_c_expr_mut, out arg0: *mut sift_abi::PgNode, out arg1: *mut c_void, in arg2: *mut sift_abi::handles::SiftAggExt, in arg3: *mut c_void, in arg4: *mut c_void, in index0: i32, out flag0: bool, out flag1: bool);
leaf_request!(LimitOr(arg0, arg1, arg2), sift_pg_f2exec_limit_or, out arg0: *mut sift_abi::HostPlannerInfo, out arg1: *mut c_void, out arg2: *mut c_void, out arg3: *mut sift_abi::PgList, out arg4: *mut sift_abi::handles::PathTarget, out arg5: *mut sift_abi::PgList, out value0: u64, out oid0: u32, out oid1: u32, out oid2: u32, out oid3: u32, out oid4: u32, out index0: i32, out flag0: bool, out flag1: bool, out flag2: bool, out flag3: bool, out flag4: bool, out cost0: f64, out cost1: f64, out cost2: f64, out cost3: f64);
leaf_request!(ListNth(oid0, index0, arg0), sift_pg_f2exec_list_nth, out arg0: *mut c_void, out arg1: *mut sift_abi::PgList, out arg2: *mut sift_abi::PgList, out arg3: *mut sift_abi::PgList, out arg4: *mut sift_abi::PgList, out arg5: *mut sift_abi::PgList, out oid0: u32, out oid1: u32, out oid2: u32, out oid3: u32, out index0: i32, out flag0: bool, out flag1: bool);
leaf_request!(PgTry(index1, flag0, arg0, arg1), sift_pg_f2exec_pg_try, out arg0: *mut c_void, in arg1: *mut sift_abi::handles::EState, in index1: i32, in flag0: bool);
leaf_request!(ScopeXsCount(arg0, arg1), sift_pg_f2exec_scope_xs_count, in arg0: *mut c_void, in arg1: *mut sift_abi::handles::SiftScopeExecStats);
leaf_request!(ScopeXsExplain(arg0, arg1), sift_pg_f2exec_scope_xs_explain, in arg0: *mut sift_abi::handles::SiftScopeExecStats, in arg1: *mut sift_abi::PgExplainState);
leaf_request!(SetCoversI64(oid1, number0, number1, arg0), sift_pg_f2exec_set_covers_i64, in arg0: *mut i64, in number0: i64, in number1: i64, in oid1: u32, out flag0: bool);
leaf_request!(Strcmp(arg0), sift_pg_f2exec_strcmp, out arg0: *mut PlanState, out arg1: *mut sift_abi::PgList, out arg2: *mut sift_abi::PgList, out flag0: bool, out flag1: bool);
leaf_request!(TuplestoreEnd(arg0), sift_pg_f2exec_tuplestore_end, in arg0: *mut Tuplestorestate);
leaf_request!(TuplestoreGettupleslot(arg0, arg1), sift_pg_f2exec_tuplestore_gettupleslot, in arg0: *mut sift_abi::handles::Tuplestorestate, in arg1: *mut sift_abi::HostSlot, out flag0: bool);
leaf_request!(FreeExecutorState(state), sift_pg_f2exec_free_executor_state, in state: *mut sift_abi::PgExecutorState);
leaf_request!(FreeRecordFunction(record), sift_pg_f2exec_agg_recfn_free, in record: *mut sift_abi::handles::SiftAggRecFn);
leaf_request!(ConstantListsEqual(left, right), sift_pg_f2exec_agg_scope_const_lists_equal, in left: *mut sift_abi::PgList, in right: *mut sift_abi::PgList, out equal: bool);
leaf_request!(EsSnapshot, sift_pg_f2exec_es_snapshot, in arg0: *mut sift_abi::PgExecutorState, out flag0: bool);
leaf_request!(PreaggGranReadProjectedOwned, sift_pg_f2exec_preagg_gran_read_projected_owned, in arg0: *mut sift_abi::HostRel, in arg1: *mut sift_abi::handles::SiftPreaggPart, in arg2: *mut sift_abi::handles::SiftPreaggReadSpec, in arg3: *mut sift_abi::handles::SiftPreaggGran, in oid1: u32, in index1: i32);
leaf_request!(PrepareExpr(expr, estate), sift_pg_f2exec_exec_prepare_expr, out expr: *mut sift_abi::handles::Expr, in estate: *mut sift_abi::handles::EState);
leaf_request!(OpenLateProbe(keys, values, estate, record), sift_pg_f2exec_agg_late_probe_open, out keys: *mut sift_abi::PgList, in values: *mut sift_abi::PgList, in estate: *mut sift_abi::handles::EState, in record: *mut sift_abi::handles::SiftAggRecFn);
leaf_request!(JsonFloatInt(ty, input), sift_pg_f2exec_agg_json_float_int, out integer: i64, in ty: u32, out result: i32, in input: f64);
leaf_request!(JsonFloatCheck(ty, input), sift_pg_f2exec_agg_json_float_int_203_3, in ty: u32, out result: i32, in input: f64);
leaf_request!(ReadJson(payload, context, ty, length, class, cast, float), sift_pg_f2exec_agg_json_exception_read, in payload: *mut c_void, in context: *mut c_void, out text: *mut c_void, out integer: i64, in ty: u32, in length: u32, out text_length: u32, out result: i32, in class: i32, in cast: bool, out float: f64);
leaf_request!(OpenRawStar(star, pipe), sift_pg_f2exec_agg_star_open_raw, in star: *mut c_void, in pipe: *mut c_void);
leaf_request!(AttachStar(star, pipe), sift_pg_f2exec_agg_star_attach, in star: *mut c_void, in pipe: *mut c_void);
leaf_request!(EmitPairs(emit, fact, elements, count), sift_pg_f2exec_un_emit_pairs, in emit: *mut sift_abi::handles::SiftUnEmit, in fact: *mut sift_abi::handles::SiftVec, in elements: *mut sift_abi::handles::SiftVec, in count: u32);
leaf_request!(FlushPairs(buffer, emit, fact), sift_pg_f2exec_un_pair_buf_flush, in buffer: *mut sift_abi::handles::SiftUnPairBuf, in emit: *mut sift_abi::handles::SiftUnEmit, in fact: *mut sift_abi::handles::SiftVec);
leaf_request!(PushPair(buffer, emit, fact, elements, row, key), sift_pg_f2exec_un_pair_buf_push, in buffer: *mut sift_abi::handles::SiftUnPairBuf, in emit: *mut sift_abi::handles::SiftUnEmit, in fact: *mut sift_abi::handles::SiftVec, in elements: *mut sift_abi::handles::SiftVec, in row: u32, in key: u32);
leaf_request!(EmitChunk(buffer, emit, fact, elements, keep, late, elements_len, row), sift_pg_f2exec_un_emit_chunk_batched, in buffer: *mut sift_abi::handles::SiftUnPairBuf, in emit: *mut sift_abi::handles::SiftUnEmit, in fact: *mut sift_abi::handles::SiftVec, in elements: *mut sift_abi::handles::SiftVec, in keep: *mut u64, in late: *mut sift_abi::PgErrorData, out count: u32, in elements_len: u32, in row: u32);
leaf_request!(NewUnnest(state, shared, pipe, used, threads, columns, elements, left), sift_pg_f2exec_par_unnest_new, out state: *mut sift_abi::HostMemCtx, in shared: *mut sift_abi::handles::SiftParWordShape, in pipe: *mut sift_abi::handles::SiftAggPipe, in used: u32, in threads: i32, in columns: i32, in elements: i32, in left: bool);
leaf_request!(NewGroupSink(sink, shared, bytes, threads), sift_pg_f2exec_agg_gsink_new, out sink: *mut sift_abi::HostMemCtx, in shared: *mut sift_abi::handles::SiftParWordShape, in bytes: u64, in threads: i32);
leaf_request!(CreateArenas(arenas, bytes, threads), sift_pg_f2exec_par_arenas_create, out arenas: *mut sift_abi::HostMemCtx, in bytes: u64, in threads: i32);
leaf_request!(EndSort(sort), sift_pg_f2exec_tuplesort_end, in sort: *mut sift_abi::handles::Tuplesortstate);
pub unsafe fn f2s_pg_entity_op(
    sc: *mut sift_abi::HostScope,
    op: i32,
    a0: i64,
    a1: u32,
    span: sift_f2_agg::scope::exec_ext::ScopeSpanC,
    p0: *mut c_void,
    p1: *mut c_void,
    p2: *mut c_void,
    u_out: *mut u32,
    b_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let sc = sc.cast();
        let mut legs = [0u64; 16];
        let mut result = sc;
        let mut count = 4;
        let mut matched = span.all;
        let mut need = p0;
        let st = match op {
            0 => sift_pg_f2exec_members_cubes(
                sc,
                p0,
                p1,
                p2,
                span.lo,
                span.hi,
                a1,
                span.all,
                span.hi_open,
                err,
            ),
            1 => sift_pg_f2exec_member_cube(
                sc,
                p0,
                a0,
                span.lo,
                span.hi,
                &mut matched,
                span.hi_open,
                err,
            ),
            2 => sift_pg_f2exec_added_cube(
                sc,
                p0,
                a0,
                span.lo,
                span.hi,
                &mut matched,
                span.hi_open,
                err,
            ),
            3 => sift_pg_f2exec_part_dirty(sc, a0, &mut matched, err),
            4 => sift_pg_f2exec_dead_count(sc, p0.cast(), &mut count, a1, err),
            5 => sift_pg_f2exec_dead_rows(sc, p0, p1.cast(), a1, err),
            6 => sift_pg_f2exec_f2s_key_runs(&mut result, a0, &mut count, err),
            7 => sift_pg_f2exec_f2s_rowset_member_sink(
                sc,
                p0,
                a0,
                span.lo,
                span.hi,
                a1,
                span.all,
                span.hi_open,
                err,
            ),
            8 => sift_pg_f2exec_slc_read_header(sc, p0, p1, &mut matched, err),
            9 => sift_pg_f2exec_slc_read_dict(sc, p0, p1, p2, err),
            10 => sift_pg_f2exec_slc_read_key(sc, p0, p1.cast(), a0, &mut count, &mut matched, err),
            11 => sift_pg_f2exec_scope_bytes_read(sc, p0, a0, a1, err),
            12 => sift_pg_f2exec_f2_scope_close(sc, err),
            13 => sift_pg_f2exec_f2_scope_need(sc, &mut need, err),
            14 => sift_pg_f2exec_f2_scope_rings(sc, a0, &mut count, &mut matched, err),
            15 => sift_pg_f2exec_scope_legs(
                p0.cast(),
                p1,
                legs.as_mut_ptr().cast(),
                a0,
                &mut matched,
                err,
            ),
            16 => sift_pg_f2exec_agg_route_keys(p0.cast(), p1, p2.cast(), a0, &mut count, a1, err),
            17 => sift_pg_f2exec_f2_scope_open_plan(
                &mut result,
                p0,
                p1,
                a0,
                span.lo,
                span.hi,
                a1,
                span.all,
                span.hi_open,
                err,
            ),
            _ => sift_pg_f2exec_f2_scope_open_storage(&mut result, p0, p1.cast(), a0, a1, err),
        };
        if st.is_ok() {
            match op {
                1 | 2 | 3 | 8 | 15 => *b_out = matched,
                4 | 16 => *u_out = count,
                6 => {
                    *p0.cast::<*mut c_void>() = result;
                    *u_out = count;
                }
                10 | 14 => {
                    *b_out = matched;
                    *u_out = count;
                }
                17 | 18 => *p2.cast::<*mut c_void>() = result,
                _ => {}
            }
        }
        st
    }
}
pub use explain::sift_pg_f2exec_derived_list_close as derived_list_close;
pub use explain::sift_pg_f2exec_derived_list_load_deps as derived_list_load_deps;
pub use explain::sift_pg_f2exec_derived_list_mvcc_bypass as derived_list_mvcc_bypass;
pub use explain::sift_pg_f2exec_derived_list_release as derived_list_release;
pub use explain::sift_pg_f2exec_derived_list_unlock as derived_list_unlock;
pub use explain::sift_pg_f2exec_f2_scope_excl_ok as scope_exclusion;
pub use explain::sift_pg_f2exec_f2s_key_members as scope_key_members;
pub use explain::sift_pg_f2exec_f2s_list_value_leaf as scope_list_value;
pub use explain::sift_pg_f2exec_f2s_lists_possible as scope_lists_possible;
pub use explain::sift_pg_f2exec_f2s_readiness as scope_readiness;
pub use explain::sift_pg_f2exec_f2s_storage_cfg as scope_storage_config;
pub use explain::sift_pg_f2exec_index_endscan as index_endscan;
pub use explain::sift_pg_f2exec_preagg_stored_close as preagg_stored_close;
pub use explain::sift_pg_f2exec_preagg_stored_close_list as preagg_stored_close_list;
pub use explain::sift_pg_f2exec_two_payload_equal as scope_payload_equal;
pub use paths::sift_pg_f2exec_cscan_rescan as cscan_rescan;
pub use paths::sift_pg_f2exec_exec_drop_single_tuple_table_slot as exec_drop_single_tuple_table_slot;
pub use paths::sift_pg_f2exec_explain_property_text as explain_property_text;
pub use paths::sift_pg_f2exec_table_endscan as table_endscan;
pub use paths::sift_pg_f2exec_table_index_fetch_end as table_index_fetch_end;
pub use paths::sift_pg_f2exec_table_scan_getnextslot as table_scan_getnextslot;
pub use paths::sift_pg_f2exec_tuplesort_end as tuplesort_end;
pub use paths::sift_pg_f2exec_tuplesort_gettupleslot as tuplesort_gettupleslot;
pub use star::sift_pg_f2exec_agg_json_exception_read as agg_json_exception_read;
pub use star::sift_pg_f2exec_agg_json_float_int as agg_json_float_int;
pub use star::sift_pg_f2exec_agg_star_attach as agg_star_attach;
pub use star::sift_pg_f2exec_agg_star_next_raw as agg_star_next_raw;
pub use star::sift_pg_f2exec_agg_star_open_raw as agg_star_open_raw;
pub use star::sift_pg_f2exec_agg_vet_begin as agg_vet_begin;
