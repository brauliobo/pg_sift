use super::{Datum, ExprContext, List, Node, Oid, ParamListInfo, ParseState, PlannerInfo, ResourceOwner};
use core::ffi::{c_char, c_int, c_void};

unsafe extern "C-unwind" {
    pub fn expand_planner_arrays(root: *mut PlannerInfo, add_size: c_int);
    pub fn get_sort_group_operators(
        argtype: Oid,
        needlt: bool,
        needeq: bool,
        needgt: bool,
        lt_op: *mut Oid,
        eq_op: *mut Oid,
        gt_op: *mut Oid,
        ishashable: *mut bool,
    );
    pub fn ExecSetParamPlan(node: *mut c_void, econtext: *mut ExprContext);
    pub fn pg_parse_query(query_string: *const c_char) -> *mut List;
    pub fn FetchPreparedStatement(stmt_name: *const c_char, throwError: bool) -> *mut crate::PreparedStatement;
    pub fn makeParamList(numParams: c_int) -> ParamListInfo;
    pub fn transformExpr(pstate: *mut ParseState, expr: *mut Node, exprKind: c_int) -> *mut Node;
    pub fn coerce_to_target_type(
        pstate: *mut ParseState,
        expr: *mut Node,
        exprtype: Oid,
        targettype: Oid,
        targettypmod: i32,
        ccontext: c_int,
        cformat: c_int,
        location: c_int,
    ) -> *mut Node;
    pub fn assign_expr_collations(pstate: *mut ParseState, expr: *mut Node);
    pub fn GetCachedPlan(
        plansource: *mut crate::CachedPlanSource,
        boundParams: ParamListInfo,
        owner: ResourceOwner,
        queryEnv: *mut c_void,
    ) -> *mut crate::CachedPlan;
    pub fn ReleaseCachedPlan(plan: *mut crate::CachedPlan, owner: ResourceOwner);
    pub fn parser_errposition(pstate: *mut ParseState, location: c_int) -> c_int;
    pub fn exprLocation(expr: *const Node) -> c_int;
    pub fn RelationCacheInvalidateEntry(relationId: Oid);
    pub fn jsonb_eq(fcinfo: *mut super::FunctionCallInfoBaseData) -> Datum;
    pub fn make_parsestate(parentParseState: *mut ParseState) -> *mut ParseState;
    pub fn errstart_cold(elevel: c_int, domain: *const c_char) -> bool;
}
