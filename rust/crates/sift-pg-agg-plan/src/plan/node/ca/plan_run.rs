use super::*;
use sift_abi::handles::{
    AggGen, AggGenAgg, AggSet, SiftAggFirstKeys, SiftAggFuseCohort, SiftAggGroup, SiftAggScanArm, SiftAggSpec,
    SiftAggStarRun, SiftAggState, SiftBlockSort, SiftVec,
};
use sift_pg_sys::pg::{
    Const, CustomPath, Expr, ExprState, GatherPath, Integer, ParallelContext, Path, PathTarget, Plan, PlanState, Query,
    RangeTblEntry, RowExpr, ScanState, SortGroupClause, String, SubscriptingRef, TargetEntry,
};
sift_pg_base::pg_extern! {
    pub(super) fn sift_ca_paths(arg0: *mut *mut sift_abi::HostPlannerInfo, arg1: *mut *mut Query, arg2: *mut *mut Path, arg3: *mut *mut sift_abi::PgNode, arg4: *mut *mut sift_abi::HostRelOptInfo, arg5: *mut *mut Path, arg6: *mut *mut sift_abi::PgNode, arg7: *mut *mut sift_abi::PgNode, index0: *mut i32) -> SiftStatus;
    pub(super) fn sift_ca_sortref(flag0: *mut bool, index0: *mut i32, index1: *mut i32, oid0: *mut u32, oid1: *mut u32, oid2: *mut u32, oid3: *mut u32, oid4: *mut u32, input_p0: *mut PathTarget, input_p1: *mut SortGroupClause, input_p2: *mut Integer, input_s0: i32) -> SiftStatus;
    pub(super) fn sift_ca_slot(arg0: *mut *mut sift_abi::PgNode, arg1: *mut *mut sift_abi::PgNode, arg2: *mut *mut sift_abi::PgNode, arg3: *mut *mut sift_abi::PgNode, arg4: *mut *mut sift_abi::HostMemCtx, arg5: *mut *mut sift_abi::PgTupleDesc, arg6: *mut *mut sift_abi::HostMemCtx, input_p1: *mut sift_abi::PgExecutorState, input_p2: *mut sift_abi::HostSlot, input_p3: *mut sift_abi::PgExprContext) -> SiftStatus;
    pub(super) fn sift_ca_state(flag0: *mut bool, arg0: *mut *mut SiftAggState, arg1: *mut *mut Plan, arg2: *mut *mut sift_abi::PgExecutorState, arg3: *mut *mut sift_abi::HostSlot, arg4: *mut *mut sift_abi::PgExprContext, arg5: *mut *mut sift_abi::PgList, arg6: *mut *mut ExprState) -> SiftStatus;
    pub(super) fn sift_ca_explain_info(flag0: *mut bool, flag1: *mut bool, flag2: *mut bool, flag3: *mut bool, arg0: *mut *mut SiftAggState, arg1: *mut *mut SiftAggSpec, index0: *mut i32, index1: *mut i32) -> SiftStatus;
    pub(super) fn sift_ca_explain_only(flag0: bool, arg0: *mut SiftAggState, arg1: *mut sift_abi::PgExecutorState, index1: i32, value0: u64, value1: u64, oid1: u32) -> SiftStatus;
    pub(super) fn sift_ca_clear(arg0: *mut SiftAggState) -> SiftStatus;
}
sift_pg_base::pg_status! {
    pub(super) fn sift_ca_weighted(values: *const u64, nulls: *const bool, num0: i64, arg0: *mut AggGenAgg, oid1: u32);
    pub(super) fn sift_ca_keep(arg0: *mut AggGen, arg1: *mut AggGenAgg, arg2: *mut sift_abi::acc::Acc, value0: u64);
    pub(super) fn sift_ca_each(arg0: *mut AggGenAgg, arg1: *mut sift_abi::PgNode);
    pub(super) fn sift_ca_ownership(flag0: *mut bool, flag1: *mut bool, arg0: *mut sift_abi::HostPlannerInfo, index0: i32, input_s0: i32);
    pub(super) fn sift_ca_path_target(flag0: *mut bool, flag1: *mut bool, cost0: *mut f64, cost1: *mut f64, num0: *mut i64, arg0: *mut *mut Path, arg1: *mut *mut PathTarget, arg2: *mut *mut sift_abi::PgList, index0: *mut i32, index1: *mut i32, input_p3: *mut sift_abi::PgNode, input_p4: *mut sift_abi::PgNode);
    pub(super) fn sift_ca_first_path(flag0: bool, flag1: bool, cost0: f64, cost1: f64, arg0: *mut sift_abi::HostPlannerInfo, arg1: *mut sift_abi::HostRelOptInfo, arg2: *mut Path, arg3: *mut *mut CustomPath, arg4: *mut sift_abi::PgNode, index1: i32);
    pub(super) fn sift_ca_first_plan(arg0: *mut CustomPath, arg1: *mut sift_abi::PgList, arg2: *mut sift_abi::PgList, arg3: *mut *mut Plan);
    pub(super) fn sift_ca_gather(flag0: bool, cost0: *mut f64, arg0: *mut sift_abi::HostPlannerInfo, arg1: *mut sift_abi::HostRelOptInfo, arg2: *mut Path, arg3: *mut *mut GatherPath);
    pub(super) fn sift_ca_scan(flag0: bool, arg0: *mut ScanState, arg1: *mut *mut sift_abi::HostSlot, index0: i32);
    pub(super) fn sift_ca_rescan(flag0: *mut bool, num0: i64, arg0: *mut sift_abi::PgCustomScanState, arg1: *mut sift_abi::PgTupleDesc, arg2: *mut SiftAggFirstKeys, arg3: *mut *mut SiftBlockSort, index0: i32, value0: u64);
    pub(super) fn sift_ca_limit(arg0: *mut Query, value0: *mut u64);
    pub(super) fn sift_ca_window_clause(flag0: bool, flag1: bool, arg0: *mut Query, arg1: *mut TargetEntry, arg2: *mut *mut sift_abi::PgNode, oid1: u32, oid2: *mut u32, oid3: u32);
    pub(super) fn sift_ca_unique(flag0: *mut bool, arg1: *mut sift_pg_base::abi::CSiftAggKey, index0: i32, oid1: u32);
    pub(super) fn sift_ca_int_const(arg1: *mut *mut Const, index0: i32);
    pub(super) fn sift_ca_subquery(flag0: bool, arg0: *mut Query, arg1: *mut RangeTblEntry, arg2: *mut Query, arg3: *mut sift_abi::PgList);
    pub(super) fn sift_ca_distinct(arg0: *mut Query, arg1: *mut sift_abi::PgList, index0: i32);
    pub(super) fn sift_ca_row(arg1: *mut sift_abi::PgList, arg2: *mut *mut RowExpr);
    pub(super) fn sift_ca_subscript(arg1: *mut Expr, arg2: *mut *mut SubscriptingRef, index1: i32, oid1: u32, oid2: u32, oid3: u32);
    pub(super) fn sift_ca_entry(flag0: bool, flag1: bool, flag2: bool, arg1: *mut TargetEntry, arg2: *mut Expr, arg3: *mut *mut sift_abi::PgNode, arg4: *mut core::ffi::c_char, arg5: *mut *mut TargetEntry, index1: i32, index2: i32, index3: i32, oid1: u32, oid2: u32, oid3: u32);
    pub(super) fn sift_ca_build_group_subquery(arg0: *mut Query, arg1: *mut sift_abi::PgList, arg2: *mut Expr, arg3: *mut sift_abi::PgList, arg4: *mut *mut Query);
    pub(super) fn sift_ca_build_unnest_projection(s: *mut Query, flag0: bool, arg1: *mut sift_abi::PgList, arg2: *mut Expr, arg3: *mut sift_abi::PgList, arg4: *mut sift_abi::PgNode, arg5: *mut *mut Query, index1: i32);
    pub(super) fn sift_ca_group_target(flag0: bool, flag1: bool, flag2: bool, arg0: *mut *mut Query, arg1: *mut *mut sift_abi::PgNode, arg2: *mut *mut SortGroupClause, arg3: *mut *mut sift_abi::PgNode, arg4: *mut *mut String, index1: i32, oid1: u32, input_b2: bool);
    pub(super) fn sift_ca_unwrap(arg1: *mut TargetEntry);
    pub(super) fn sift_ca_fold(arg0: *mut SiftAggGroup, arg1: *mut sift_abi::acc::Acc, arg2: *mut SiftVec, arg3: *mut u64, index0: i32, oid1: u32);
    pub(super) fn sift_ca_overflow(flag0: bool, flag1: *mut bool, flag2: bool, arg0: *mut SiftAggGroup, arg1: *mut AggSet, arg2: *mut sift_abi::PgNode);
    pub(super) fn sift_ca_shape(arg0: *mut SiftAggGroup, arg1: *mut AggSet);
    pub(super) fn sift_ca_init(arg0: *mut SiftAggState, arg1: *mut sift_abi::PgExecutorState, arg2: *mut *mut SiftAggSpec, arg3: *mut *mut ExprState, index0: i32, value0: u64, value1: u64, value2: u64);
    pub(super) fn sift_ca_source(flag0: bool, arg0: *mut SiftAggState, index0: i32, oid1: u32);
    pub(super) fn sift_ca_child(flag0: bool, arg1: *mut sift_abi::PgExecutorState, arg2: *mut Plan, arg3: *mut *mut PlanState, index0: i32);
    pub(super) fn sift_ca_runtime(flag0: bool, flag1: bool, flag2: *mut bool, flag3: bool, arg0: *mut SiftAggState, arg1: *mut sift_abi::PgExecutorState, index0: i32);
    pub(super) fn sift_ca_scan_rows(arg0: *mut SiftAggState, arg1: *mut sift_abi::PgExecutorState, arg2: *mut SiftAggStarRun, index0: i32);
    pub(super) fn sift_ca_scan_arms(arg0: *mut SiftAggState, arg1: *mut sift_abi::PgExecutorState, arg2: *mut SiftAggFuseCohort, arg3: *mut SiftAggScanArm, index0: i32);
    pub(super) fn sift_ca_fetch(flag0: bool, arg0: *mut SiftAggState, index0: i32);
    pub(super) fn sift_ca_close(arg0: *mut SiftAggState, index0: i32);
    pub(super) fn sift_ca_unnest(arg0: *mut SiftAggState, arg1: *mut sift_abi::PgExecutorState, arg2: *mut SiftAggFuseCohort, arg3: *mut SiftAggScanArm, arg4: *mut bool, index0: i32);
    pub(super) fn sift_ca_exact(flag0: *mut bool, arg0: *mut SiftAggState, arg1: *mut sift_abi::PgBitmapset, index0: i32);
    pub(super) fn sift_ca_enter(flag0: bool, arg0: *mut SiftAggState, arg1: *mut sift_abi::PgExecutorState);
    pub(super) fn sift_ca_route(flag0: bool, arg0: *mut SiftAggState, arg1: *mut sift_abi::PgExecutorState, index1: i32);
    pub(super) fn sift_ca_star(flag0: bool, arg0: *mut SiftAggState, arg1: *mut sift_abi::PgExecutorState, arg2: *mut PlanState);
    pub(super) fn sift_ca_batch(flag0: bool, arg0: *mut SiftAggState, arg1: *mut sift_abi::PgExecutorState);
    pub(super) fn sift_ca_allowed(flag0: *mut bool, arg0: *mut SiftAggState, oid1: *mut u32);
    pub(super) fn sift_ca_describe(arg0: *mut SiftAggState, arg1: *mut sift_abi::PgExecutorState);
    pub(super) fn sift_ca_retain(flag0: *mut bool, flag1: bool, arg0: *mut SiftAggState, arg1: *mut SiftAggFuseCohort, arg2: *mut sift_abi::PgBitmapset);
    pub(super) fn sift_ca_lead(arg0: *mut SiftAggState, arg1: *mut sift_abi::PgExecutorState, arg2: *mut *mut SiftAggFuseCohort);
    pub(super) fn sift_ca_bounds(num0: *mut i64, arg0: *mut SiftAggState, oid1: *mut u32);
    pub(super) fn sift_ca_rows(flag0: bool, flag1: bool, arg0: *mut SiftAggState);
    pub(super) fn sift_ca_row_batch(arg0: *mut SiftAggState, arg1: *mut sift_abi::PgExecutorState);
    pub(super) fn sift_ca_star_open(arg0: *mut SiftAggState, index1: *mut i32, oid1: u32);
    pub(super) fn sift_ca_bind_star(flag0: bool, arg0: *mut SiftAggState, arg1: *mut sift_abi::PgExecutorState);
    pub(super) fn sift_ca_finish(flag0: bool, arg0: *mut SiftAggState, arg1: *mut sift_abi::PgExecutorState);
    pub(super) fn sift_ca_topk(flag0: bool, arg0: *mut SiftAggState, arg1: *mut sift_abi::PgExecutorState);
    pub(super) fn sift_ca_estimate(arg0: *mut SiftAggState, arg1: *mut ParallelContext, value0: *mut u64);
    pub(super) fn sift_ca_next(flag0: *mut bool, flag1: bool, flag2: bool, arg0: *mut SiftAggState, arg1: *mut sift_abi::HostSlot);
    pub(super) fn sift_ca_order(flag0: *mut bool, flag1: bool, flag2: bool, arg0: *mut SiftAggState, arg1: *mut sift_abi::HostSlot);
    pub(super) fn sift_ca_fallback(arg0: *mut SiftAggState, arg2: *mut *mut sift_abi::HostSlot, arg3: *mut *mut sift_abi::HostSlot);
    pub(super) fn sift_ca_rescan_node(flag0: bool, flag1: bool, flag2: bool, arg0: *mut SiftAggState, arg1: *mut PlanState, arg2: *mut *mut sift_abi::HostSlot);
    pub(super) fn sift_ca_end(flag0: bool, flag1: bool, arg0: *mut SiftAggState);
    pub(super) fn sift_ca_fuse_params(flag0: *mut bool, arg0: *mut SiftAggState, arg1: *mut sift_abi::PgExecutorState);
}
