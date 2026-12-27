use core::ffi::c_void;
use sift_abi::{PgExplainState, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
mod catalog;
mod hybrid;
mod scope;
use crate::plan::bridge::pg::planner::catalog::*;
use crate::plan::bridge::pg::planner::hybrid::*;
use crate::plan::bridge::pg::planner::scope::*;

pub(crate) trait Request {
    unsafe fn call(&mut self, err: *mut SiftErrBuf) -> SiftStatus;
    fn execute(&mut self) -> Result<(), SiftError> {
        unsafe { sift_pg_base::host_result!(self.call()) }
    }
}
macro_rules! request {
 ($name:ident { $($field:ident: $ty:ty),* } |$a:ident,$err:ident| $call:expr) => {
  #[derive(Default)]
  pub(crate) struct $name { $(pub(crate) $field:$ty,)* }
  impl Request for $name {
   unsafe fn call(&mut self,$err:*mut SiftErrBuf)->SiftStatus {
    let $a=self;
    unsafe { $call }
   }

  }
 };
}
pub(crate) fn hash_part(part: &mut [u64; 3], seed: u64) -> Result<(), SiftError> {
    unsafe { sift_pg_base::host_result!(sift_pg_plan_datum_get_uint64(part.as_mut_ptr(), seed)) }
}
request!(AggAggPrice { arg0: *mut c_void, arg1: *mut c_void, value0: u64 } |a, err| sift_pg_plan_agg_agg_price(a.arg0, &raw mut a.arg1, a.value0, err));
request!(AggCompileOn { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, value0: u64 } |a, err| sift_pg_plan_agg_compile_on(a.arg0, a.arg1, a.arg2, &raw mut a.value0, err));
request!(AggDocChain { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, number1: i64, value0: u64 } |a, err| sift_pg_plan_agg_doc_chain(a.arg0, a.arg1, &raw mut a.arg2, &raw mut a.number1, &raw mut a.value0, err));
request!(AggDropUnusedLaterals { arg0: *mut c_void } |a, err| sift_pg_plan_agg_drop_unused_laterals(a.arg0, err));
request!(AggExplainHeapChecks { arg0: *mut PgExplainState, arg1: *mut c_void, value0: u64, value1: u64 } |a, err| sift_pg_plan_agg_explain_heap_checks(a.arg0, a.arg1, a.value0, a.value1, err));
request!(AggFuseGatesFit { arg0: *mut c_void, value0: u64 } |a, err| sift_pg_plan_agg_fuse_gates_fit(a.arg0, &raw mut a.value0, err));
request!(AggGroupExprsOf { arg0: *mut c_void, value0: u64 } |a, err| sift_pg_plan_agg_group_exprs_of(a.arg0, &raw mut a.value0, err));
request!(AggNormalizeOrMembership { arg0: *mut c_void } |a, err| sift_pg_plan_agg_normalize_or_membership(a.arg0, err));
request!(AggNumericNan { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, value0: u64, value1: u64, value2: u64 } |a, err| sift_pg_plan_agg_numeric_nan(a.arg0, &raw mut a.arg1, &raw mut a.arg2, a.value0, a.value1, &raw mut a.value2, err));
request!(AggPartPruneStartShare { arg0: *mut c_void, number1: i64, value0: u64 } |a, err| sift_pg_plan_agg_part_prune_start_share(a.arg0, a.number1, &raw mut a.value0, err));
request!(AggPlainGroupingSets { arg0: *mut c_void } |a, err| sift_pg_plan_agg_plain_grouping_sets(a.arg0, err));
request!(AggPlanIndex { arg0: *mut c_void, arg1: *mut c_void } |a, err| sift_pg_plan_agg_plan_index(a.arg0, a.arg1, err));
request!(AggPlanShape { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, value0: u64 } |a, err| sift_pg_plan_agg_plan_shape(a.arg0, a.arg1, a.arg2, &raw mut a.value0, err));
request!(AggPlanTable { arg0: *mut c_void, value0: u64 } |a, err| sift_pg_plan_agg_plan_table(a.arg0, &raw mut a.value0, err));
request!(AggPruneGroupingSets { arg0: *mut c_void, value0: u64 } |a, err| sift_pg_plan_agg_prune_grouping_sets(a.arg0, &raw mut a.value0, err));
request!(AggRowsSourceScanPrice { arg0: *mut c_void, value0: u64, value1: u64, value2: u64 } |a, err| sift_pg_plan_agg_rows_source_scan_price(a.arg0, &raw mut a.value0, &raw mut a.value1, a.value2, err));
request!(AggScopeAddDimFilter { arg0: *mut c_void, arg1: *mut c_void, number1: i64, value0: u64, value1: u64, value2: u64, value3: u64 } |a, err| sift_pg_plan_agg_scope_add_dim_filter(a.arg0, a.arg1, a.number1, &raw mut a.value0, a.value1, a.value2, a.value3, err));
request!(AggScopePlanRouteShare { arg0: *mut c_void, value0: u64 } |a, err| sift_pg_plan_agg_scope_plan_route_share(a.arg0, &raw mut a.value0, err));
request!(AggScopeRuntimeStableExpr { arg0: *mut c_void, arg1: *mut c_void, number1: i64, value0: u64, value1: u64 } |a, err| sift_pg_plan_agg_scope_runtime_stable_expr(a.arg0, a.arg1, &raw mut a.number1, a.value0, &raw mut a.value1, err));
request!(AggScopeScalarDim { arg0: *mut c_void, arg1: *mut c_void, number1: i64, value0: u64 } |a, err| sift_pg_plan_agg_scope_scalar_dim(a.arg0, a.arg1, &raw mut a.number1, &raw mut a.value0, err));
request!(AggSourceOpen { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void, arg4: *mut c_void, arg5: *mut c_void, arg6: *mut c_void, value0: u64 } |a, err| sift_pg_plan_agg_source_open(a.arg0, a.arg1, a.arg2, a.arg3, a.arg4, &raw mut a.arg5, &raw mut a.arg6, &raw mut a.value0, err));
request!(AggSpecOfSource { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, number1: i64, number2: i64, value0: u64 } |a, err| sift_pg_plan_agg_spec_of_source(a.arg0, a.arg1, a.arg2, a.number1, a.number2, a.value0, err));
request!(AggStageTarget { arg0: *mut c_void, arg1: *mut c_void } |a, err| sift_pg_plan_agg_stage_target(a.arg0, a.arg1, err));
request!(AggTextCost { arg0: *mut c_void, value0: u64, value1: u64 } |a, err| sift_pg_plan_agg_text_cost(a.arg0, &raw mut a.value0, &raw mut a.value1, err));
request!(AggTopAttnoOf { arg0: *mut c_void, arg1: *mut c_void, number1: i64 } |a, err| sift_pg_plan_agg_top_attno_of(a.arg0, a.arg1, &raw mut a.number1, err));
request!(
    AggTypeNative {
        number1: i64,
        value0: u64,
        value1: u64,
        value2: u64,
        value3: u64
    } | a,
    err | sift_pg_plan_agg_type_native(
        &raw mut a.number1,
        a.value0,
        &raw mut a.value1,
        &raw mut a.value2,
        &raw mut a.value3,
        err
    )
);
request!(AggUnnestArrayRte { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, number1: i64, value0: u64 } |a, err| sift_pg_plan_agg_unnest_array_rte(a.arg0, a.arg1, a.arg2, &raw mut a.number1, &raw mut a.value0, err));
request!(AggregatePaths { variant: i64, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void } |a, err| match a.variant { 14 => sift_pg_plan_agg_lookup_paths(a.arg0, a.arg1, a.arg2, a.arg3, err), 15 => sift_pg_plan_agg_partition_paths(a.arg0, a.arg1, a.arg2, a.arg3, err), 16 => sift_pg_plan_agg_scan_paths(a.arg0, a.arg1, a.arg2, a.arg3, err), _ => unreachable!() });
request!(ArmMask { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void, number1: i64, value0: u64 } |a, err| sift_pg_plan_arm_mask(a.arg0, a.arg1, a.arg2, a.arg3, a.number1, &raw mut a.value0, err));
request!(BarrierArriveAndWait { arg0: *mut c_void, value0: u64 } |a, err| sift_pg_plan_barrier_arrive_and_wait(a.arg0, a.value0, err));
request!(BarrierAttach { arg0: *mut c_void, number1: i64 } |a, err| sift_pg_plan_barrier_attach(a.arg0, &raw mut a.number1, err));
request!(BarrierDetach { arg0: *mut c_void } |a, err| sift_pg_plan_barrier_detach(a.arg0, err));
request!(CheckStackDepth { arg0: *mut c_void, arg1: *mut c_void, value0: u64 } |a, err| sift_pg_plan_check_stack_depth(a.arg0, a.arg1, &raw mut a.value0, err));
request!(
    ConnIntegerType {
        value0: u64,
        value1: u64,
        value2: u64
    } | a,
    err | sift_pg_plan_conn_integer_type(a.value0, a.value1, &raw mut a.value2, err)
);
request!(Consume { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, number1: i64, value0: u64 } |a, err| sift_pg_plan_consume(a.arg0, a.arg1, a.arg2, a.number1, a.value0, err));
request!(ContainVolatileFunctions { arg0: *mut c_void, value0: u64 } |a, err| sift_pg_plan_contain_volatile_functions(a.arg0, &raw mut a.value0, err));
request!(ContainVolatileFunctions233 { arg0: *mut c_void, value0: u64 } |a, err| sift_pg_plan_contain_volatile_functions_23_3(a.arg0, &raw mut a.value0, err));
request!(CopyObject { arg0: *mut c_void, value0: u64 } |a, err| sift_pg_plan_copy_object(a.arg0, &raw mut a.value0, err));
request!(CteDiscoverScans { arg0: *mut c_void, arg1: *mut c_void } |a, err| sift_pg_plan_cte_discover_scans(a.arg0, a.arg1, err));
request!(CteMarkJoinOrigins { arg0: *mut c_void, value0: u64 } |a, err| sift_pg_plan_cte_mark_join_origins(a.arg0, &raw mut a.value0, err));
request!(CtePlanCteAlternative { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void, arg4: *mut c_void, arg5: *mut c_void, arg6: *mut c_void, arg8: *mut c_void, arg9: *mut c_void, value0: u64 } |a, err| sift_pg_plan_cte_plan_cte_alternative(a.arg0, a.arg1, a.arg2, a.arg3, a.arg4, a.arg5, a.arg6, a.arg8, a.arg9, &raw mut a.value0, err));
request!(CtePlanDimensionAlternative { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void, arg4: *mut c_void, arg5: *mut c_void, arg7: *mut c_void, arg8: *mut c_void, value0: u64 } |a, err| sift_pg_plan_cte_plan_dimension_alternative(a.arg0, a.arg1, a.arg2, a.arg3, a.arg4, a.arg5, a.arg7, a.arg8, &raw mut a.value0, err));
request!(CtePlanLateralShareAlternative { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void, arg4: *mut c_void, arg5: *mut c_void, arg6: *mut c_void, arg7: *mut c_void, arg9: *mut c_void, value0: u64 } |a, err| sift_pg_plan_cte_plan_lateral_share_alternative(a.arg0, a.arg1, a.arg2, a.arg3, a.arg4, a.arg5, a.arg6, a.arg7, a.arg9, &raw mut a.value0, err));
request!(CtePlanPlainIn { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void, arg4: *mut c_void, arg6: *mut c_void, value0: u64, value1: u64 } |a, err| sift_pg_plan_cte_plan_plain_in(a.arg0, a.arg1, a.arg2, a.arg3, a.arg4, a.arg6, &raw mut a.value0, a.value1, err));
request!(CtePlanQuery { arg0: *mut c_void, arg1: *mut c_void, value0: u64 } |a, err| sift_pg_plan_cte_plan_root(a.arg0, a.arg1, &raw mut a.value0, err));
request!(CtePlanUnionBucketsAlternative { arg0: *mut c_void, arg1: *mut c_void, arg3: *mut c_void, value0: u64 } |a, err| sift_pg_plan_cte_plan_union_buckets_alternative(a.arg0, a.arg1, a.arg3, &raw mut a.value0, err));
request!(CtePrepareCteVariant { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void, arg5: *mut c_void, value0: u64, value1: u64 } |a, err| sift_pg_plan_cte_prepare_cte_variant(a.arg0, a.arg1, a.arg2, a.arg3, &raw mut a.arg5, &raw mut a.value0, a.value1, err));
request!(CteRestoreJoinOrigins { arg0: *mut c_void, arg1: *mut c_void } |a, err| sift_pg_plan_cte_restore_join_origins(a.arg0, a.arg1, err));
request!(
    CteScanMemoTable { value0: u64 } | a,
    err | sift_pg_plan_cte_scan_memo_table(&raw mut a.value0, err)
);
request!(
    DateToTs {
        number0: i64,
        number1: i64,
        number2: i64,
        value0: u64
    } | a,
    err | sift_pg_plan_date_to_ts(
        a.number0,
        &raw mut a.number1,
        &raw mut a.number2,
        &raw mut a.value0,
        err
    )
);
request!(
    DatumGetCstring { value0: u64 } | a,
    err | sift_pg_plan_datum_get_cstring(&raw mut a.value0, err)
);
request!(
    DatumGetFloat8 {
        value0: u64,
        value1: u64
    } | a,
    err | sift_pg_plan_datum_get_float8(&raw mut a.value0, &raw mut a.value1, err)
);
request!(
    DatumGetIntervalP {
        number1: i64,
        number2: i64,
        number3: i64,
        value0: u64,
        value1: u64
    } | a,
    err | sift_pg_plan_datum_get_interval_p(
        &raw mut a.number1,
        &raw mut a.number2,
        &raw mut a.number3,
        a.value0,
        &raw mut a.value1,
        err
    )
);
request!(
    DatumGetTimestamp {
        number0: i64,
        number1: i64,
        number2: i64,
        number3: i64,
        value0: u64,
        value1: u64,
        value2: u64,
        value3: u64
    } | a,
    err | sift_pg_plan_datum_get_timestamp(
        &raw mut a.number0,
        &raw mut a.number1,
        a.number2,
        a.number3,
        a.value0,
        a.value1,
        a.value2,
        a.value3,
        err
    )
);
request!(DatumGetUuidp { arg1: *mut c_void, value0: u64 } |a, err| sift_pg_plan_datum_get_uuidp(&raw mut a.arg1, a.value0, err));
request!(
    DatumIsEqual {
        number1: i64,
        value0: u64,
        value1: u64,
        value2: u64
    } | a,
    err | sift_pg_plan_datum_is_equal(a.number1, &raw mut a.value0, a.value1, a.value2, err)
);
request!(DeparseExpression { arg0: *mut c_void, arg1: *mut PgExplainState, arg2: *mut c_void, arg4: *mut c_void, value0: u64 } |a, err| sift_pg_plan_deparse_expression(a.arg0, a.arg1, a.arg2, a.arg4, &raw mut a.value0, err));
request!(DirectFunctionCall1 { arg0: *mut c_void, arg1: *mut c_void, value0: u64 } |a, err| sift_pg_plan_direct_function_call1(a.arg0, a.arg1, a.value0, err));
request!(DistinctNumericWire { arg1: *mut c_void, value0: u64, value1: u64 } |a, err| sift_pg_plan_distinct_numeric_wire(&raw mut a.arg1, a.value0, &raw mut a.value1, err));
request!(Equal { arg0: *mut c_void, arg1: *mut c_void, value0: u64 } |a, err| sift_pg_plan_equal(a.arg0, a.arg1, &raw mut a.value0, err));
request!(ExplainPropertyInteger { arg0: *mut c_void, arg2: *mut PgExplainState, number1: i64 } |a, err| sift_pg_plan_explain_property_integer(a.arg0, a.arg2, a.number1, err));
request!(ExplainPropertyText { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut PgExplainState } |a, err| sift_pg_plan_explain_property_text(a.arg0, a.arg1, a.arg2, err));
request!(ExplainPropertyUinteger { arg0: *mut c_void, arg2: *mut PgExplainState, value0: u64 } |a, err| sift_pg_plan_explain_property_uinteger(a.arg0, a.arg2, a.value0, err));
request!(ExprType { arg0: *mut c_void, value0: u64 } |a, err| sift_pg_plan_expr_type(a.arg0, &raw mut a.value0, err));
request!(ExpressionTreeMutator { arg0: *mut c_void, arg2: *mut c_void, value0: u64 } |a, err| sift_pg_plan_expression_tree_mutator(a.arg0, a.arg2, &raw mut a.value0, err));
request!(ExpressionTreeWalker231 { arg0: *mut c_void, arg1: *mut c_void, value0: u64 } |a, err| sift_pg_plan_expression_tree_walker_23_1(a.arg0, a.arg1, &raw mut a.value0, err));
request!(FitPush { variant: i64, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void, number1: i64, value0: u64 } |a, err| match a.variant { 4 => sift_pg_plan_agg_star_fit_raw_push(a.arg0, a.arg1, a.arg2, a.arg3, a.number1, &raw mut a.value0, err), 5 => sift_pg_plan_agg_star_fit_push(a.arg0, a.arg1, a.arg2, a.number1, &raw mut a.value0, err), _ => unreachable!() });
request!(
    FuncVolatile { value0: u64 } | a,
    err | sift_pg_plan_func_volatile(&raw mut a.value0, err)
);
request!(
    GetCommutator { value0: u64 } | a,
    err | sift_pg_plan_get_commutator(&raw mut a.value0, err)
);
request!(GetElementType { arg0: *mut c_void, value0: u64 } |a, err| sift_pg_plan_get_element_type(a.arg0, &raw mut a.value0, err));
request!(GetElementType253 { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, number1: i64, number2: i64, value0: u64, value1: u64 } |a, err| sift_pg_plan_get_element_type_25_3(a.arg0, &raw mut a.arg1, &raw mut a.arg2, &raw mut a.number1, &raw mut a.number2, &raw mut a.value0, &raw mut a.value1, err));
request!(
    GetNegator { value0: u64 } | a,
    err | sift_pg_plan_get_negator(&raw mut a.value0, err)
);
request!(
    GetOpOpfamilyStrategy {
        value0: u64,
        value1: u64
    } | a,
    err | sift_pg_plan_get_op_opfamily_strategy(&raw mut a.value0, a.value1, err)
);
request!(
    GetOpcode { value0: u64 } | a,
    err | sift_pg_plan_get_opcode(&raw mut a.value0, err)
);
request!(GetTleByResno { arg0: *mut c_void, number1: i64, value0: u64 } |a, err| sift_pg_plan_get_tle_by_resno(a.arg0, a.number1, &raw mut a.value0, err));
request!(GjBitsClose { arg0: *mut c_void } |a, err| sift_pg_plan_gj_bits_close(a.arg0, err));
request!(GjBitsGet { arg0: *mut c_void, value0: u64 } |a, err| sift_pg_plan_gj_bits_get(a.arg0, &raw mut a.value0, err));
request!(GjBitsOpen { arg0: *mut c_void, value0: u64 } |a, err| sift_pg_plan_gj_bits_open(a.arg0, &raw mut a.value0, err));
request!(GjBitsSet { arg0: *mut c_void, value0: u64 } |a, err| sift_pg_plan_gj_bits_set(a.arg0, a.value0, err));
request!(HashDestroy { arg0: *mut c_void } |a, err| sift_pg_plan_hash_destroy(a.arg0, err));
request!(HybridBEmit { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void } |a, err| sift_pg_plan_hybrid_b_emit(a.arg0, a.arg1, a.arg2, err));
request!(HybridChunk { variant: i64, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, value0: u64 } |a, err| match a.variant { 0 => sift_pg_plan_hybrid_b_chunk(a.arg0, a.arg1, a.arg2, &raw mut a.value0, err), 1 => sift_pg_plan_hybrid_b_chunk_pages(a.arg0, a.arg1, a.arg2, &raw mut a.value0, err), _ => unreachable!() });
request!(IndexClose { arg0: *mut c_void } |a, err| sift_pg_plan_index_close(a.arg0, err));
request!(
    IndexOpen { value0: u64 } | a,
    err | sift_pg_plan_index_open(&raw mut a.value0, err)
);
request!(
    IntKey {
        number1: i64,
        value0: u64,
        value1: u64
    } | a,
    err | sift_pg_plan_int_key(&raw mut a.number1, a.value0, a.value1, err)
);
request!(IntKey97 { arg0: *mut c_void, number1: i64, number2: i64, value0: u64, value1: u64, value2: u64 } |a, err| sift_pg_plan_int_key_9_7(a.arg0, &raw mut a.number1, &raw mut a.number2, a.value0, a.value1, &raw mut a.value2, err));
request!(JsonBuildObjectSwap { arg0: *mut c_void } |a, err| sift_pg_plan_json_build_object_swap(a.arg0, err));
request!(KeystoreClose { arg0: *mut c_void } |a, err| sift_pg_plan_keystore_close(a.arg0, err));
request!(KeystoreEnsureAll { arg0: *mut c_void, arg1: *mut c_void } |a, err| sift_pg_plan_keystore_ensure_all(a.arg0, a.arg1, err));
request!(KeystoreFind { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, number1: i64, value0: u64, value1: u64, value2: u64, value3: u64 } |a, err| sift_pg_plan_keystore_find(a.arg0, &raw mut a.arg1, &raw mut a.arg2, a.number1, &raw mut a.value0, &raw mut a.value1, &raw mut a.value2, a.value3, err));
request!(KeystoreFindCode { arg0: *mut c_void, arg1: *mut c_void, value0: u64 } |a, err| sift_pg_plan_keystore_find_code(a.arg0, a.arg1, &raw mut a.value0, err));
request!(KeystoreIntern { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void } |a, err| sift_pg_plan_keystore_intern(a.arg0, a.arg1, a.arg2, a.arg3, err));
request!(KeystoreNeed { arg0: *mut c_void, arg1: *mut c_void, number1: i64, value0: u64 } |a, err| sift_pg_plan_keystore_need(a.arg0, a.arg1, a.number1, &raw mut a.value0, err));
request!(
    KeystoreOpen {
        number1: i64,
        value0: u64
    } | a,
    err | sift_pg_plan_keystore_open(a.number1, &raw mut a.value0, err)
);
request!(KeystoreRefresh { arg0: *mut c_void } |a, err| sift_pg_plan_keystore_refresh(a.arg0, err));
request!(KeystoreString { arg0: *mut c_void, arg1: *mut c_void, value0: u64, value1: u64 } |a, err| sift_pg_plan_keystore_string(a.arg0, &raw mut a.arg1, a.value0, &raw mut a.value1, err));
request!(Lappend { arg0: *mut c_void, arg1: *mut c_void, value0: u64 } |a, err| sift_pg_plan_lappend(a.arg0, a.arg1, &raw mut a.value0, err));
request!(Lappend2313 { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void } |a, err| sift_pg_plan_lappend_23_13(a.arg0, a.arg1, &raw mut a.arg2, err));
request!(
    Limit { value0: u64 } | a,
    err | sift_pg_plan_limit(&raw mut a.value0, err)
);
request!(ListFree { arg0: *mut c_void } |a, err| sift_pg_plan_list_free(a.arg0.cast(), err));
request!(ListFreeDeep { arg0: *mut c_void } |a, err| sift_pg_plan_list_free_deep(a.arg0, err));
request!(ListMake1 { arg0: *mut c_void, value0: u64 } |a, err| sift_pg_plan_list_make1(a.arg0, &raw mut a.value0, err));
request!(ListMake5 { arg0: *mut c_void, number1: i64, number2: i64, number3: i64, value0: u64 } |a, err| sift_pg_plan_list_make5(&raw mut a.arg0, a.number1, a.number2, a.number3, a.value0, err));
request!(
    LookupTypeCache { value0: u64 } | a,
    err | sift_pg_plan_lookup_type_cache(&raw mut a.value0, err)
);
request!(
    LookupTypeCache66 { value0: u64 } | a,
    err | sift_pg_plan_lookup_type_cache_6_6(&raw mut a.value0, err)
);
request!(MakeNode { arg0: *mut c_void, arg1: *mut c_void } |a, err| sift_pg_plan_make_node(a.arg0, &raw mut a.arg1, err));
request!(
    MakeVar {
        number1: i64,
        value0: u64,
        value1: u64
    } | a,
    err | sift_pg_plan_make_var(a.number1, &raw mut a.value0, a.value1, err)
);
request!(MayUnion { arg0: *mut c_void, arg1: *mut c_void, value0: u64 } |a, err| sift_pg_plan_may_union(a.arg0, a.arg1, &raw mut a.value0, err));
request!(MemAllocsetCreate { arg0: *mut c_void, arg2: *mut c_void, value0: u64 } |a, err| sift_pg_plan_mem_allocset_create(a.arg0, a.arg2, &raw mut a.value0, err));
request!(MemoryContextAlloc { arg0: *mut c_void, arg1: *mut c_void, number1: i64, value0: u64, value1: u64 } |a, err| sift_pg_plan_memory_context_alloc(a.arg0, a.arg1, &raw mut a.number1, a.value0, &raw mut a.value1, err));
request!(MemoryContextAllocZero { arg0: *mut c_void, arg1: *mut c_void } |a, err| sift_pg_plan_memory_context_alloc_zero(a.arg0, &raw mut a.arg1, err));
request!(MemoryContextSwitchTo { arg0: *mut c_void, value0: u64 } |a, err| sift_pg_plan_memory_context_switch_to(a.arg0, &raw mut a.value0, err));
request!(MemoryContextSwitchTo241 { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void } |a, err| sift_pg_plan_memory_context_switch_to_24_1(a.arg0, a.arg1, a.arg2, err));
request!(
    OidIsValid { value0: u64 } | a,
    err | sift_pg_plan_oid_is_valid(&raw mut a.value0, err)
);
request!(PgDetoastDatum { arg1: *mut c_void, value0: u64, value1: u64 } |a, err| sift_pg_plan_pg_detoast_datum(&raw mut a.arg1, a.value0, &raw mut a.value1, err));
request!(PgDetoastDatumPacked { arg1: *mut c_void, arg2: *mut c_void, value0: u64, value1: u64 } |a, err| sift_pg_plan_pg_detoast_datum_packed(&raw mut a.arg1, &raw mut a.arg2, a.value0, &raw mut a.value1, err));
request!(
    PrepareSortSupportFromOrderingOp {
        value0: u64,
        value1: u64,
        value2: u64
    } | a,
    err | sift_pg_plan_prepare_sort_support_ordering(a.value0, a.value1, &raw mut a.value2, err)
);
request!(Psprintf { arg0: *mut c_void, arg2: *mut c_void, value0: u64 } |a, err| sift_pg_plan_psprintf(a.arg0, a.arg2, &raw mut a.value0, err));
request!(RsOwn { arg0: *mut c_void, arg1: *mut c_void, arg3: *mut c_void, value0: u64 } |a, err| sift_pg_plan_rs_own(a.arg0, a.arg1, a.arg3, &raw mut a.value0, err));
request!(ScanKeyEntryInitialize { arg0: *mut c_void, number1: i64, value0: u64, value1: u64, value2: u64 } |a, err| sift_pg_plan_scan_key_entry_initialize(a.arg0, a.number1, a.value0, a.value1, a.value2, err));
request!(ScopeRelation { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void, number1: i64, number2: i64, number3: i64 } |a, err| sift_pg_plan_scope_relation(a.arg0, a.arg1, a.arg2, &raw mut a.arg3, a.number1, &raw mut a.number2, &raw mut a.number3, err));
request!(ScopeSpecs { arg0: *mut c_void, value0: u64 } |a, err| sift_pg_plan_scope_specs(a.arg0, &raw mut a.value0, err));
request!(
    ShmRegisterBeforeExit {} | _a,
    err | sift_pg_plan_shm_register_before_exit(err)
);
request!(SiftAsofNext { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, value0: u64 } |a, err| sift_pg_plan_sift_asof_next(a.arg0, a.arg1, a.arg2, &raw mut a.value0, err));
request!(SiftAsofRetain { arg0: *mut c_void, arg1: *mut c_void, value0: u64 } |a, err| sift_pg_plan_sift_asof_retain(a.arg0, a.arg1, a.value0, err));
request!(SiftDamageOtherData { arg0: *mut c_void, number1: i64, value0: u64, value1: u64, value2: u64 } |a, err| sift_pg_plan_sift_damage_other_data(a.arg0, a.number1, a.value0, a.value1, &raw mut a.value2, err));
request!(SiftJoinMatchFn { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, value0: u64 } |a, err| sift_pg_plan_sift_join_match_fn(a.arg0, a.arg1, a.arg2, &raw mut a.value0, err));
request!(SiftJparBuildFn { arg0: *mut c_void, arg1: *mut c_void, value0: u64, value1: u64 } |a, err| sift_pg_plan_sift_jpar_build_fn(a.arg0, a.arg1, a.value0, &raw mut a.value1, err));
request!(
    SiftPlanCount {} | _a,
    err | sift_pg_plan_sift_plan_count(err)
);
request!(SiftStarUnmatchedFn { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, number1: i64 } |a, err| sift_pg_plan_sift_star_unmatched_fn(a.arg0, a.arg1, a.arg2, a.number1, err));
request!(SlotGetattr { arg0: *mut c_void, number1: i64, value0: u64, value1: u64 } |a, err| sift_pg_plan_slot_getattr(a.arg0, a.number1, &raw mut a.value0, &raw mut a.value1, err));
request!(SpillCreate { arg0: *mut c_void, value0: u64 } |a, err| sift_pg_plan_spill_create(a.arg0, &raw mut a.value0, err));
request!(SpillDrop { arg0: *mut c_void, value0: u64 } |a, err| sift_pg_plan_spill_drop(a.arg0, a.value0, err));
request!(SpillFree { arg0: *mut c_void } |a, err| sift_pg_plan_spill_free(a.arg0, err));
request!(SpillGet { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void, arg4: *mut c_void, value0: u64 } |a, err| sift_pg_plan_spill_get(a.arg0, a.arg1, a.arg2, a.arg3, a.arg4, &raw mut a.value0, err));
request!(SpillPut { arg0: *mut c_void, arg1: *mut c_void, value0: u64, value1: u64, value2: u64 } |a, err| sift_pg_plan_spill_put(a.arg0, a.arg1, a.value0, a.value1, a.value2, err));
request!(SpillRewind { arg0: *mut c_void, value0: u64 } |a, err| sift_pg_plan_spill_rewind(a.arg0, a.value0, err));
request!(StarLazyClose { arg0: *mut c_void } |a, err| sift_pg_plan_star_lazy_close(a.arg0, err));
request!(StarLazyProbe { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, value0: u64 } |a, err| sift_pg_plan_star_lazy_probe(a.arg0, a.arg1, a.arg2, &raw mut a.value0, err));
request!(StripDisableCost { arg0: *mut c_void, value0: u64 } |a, err| sift_pg_plan_strip_disable_cost(a.arg0, &raw mut a.value0, err));
request!(TableClose { arg0: *mut c_void } |a, err| sift_pg_plan_table_close(a.arg0, err));
request!(
    TextDatumGetCstring { value0: u64 } | a,
    err | sift_pg_plan_text_datum_get_cstring(&raw mut a.value0, err)
);
request!(TextDatumGetCstring70 { arg0: *mut c_void, value0: u64 } |a, err| sift_pg_plan_text_datum_get_cstring_7_0(&raw mut a.arg0, a.value0, err));
request!(TreeWalk { variant: i64, arg0: *mut c_void, arg1: *mut c_void, value0: u64 } |a, err| match a.variant { 0 => sift_pg_plan_expression_tree_walker(a.arg0, a.arg1, &raw mut a.value0, err), 2 => sift_pg_plan_query_tree_walker(a.arg0, a.arg1, &raw mut a.value0, err), _ => unreachable!() });
request!(
    WaitEventExtensionNew { value0: u64 } | a,
    err | sift_pg_plan_wait_event_extension_new(&raw mut a.value0, err)
);
request!(
    XtimeBound {
        number1: i64,
        number2: i64,
        number3: i64,
        value0: u64,
        value1: u64,
        value2: u64
    } | a,
    err | sift_pg_plan_xtime_bound(
        &raw mut a.number1,
        &raw mut a.number2,
        &raw mut a.number3,
        a.value0,
        a.value1,
        a.value2,
        err
    )
);
