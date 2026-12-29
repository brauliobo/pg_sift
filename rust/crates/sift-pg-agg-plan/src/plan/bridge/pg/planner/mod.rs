use crate::guard::call_host;
use crate::plan::join::pg::u64_p;
use core::ffi::c_int;
use core::ptr;
use sift_abi::{PgExplainState, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg::{externs, mcxt, pg_try_call, server};
use sift_pg_base::pg_request;
sift_pg_base::pg_status! {
    fn sift_pg_plan_hybrid_b_chunk(p_0: *mut sift_abi::PgNode, p_1: *mut sift_abi::PgNode, p_2: *mut sift_abi::PgNode, u_0: *mut u64);
    fn sift_pg_plan_hybrid_b_chunk_pages(p_0: *mut sift_abi::PgNode, p_1: *mut sift_abi::PgNode, p_2: *mut sift_abi::PgNode, u_0: *mut u64);
    fn sift_pg_plan_agg_star_fit_raw_push(p_0: *mut sift_abi::PgNode, p_1: *mut sift_abi::PgNode, p_2: *mut sift_abi::PgNode, p_3: *mut sift_abi::PgNode, i_1: i64, u_0: *mut u64);
    fn sift_pg_plan_agg_star_fit_push(p_0: *mut sift_abi::PgNode, p_1: *mut sift_abi::PgNode, p_2: *mut sift_abi::PgNode, i_1: i64, u_0: *mut u64);
    fn sift_pg_plan_expression_tree_walker(p_0: *mut sift_abi::PgNode, p_1: *mut sift_abi::PgNode, u_0: *mut u64);
    fn sift_pg_plan_query_tree_walker(p_0: *mut sift_abi::PgNode, p_1: *mut sift_abi::PgNode, u_0: *mut u64);
}
pub(crate) trait Request {
    unsafe fn call(&mut self, err: *mut SiftErrBuf) -> SiftStatus;
    fn execute(&mut self) -> Result<(), SiftError> {
        call_host(|err| unsafe { self.call(err) })
    }
    fn run(mut self) -> Result<Self, SiftError>
    where
        Self: Sized,
    {
        self.execute()?;
        Ok(self)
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
macro_rules! direct_request {
 ($name:ident { $($field:ident: $ty:ty),* } |$a:ident| $body:expr) => {
  #[derive(Default)]
  pub(crate) struct $name { $(pub(crate) $field:$ty,)* }
  impl Request for $name {
   unsafe fn call(&mut self, err: *mut SiftErrBuf) -> SiftStatus {
    match self.execute() {
     Ok(()) => SiftStatus::Ok,
     Err(e) => {
      // SAFETY: `err` is null or a live error buffer provided by the caller.
      unsafe { sift_pg_base::guard::write_error(err, &e) }
     }
    }
   }
   fn execute(&mut self) -> Result<(), SiftError> {
    let $a = self;
    // SAFETY: Caller supplies valid PG handles; closure holds no Drop values across PG longjmp.
    unsafe { pg_try_call(|| $body) }
   }
  }
 };
}
macro_rules! nothrow_request {
 ($name:ident { $($field:ident: $ty:ty),* } |$a:ident| $body:expr) => {
  #[derive(Default)]
  pub(crate) struct $name { $(pub(crate) $field:$ty,)* }
  impl Request for $name {
   unsafe fn call(&mut self, _err: *mut SiftErrBuf) -> SiftStatus {
    let $a = self;
    // SAFETY: Caller supplies valid PG handles; operation does not throw.
    unsafe { $body };
    SiftStatus::Ok
   }
   fn execute(&mut self) -> Result<(), SiftError> {
    let $a = self;
    // SAFETY: Caller supplies valid PG handles; operation does not throw.
    unsafe { $body };
    Ok(())
   }
  }
 };
}
pub(crate) fn hash_part(part: &mut [u64; 3], seed: u64) -> Result<(), SiftError> {
    part[0] = unsafe { externs::hash_bytes_extended(part.as_ptr().cast(), 16, seed) };
    Ok(())
}
pg_request!(AggAggPrice, sift_pg_plan_agg_agg_price, in arg0: *mut sift_abi::PgNode, out arg1: *mut sift_abi::PgNode, in value0: u64);
direct_request!(AggCompileOn { arg0: *mut sift_abi::PgNode, arg1: *mut sift_abi::PgNode, arg2: *mut sift_abi::PgNode, value0: u64 } |a| { a.value0 = u64::from(crate::plan::rewrites::plan::sift_agg_compile_on(a.arg0.cast(), a.arg1.cast(), a.arg2.cast())); });
pg_request!(AggDocChain, sift_pg_plan_agg_doc_chain, in arg0: *mut sift_abi::PgNode, in arg1: *mut sift_abi::PgNode, out arg2: *mut sift_abi::PgNode, out number1: i64, out value0: u64);
direct_request!(AggDropUnusedLaterals { arg0: *mut sift_abi::PgNode } |a| { crate::plan::cte::exports::sift_agg_drop_unused_laterals(a.arg0); });
pg_request!(AggExplainHeapChecks, sift_pg_plan_agg_explain_heap_checks, in arg0: *mut PgExplainState, in arg1: *mut sift_abi::PgNode, in value0: u64, in value1: u64);
direct_request!(AggFuseGatesFit { arg0: *mut sift_abi::PgNode, value0: u64 } |a| { a.value0 = u64::from(crate::plan::pb::exports::join::sift_agg_fuse_gates_fit(a.arg0.cast())); });
direct_request!(AggGroupExprsOf { arg0: *mut sift_abi::PgNode, value0: u64 } |a| { a.value0 = u64_p(crate::plan::pb::exports::sift_agg_group_exprs_of((*(a.arg0 as *const crate::plan::abi::rewrite::CAggPlan)).root.cast())); });
direct_request!(AggNormalizeOrMembership { arg0: *mut sift_abi::PgNode } |a| { crate::plan::tail::key_push::sift_agg_normalize_or_membership(a.arg0.cast()); });
pg_request!(AggNumericNan, sift_pg_plan_agg_numeric_nan, in arg0: *mut sift_abi::PgNode, out arg1: *mut sift_abi::PgNode, out arg2: *mut sift_abi::PgNode, in value0: u64, in value1: u64, out value2: u64);
pg_request!(AggPartPruneStartShare, sift_pg_plan_agg_part_prune_start_share, in arg0: *mut sift_abi::PgNode, in number1: i64, out value0: u64);
direct_request!(AggPlainGroupingSets { arg0: *mut sift_abi::PgNode } |a| { crate::plan::cte::exports::sift_agg_plain_grouping_sets(a.arg0); });
direct_request!(AggPlanIndex { arg0: *mut sift_abi::PgNode, arg1: *mut sift_abi::PgNode } |a| { crate::plan::cte::exports::sift_agg_plan_index(a.arg0, a.arg1); });
direct_request!(AggPlanShape { arg0: *mut sift_abi::PgNode, arg1: *mut sift_abi::PgNode, arg2: *mut sift_abi::PgNode, value0: u64 } |a| { a.value0 = u64::from(crate::plan::pb::exports::sift_agg_plan_shape(a.arg0, a.arg1, a.arg2)); });
direct_request!(AggPlanTable { arg0: *mut sift_abi::PgNode, value0: u64 } |a| { let relid = (*(a.arg0 as *const crate::plan::abi::rewrite::CAggPlan)).relid; a.value0 = u64::from(crate::plan::cte::exports::sift_agg_plan_table(a.arg0, relid)); });
direct_request!(AggPruneGroupingSets { arg0: *mut sift_abi::PgNode, value0: u64 } |a| { a.value0 = u64::from(crate::plan::cte::exports::sift_agg_prune_grouping_sets(a.arg0)); });
pg_request!(AggRowsSourceScanPrice, sift_pg_plan_agg_rows_source_scan_price, in arg0: *mut sift_abi::PgNode, out value0: u64, out value1: u64, in value2: u64);
pg_request!(AggScopeAddDimFilter, sift_pg_plan_agg_scope_add_dim_filter, in arg0: *mut sift_abi::PgNode, in arg1: *mut sift_abi::PgNode, in number1: i64, out value0: u64, in value1: u64, in value2: u64, in value3: u64);
pg_request!(AggScopePlanRouteShare, sift_pg_plan_agg_scope_plan_route_share, in arg0: *mut sift_abi::PgNode, out value0: u64);
pg_request!(AggScopeRuntimeStableExpr, sift_pg_plan_agg_scope_runtime_stable_expr, in arg0: *mut sift_abi::PgNode, in arg1: *mut sift_abi::PgNode, out number1: i64, in value0: u64, out value1: u64);
pg_request!(AggScopeScalarDim, sift_pg_plan_agg_scope_scalar_dim, in arg0: *mut sift_abi::PgNode, in arg1: *mut sift_abi::PgNode, out number1: i64, out value0: u64);
pg_request!(AggSourceOpen, sift_pg_plan_agg_source_open, in arg0: *mut sift_abi::PgNode, in arg1: *mut sift_abi::PgNode, in arg2: *mut sift_abi::PgNode, in arg3: *mut sift_abi::PgNode, in arg4: *mut sift_abi::PgNode, out arg5: *mut sift_abi::PgNode, out arg6: *mut sift_abi::PgNode, out value0: u64);
pg_request!(AggSpecOfSource, sift_pg_plan_agg_spec_of_source, in arg0: *mut sift_abi::PgNode, in arg1: *mut sift_abi::PgNode, in arg2: *mut sift_abi::PgNode, in number1: i64, in number2: i64, in value0: u64);
direct_request!(AggStageTarget { arg0: *mut sift_abi::PgNode, arg1: *mut sift_abi::PgNode } |a| { crate::plan::rewrites::path_build::sift_agg_stage_target(a.arg0.cast(), 5, a.arg1.cast()); });
pg_request!(AggTextCost, sift_pg_plan_agg_text_cost, in arg0: *mut sift_abi::PgNode, out value0: u64, out value1: u64);
pg_request!(AggTopAttnoOf, sift_pg_plan_agg_top_attno_of, in arg0: *mut sift_abi::PgNode, in arg1: *mut sift_abi::PgNode, out number1: i64);
pg_request!(AggTypeNative, sift_pg_plan_agg_type_native, out number1: i64, in value0: u64, out value1: u64, out value2: u64, out value3: u64);
pg_request!(AggUnnestArrayRte, sift_pg_plan_agg_unnest_array_rte, in arg0: *mut sift_abi::PgNode, in arg1: *mut sift_abi::PgNode, in arg2: *mut sift_abi::PgNode, out number1: i64, out value0: u64);
direct_request!(AggregatePaths { variant: i64, arg0: *mut sift_abi::PgNode, arg1: *mut sift_abi::PgNode, arg2: *mut sift_abi::PgNode, arg3: *mut sift_abi::PgNode } |a| match a.variant { 14 => crate::plan::join::plan::lookup::sift_agg_lookup_paths(a.arg0.cast(), a.arg1.cast(), a.arg2.cast(), ptr::null_mut(), a.arg3.cast()), 15 => crate::plan::rewrites::partition::sift_agg_partition_paths(a.arg0.cast(), a.arg1.cast(), a.arg2.cast(), ptr::null_mut(), a.arg3.cast()), 16 => crate::plan::rewrites::plan::sift_agg_scan_paths(a.arg0.cast(), a.arg1.cast(), a.arg2.cast(), ptr::null_mut(), a.arg3.cast()), _ => unreachable!() });
pg_request!(ArmMask, sift_pg_plan_arm_mask, in arg0: *mut sift_abi::PgNode, in arg1: *mut sift_abi::PgNode, in arg2: *mut sift_abi::PgNode, in arg3: *mut sift_abi::PgNode, in number1: i64, out value0: u64);
pg_request!(BarrierArriveAndWait, sift_pg_plan_barrier_arrive_and_wait, in arg0: *mut sift_abi::PgNode, in value0: u64);
pg_request!(BarrierAttach, sift_pg_plan_barrier_attach, in arg0: *mut sift_abi::PgNode, out number1: i64);
pg_request!(BarrierDetach, sift_pg_plan_barrier_detach, in arg0: *mut sift_abi::PgNode);
pg_request!(CheckStackDepth, sift_pg_plan_check_stack_depth, in arg0: *mut sift_abi::PgNode, in arg1: *mut sift_abi::PgNode, out value0: u64);
pg_request!(ConnIntegerType, sift_pg_plan_conn_integer_type, in value0: u64, in value1: u64, out value2: u64);
pg_request!(Consume, sift_pg_plan_consume, in arg0: *mut sift_abi::PgNode, in arg1: *mut sift_abi::PgNode, in arg2: *mut sift_abi::PgNode, in number1: i64, in value0: u64);
pg_request!(ContainVolatileFunctions, sift_pg_plan_contain_volatile_functions, in arg0: *mut sift_abi::PgNode, out value0: u64);
direct_request!(ContainVolatileFunctions233 { arg0: *mut sift_abi::PgNode, value0: u64 } |a| { a.value0 = u64::from(server::contain_volatile_functions(a.arg0)); });
direct_request!(CopyObject { arg0: *mut sift_abi::PgNode, value0: u64 } |a| { a.value0 = u64_p(server::copyObjectImpl(a.arg0)); });
pg_request!(CteDiscoverScans, sift_pg_plan_cte_discover_scans, in arg0: *mut sift_abi::PgNode, in arg1: *mut sift_abi::PgNode);
direct_request!(CteMarkJoinOrigins { arg0: *mut sift_abi::PgNode, value0: u64 } |a| { a.value0 = u64_p(crate::plan::cte::exports::sift_cte_mark_join_origins(a.arg0)); });
pg_request!(CtePlanCteAlternative, sift_pg_plan_cte_plan_cte_alternative, in arg0: *mut sift_abi::PgNode, in arg1: *mut sift_abi::handles::Query, in arg2: *mut sift_abi::PgNode, in arg3: *mut sift_abi::PgNode, in arg4: *mut sift_abi::PgNode, in arg5: *mut sift_abi::PgNode, in arg6: *mut sift_abi::PgNode, in arg8: *mut sift_abi::PgNode, in arg9: *mut sift_abi::PgNode, out value0: u64);
pg_request!(CtePlanDimensionAlternative, sift_pg_plan_cte_plan_dimension_alternative, in arg0: *mut sift_abi::PgNode, in arg1: *mut sift_abi::handles::Query, in arg2: *mut sift_abi::PgNode, in arg3: *mut sift_abi::PgNode, in arg4: *mut sift_abi::PgNode, in arg5: *mut sift_abi::PgNode, in arg7: *mut sift_abi::PgNode, in arg8: *mut sift_abi::PgNode, out value0: u64);
pg_request!(CtePlanLateralShareAlternative, sift_pg_plan_cte_plan_lateral_share_alternative, in arg0: *mut sift_abi::PgNode, in arg1: *mut sift_abi::handles::Query, in arg2: *mut sift_abi::PgNode, in arg3: *mut sift_abi::PgNode, in arg4: *mut sift_abi::PgNode, in arg5: *mut sift_abi::PgNode, in arg6: *mut sift_abi::PgNode, in arg7: *mut sift_abi::PgNode, in arg9: *mut sift_abi::PgNode, out value0: u64);
pg_request!(CtePlanPlainIn, sift_pg_plan_cte_plan_plain_in, in arg0: *mut sift_abi::PgNode, in arg1: *mut sift_abi::handles::Query, in arg2: *mut sift_abi::PgNode, in arg3: *mut sift_abi::PgNode, in arg4: *mut sift_abi::PgNode, in arg6: *mut sift_abi::PgNode, out value0: u64, in value1: u64);
pg_request!(CtePlanQuery, sift_pg_plan_cte_plan_root, in arg0: *mut sift_abi::PgNode, in arg1: *mut sift_abi::handles::Query, out value0: u64);
pg_request!(CtePlanUnionBucketsAlternative, sift_pg_plan_cte_plan_union_buckets_alternative, in arg0: *mut sift_abi::PgNode, in arg1: *mut sift_abi::handles::Query, in arg3: *mut sift_abi::PgNode, out value0: u64);
direct_request!(CteRestoreJoinOrigins { arg0: *mut sift_abi::PgNode, arg1: *mut sift_abi::PgNode } |a| { crate::plan::cte::exports::sift_cte_restore_join_origins(a.arg0, a.arg1); });
pg_request!(CteScanMemoTable, sift_pg_plan_cte_scan_memo_table, out value0: u64);
pg_request!(DateToTs, sift_pg_plan_date_to_ts, in number0: i64, out number1: i64, out number2: i64, out value0: u64);
pg_request!(DatumGetCstring, sift_pg_plan_datum_get_cstring, out value0: u64);
pg_request!(DatumGetFloat8, sift_pg_plan_datum_get_float8, out value0: u64, out value1: u64);
pg_request!(DatumGetIntervalP, sift_pg_plan_datum_get_interval_p, out number1: i64, out number2: i64, out number3: i64, in value0: u64, out value1: u64);
pg_request!(DatumGetTimestamp, sift_pg_plan_datum_get_timestamp, out number0: i64, out number1: i64, in number2: i64, in number3: i64, in value0: u64, in value1: u64, in value2: u64, in value3: u64);
pg_request!(DatumGetUuidp, sift_pg_plan_datum_get_uuidp, out arg1: *mut sift_abi::PgNode, in value0: u64);
direct_request!(
    DatumIsEqual {
        number1: i64,
        value0: u64,
        value1: u64,
        value2: u64
    } | a
        | {
            a.value0 = u64::from(externs::datumIsEqual(
                a.value0 as usize,
                a.value1 as usize,
                a.value2 != 0,
                a.number1 as i16 as c_int,
            ));
        }
);
pg_request!(DeparseExpression, sift_pg_plan_deparse_expression, in arg0: *mut sift_abi::PgNode, in arg1: *mut PgExplainState, in arg2: *mut sift_abi::handles::PlanState, in arg4: *mut sift_abi::PgNode, out value0: u64);
pg_request!(DirectFunctionCall1, sift_pg_plan_direct_function_call1, in arg0: *mut sift_abi::PgNode, in arg1: *mut sift_abi::PgNode, in value0: u64);
pg_request!(DistinctNumericWire, sift_pg_plan_distinct_numeric_wire, out arg1: *mut sift_abi::PgNode, in value0: u64, out value1: u64);
direct_request!(Equal { arg0: *mut sift_abi::PgNode, arg1: *mut sift_abi::PgNode, value0: u64 } |a| { a.value0 = u64::from(server::equal(a.arg0, a.arg1)); });
direct_request!(ExplainPropertyInteger { arg0: *mut sift_abi::PgNode, arg2: *mut PgExplainState, number1: i64 } |a| { server::ExplainPropertyInteger(a.arg0.cast(), ptr::null(), a.number1, a.arg2); });
direct_request!(ExplainPropertyText { arg0: *mut sift_abi::PgNode, arg1: *mut sift_abi::PgNode, arg2: *mut PgExplainState } |a| { server::ExplainPropertyText(a.arg0.cast(), a.arg1.cast(), a.arg2); });
direct_request!(ExplainPropertyUinteger { arg0: *mut sift_abi::PgNode, arg2: *mut PgExplainState, value0: u64 } |a| { server::ExplainPropertyUInteger(a.arg0.cast(), ptr::null(), a.value0, a.arg2); });
direct_request!(ExprType { arg0: *mut sift_abi::PgNode, value0: u64 } |a| { a.value0 = u64::from(server::exprType(a.arg0)); });
pg_request!(ExpressionTreeMutator, sift_pg_plan_expression_tree_mutator, in arg0: *mut sift_abi::PgNode, in arg2: *mut sift_abi::PgNode, out value0: u64);
pg_request!(ExpressionTreeWalker231, sift_pg_plan_expression_tree_walker_23_1, in arg0: *mut sift_abi::PgNode, in arg1: *mut sift_abi::PgNode, out value0: u64);
request!(FitPush { variant: i64, arg0: *mut sift_abi::PgNode, arg1: *mut sift_abi::PgNode, arg2: *mut sift_abi::PgNode, arg3: *mut sift_abi::PgNode, number1: i64, value0: u64 } |a, err| match a.variant { 4 => sift_pg_plan_agg_star_fit_raw_push(a.arg0, a.arg1, a.arg2, a.arg3, a.number1, &raw mut a.value0, err), 5 => sift_pg_plan_agg_star_fit_push(a.arg0, a.arg1, a.arg2, a.number1, &raw mut a.value0, err), _ => unreachable!() });
direct_request!(
    FuncVolatile { value0: u64 } | a | {
        let oid = a.value0 as u32;
        a.value0 = u64::from(
            crate::plan::host::scope::run::func_volatile(oid) == b'i' as core::ffi::c_char
                && externs::func_strict(oid),
        );
    }
);
direct_request!(
    GetCommutator { value0: u64 } | a | {
        a.value0 = u64::from(server::get_commutator(a.value0 as u32));
    }
);
direct_request!(GetElementType { arg0: *mut sift_abi::PgNode, value0: u64 } |a| { a.value0 = u64::from(externs::get_element_type(server::exprType(a.arg0))); });
pg_request!(GetElementType253, sift_pg_plan_get_element_type_25_3, in arg0: *mut sift_abi::PgNode, out arg1: *mut sift_abi::PgNode, out arg2: *mut sift_abi::PgNode, out number1: i64, out number2: i64, out value0: u64, out value1: u64);
pg_request!(GetNegator, sift_pg_plan_get_negator, out value0: u64);
direct_request!(
    GetOpOpfamilyStrategy {
        value0: u64,
        value1: u64
    } | a
        | {
            a.value0 = i64::from(externs::get_op_opfamily_strategy(
                a.value0 as u32,
                a.value1 as u32,
            )) as u64;
        }
);
direct_request!(
    GetOpcode { value0: u64 } | a | {
        a.value0 = u64::from(sift_pg_agg_exec::abi::pg_sys::get_opcode(a.value0 as u32));
    }
);
pg_request!(GetTleByResno, sift_pg_plan_get_tle_by_resno, in arg0: *mut sift_abi::PgNode, in number1: i64, out value0: u64);
direct_request!(GjBitsClose { arg0: *mut sift_abi::PgNode } |a| { crate::ile::util::sift_gj_bits_close(a.arg0); });
direct_request!(GjBitsGet { arg0: *mut sift_abi::PgNode, value0: u64 } |a| { a.value0 = u64::from(crate::ile::util::sift_gj_bits_get(a.arg0, a.value0)); });
direct_request!(GjBitsOpen { arg0: *mut sift_abi::PgNode, value0: u64 } |a| { a.value0 = u64_p(crate::ile::util::sift_gj_bits_open(a.arg0)); });
direct_request!(GjBitsSet { arg0: *mut sift_abi::PgNode, value0: u64 } |a| { crate::ile::util::sift_gj_bits_set(a.arg0, a.value0); });
nothrow_request!(HashDestroy { arg0: *mut sift_abi::PgNode } |a| { externs::hash_destroy(a.arg0.cast()); });
pg_request!(HybridBEmit, sift_pg_plan_hybrid_b_emit, in arg0: *mut sift_abi::PgNode, in arg1: *mut sift_abi::PgNode, in arg2: *mut sift_abi::PgNode);
request!(HybridChunk { variant: i64, arg0: *mut sift_abi::PgNode, arg1: *mut sift_abi::PgNode, arg2: *mut sift_abi::PgNode, value0: u64 } |a, err| match a.variant { 0 => sift_pg_plan_hybrid_b_chunk(a.arg0, a.arg1, a.arg2, &raw mut a.value0, err), 1 => sift_pg_plan_hybrid_b_chunk_pages(a.arg0, a.arg1, a.arg2, &raw mut a.value0, err), _ => unreachable!() });
nothrow_request!(IndexClose { arg0: *mut sift_abi::PgNode } |a| { externs::index_close(a.arg0.cast(), 0); });
direct_request!(
    IndexOpen { value0: u64 } | a | {
        a.value0 = u64_p(server::index_open(
            a.value0 as u32,
            sift_pg_base::abi::consts::ACCESS_SHARE_LOCK,
        ));
    }
);
pg_request!(IntKey, sift_pg_plan_int_key, out number1: i64, in value0: u64, in value1: u64);
pg_request!(IntKey97, sift_pg_plan_int_key_9_7, in arg0: *mut sift_abi::PgNode, out number1: i64, out number2: i64, in value0: u64, in value1: u64, out value2: u64);
pg_request!(JsonBuildObjectSwap, sift_pg_plan_json_build_object_swap, in arg0: *mut sift_abi::PgNode);
direct_request!(KeystoreClose { arg0: *mut sift_abi::PgNode } |a| { sift_pg_col::ks_catalog::sift_keystore_close(a.arg0.cast()); });
direct_request!(KeystoreEnsureAll { arg0: *mut sift_abi::PgNode, arg1: *mut sift_abi::PgNode } |a| { sift_pg_col::ks_catalog::sift_keystore_ensure_all(a.arg0.cast(), a.arg1.cast()); });
pg_request!(KeystoreFind, sift_pg_plan_keystore_find, in arg0: *mut sift_abi::PgNode, out arg1: *mut sift_abi::PgNode, out arg2: *mut sift_abi::PgNode, in number1: i64, out value0: u64, out value1: u64, out value2: u64, in value3: u64);
direct_request!(KeystoreFindCode { arg0: *mut sift_abi::PgNode, arg1: *mut sift_abi::PgNode, value0: u64 } |a| { a.value0 = sift_pg_col::ks_catalog::sift_keystore_find_code(a.arg0.cast(), a.arg1.cast(), a.value0 as u32) as u64; });
direct_request!(KeystoreIntern { arg0: *mut sift_abi::PgNode, arg1: *mut sift_abi::PgNode, arg2: *mut sift_abi::PgNode, arg3: *mut sift_abi::PgNode } |a| { let _ = sift_pg_col::ks_catalog::sift_keystore_intern(a.arg0.cast(), a.arg1.cast(), a.arg2.cast(), a.arg3.cast()); });
direct_request!(KeystoreNeed { arg0: *mut sift_abi::PgNode, arg1: *mut sift_abi::PgNode, number1: i64, value0: u64 } |a| { a.value0 = u64_p(sift_pg_col::ks_catalog::sift_keystore_need(a.arg0.cast(), a.arg1.cast(), a.number1 as i16)); });
direct_request!(
    KeystoreOpen {
        number1: i64,
        value0: u64
    } | a
        | {
            a.value0 = u64_p(sift_pg_col::ks_catalog::sift_keystore_open(
                a.value0 as u32,
                a.number1 as c_int,
            ));
        }
);
direct_request!(KeystoreRefresh { arg0: *mut sift_abi::PgNode } |a| { sift_pg_col::ks_catalog::sift_keystore_refresh(a.arg0.cast()); });
direct_request!(KeystoreString { arg0: *mut sift_abi::PgNode, arg1: *mut sift_abi::PgNode, value0: u64, value1: u64 } |a| { let mut len = 0u32; a.arg1 = sift_pg_col::ks_catalog::sift_keystore_string(a.arg0.cast(), a.value0 as u32, &raw mut len).cast_mut().cast(); a.value1 = u64::from(len); });
direct_request!(Lappend { arg0: *mut sift_abi::PgNode, arg1: *mut sift_abi::PgNode, value0: u64 } |a| { a.value0 = u64_p(server::lappend(a.arg0.cast(), sift_pg_agg_exec::abi::pg_sys::makeString(sift_pg_agg_exec::abi::pg_sys::pstrdup(a.arg1.cast())).cast())); });
direct_request!(Lappend2313 { arg0: *mut sift_abi::PgNode, arg1: *mut sift_abi::PgNode, arg2: *mut sift_abi::PgNode } |a| { a.arg2 = server::lappend(a.arg2.cast(), server::get_sortgroupclause_expr(a.arg0.cast(), a.arg1.cast()).cast()).cast(); });
pg_request!(Limit, sift_pg_plan_limit, out value0: u64);
nothrow_request!(ListFree { arg0: *mut sift_abi::PgNode } |a| { externs::list_free(a.arg0.cast()); });
nothrow_request!(ListFreeDeep { arg0: *mut sift_abi::PgNode } |a| { externs::list_free_deep(a.arg0.cast()); });
direct_request!(ListMake1 { arg0: *mut sift_abi::PgNode, value0: u64 } |a| { a.value0 = u64_p(server::lappend(ptr::null_mut(), sift_pg_agg_exec::abi::pg_sys::makeString(sift_pg_agg_exec::abi::pg_sys::pstrdup(a.arg0.cast())).cast())); });
pg_request!(ListMake5, sift_pg_plan_list_make5, out arg0: *mut sift_abi::PgNode, in number1: i64, in number2: i64, in number3: i64, in value0: u64);
pg_request!(LookupTypeCache, sift_pg_plan_lookup_type_cache, out value0: u64);
direct_request!(
    LookupTypeCache66 { value0: u64 } | a | {
        a.value0 = u64_p(externs::lookup_type_cache(
            a.value0 as u32,
            crate::plan::abi::rewrite::TYPECACHE_RANGE_INFO,
        ));
    }
);
pg_request!(MakeNode, sift_pg_plan_make_node, in arg0: *mut sift_abi::PgNode, out arg1: *mut sift_abi::PgNode);
pg_request!(MakeVar, sift_pg_plan_make_var, in number1: i64, out value0: u64, in value1: u64);
pg_request!(MayUnion, sift_pg_plan_may_union, in arg0: *mut sift_abi::PgNode, in arg1: *mut sift_abi::PgNode, out value0: u64);
direct_request!(MemAllocsetCreate { arg0: *mut sift_abi::PgNode, arg2: *mut sift_abi::PgNode, value0: u64 } |a| { a.value0 = u64_p(crate::hooks::sift_mem_allocset_create_export(a.arg0.cast(), a.arg2.cast())); });
pg_request!(MemoryContextAlloc, sift_pg_plan_memory_context_alloc, in arg0: *mut sift_abi::PgNode, in arg1: *mut sift_abi::PgNode, out number1: i64, in value0: u64, out value1: u64);
pg_request!(MemoryContextAllocZero, sift_pg_plan_memory_context_alloc_zero, in arg0: *mut sift_abi::PgNode, out arg1: *mut sift_abi::PgNode);
nothrow_request!(MemoryContextSwitchTo { arg0: *mut sift_abi::PgNode, value0: u64 } |a| { a.value0 = u64_p(mcxt::mcxt_switch(a.arg0.cast())); });
pg_request!(MemoryContextSwitchTo241, sift_pg_plan_memory_context_switch_to_24_1, in arg0: *mut sift_abi::handles::EState, in arg1: *mut sift_abi::PgNode, in arg2: *mut sift_abi::PgNode);
direct_request!(
    OidIsValid { value0: u64 } | a | {
        let oid = a.value0 as u32;
        a.value0 =
            u64::from(oid != 0 && sift_pg_agg_exec::two::ops::get_collation_isdeterministic(oid));
    }
);
pg_request!(PgDetoastDatum, sift_pg_plan_pg_detoast_datum, out arg1: *mut sift_abi::PgNode, in value0: u64, out value1: u64);
pg_request!(PgDetoastDatumPacked, sift_pg_plan_pg_detoast_datum_packed, out arg1: *mut sift_abi::PgNode, out arg2: *mut sift_abi::PgNode, in value0: u64, out value1: u64);
pg_request!(PrepareSortSupportFromOrderingOp, sift_pg_plan_prepare_sort_support_ordering, in value0: u64, in value1: u64, out value2: u64);
pg_request!(Psprintf, sift_pg_plan_psprintf, in arg0: *mut sift_abi::HostRel, in arg2: *mut core::ffi::c_char, out value0: u64);
pg_request!(RsOwn, sift_pg_plan_rs_own, in arg0: *mut sift_abi::PgNode, in arg1: *mut sift_abi::PgNode, in arg3: *mut sift_abi::PgNode, out value0: u64);
pg_request!(ScanKeyEntryInitialize, sift_pg_plan_scan_key_entry_initialize, in arg0: *mut sift_abi::PgNode, in number1: i64, in value0: u64, in value1: u64, in value2: u64);
pg_request!(ScopeRelation, sift_pg_plan_scope_relation, in arg0: *mut sift_abi::PgNode, in arg1: *mut sift_abi::PgNode, in arg2: *mut sift_abi::PgNode, out arg3: *mut sift_abi::PgNode, in number1: i64, out number2: i64, out number3: i64);
direct_request!(ScopeSpecs { arg0: *mut sift_abi::PgNode, value0: u64 } |a| { a.value0 = u64_p(crate::plan::pb::exports::sift_scope_specs(a.arg0)); });
pg_request!(ShmRegisterBeforeExit, sift_pg_plan_shm_register_before_exit);
pg_request!(SiftAsofNext, sift_pg_plan_sift_asof_next, in arg0: *mut sift_abi::PgNode, in arg1: *mut sift_abi::PgNode, in arg2: *mut sift_abi::PgNode, out value0: u64);
pg_request!(SiftAsofRetain, sift_pg_plan_sift_asof_retain, in arg0: *mut sift_abi::PgNode, in arg1: *mut sift_abi::PgNode, in value0: u64);
pg_request!(SiftDamageOtherData, sift_pg_plan_sift_damage_other_data, in arg0: *mut sift_abi::PgNode, in number1: i64, in value0: u64, in value1: u64, out value2: u64);
pg_request!(SiftJoinMatchFn, sift_pg_plan_sift_join_match_fn, in arg0: *mut sift_abi::PgNode, in arg1: *mut sift_abi::PgNode, in arg2: *mut sift_abi::PgNode, out value0: u64);
pg_request!(SiftJparBuildFn, sift_pg_plan_sift_jpar_build_fn, in arg0: *mut sift_abi::PgNode, in arg1: *mut sift_abi::PgNode, in value0: u64, out value1: u64);
pg_request!(SiftPlanCount, sift_pg_plan_sift_plan_count);
pg_request!(SiftStarUnmatchedFn, sift_pg_plan_sift_star_unmatched_fn, in arg0: *mut sift_abi::PgNode, in arg1: *mut sift_abi::PgNode, in arg2: *mut sift_abi::PgNode, in number1: i64);
pg_request!(SlotGetattr, sift_pg_plan_slot_getattr, in arg0: *mut sift_abi::PgNode, in number1: i64, out value0: u64, out value1: u64);
direct_request!(SpillCreate { arg0: *mut sift_abi::PgNode, value0: u64 } |a| { a.value0 = u64_p(sift_pg_agg_exec::abi::handles::sift_spill_create(a.arg0.cast(), a.value0 as u32)); });
direct_request!(SpillDrop { arg0: *mut sift_abi::PgNode, value0: u64 } |a| { sift_pg_agg_exec::abi::handles::sift_spill_drop(a.arg0.cast(), a.value0 as u32); });
direct_request!(SpillFree { arg0: *mut sift_abi::PgNode } |a| { sift_pg_agg_exec::abi::handles::sift_spill_free(a.arg0.cast()); });
pg_request!(SpillGet, sift_pg_plan_spill_get, in arg0: *mut sift_abi::PgNode, in arg1: *mut sift_abi::PgNode, in arg2: *mut sift_abi::PgNode, in arg3: *mut sift_abi::PgNode, in arg4: *mut sift_abi::PgNode, out value0: u64);
pg_request!(SpillPut, sift_pg_plan_spill_put, in arg0: *mut sift_abi::PgNode, in arg1: *mut sift_abi::PgNode, in value0: u64, in value1: u64, in value2: u64);
direct_request!(SpillRewind { arg0: *mut sift_abi::PgNode, value0: u64 } |a| { sift_pg_agg_exec::abi::handles::sift_spill_rewind(a.arg0.cast(), a.value0 as u32); });
direct_request!(StarLazyClose { arg0: *mut sift_abi::PgNode } |a| { crate::plan::star::lazy::exec::sift_star_lazy_close(a.arg0.cast()); });
direct_request!(StarLazyProbe { arg0: *mut sift_abi::PgNode, arg1: *mut sift_abi::PgNode, arg2: *mut sift_abi::PgNode, value0: u64 } |a| { a.value0 = u64::from(crate::plan::star::host::sift_star_lazy_probe(a.arg0.cast(), a.arg1.cast(), a.arg2.cast())); });
pg_request!(StripDisableCost, sift_pg_plan_strip_disable_cost, in arg0: *mut sift_abi::PgNode, out value0: u64);
nothrow_request!(TableClose { arg0: *mut sift_abi::PgNode } |a| { externs::table_close(a.arg0.cast(), 0); });
pg_request!(TextDatumGetCstring, sift_pg_plan_text_datum_get_cstring, out value0: u64);
pg_request!(TextDatumGetCstring70, sift_pg_plan_text_datum_get_cstring_7_0, out arg0: *mut sift_abi::PgNode, in value0: u64);
request!(TreeWalk { variant: i64, arg0: *mut sift_abi::PgNode, arg1: *mut sift_abi::PgNode, value0: u64 } |a, err| match a.variant { 0 => sift_pg_plan_expression_tree_walker(a.arg0, a.arg1, &raw mut a.value0, err), 2 => sift_pg_plan_query_tree_walker(a.arg0, a.arg1, &raw mut a.value0, err), _ => unreachable!() });
direct_request!(
    WaitEventExtensionNew { value0: u64 } | a | {
        a.value0 = u64::from(externs::WaitEventExtensionNew(
            c"SiftJoinParBarrier".as_ptr(),
        ));
    }
);
pg_request!(XtimeBound, sift_pg_plan_xtime_bound, out number1: i64, out number2: i64, out number3: i64, in value0: u64, in value1: u64, in value2: u64);
