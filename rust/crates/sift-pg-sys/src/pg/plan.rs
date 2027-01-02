use super::{
    AggClauseCosts, AggStrategy, Bitmapset, Datum, ExprContext, Index, JoinCostWorkspace, JoinPathExtraData, JoinType,
    List, NestPath, Node, Oid, ParamListInfo, ParseState, Path, PlaceHolderInfo, PlaceHolderVar, PlannerInfo,
    RelOptInfo, ResourceOwner, SpecialJoinInfo, TargetEntry,
};
use core::ffi::{c_char, c_int, c_void};

unsafe extern "C-unwind" {
    pub static enable_material: bool;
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

    // Planner path/cost/join functions used by plan_path_pg/cte
    pub fn create_sort_path(
        root: *mut PlannerInfo,
        rel: *mut RelOptInfo,
        subpath: *mut Path,
        pathkeys: *mut List,
        limit_tuples: f64,
    ) -> *mut super::SortPath;
    pub fn create_incremental_sort_path(
        root: *mut PlannerInfo,
        rel: *mut RelOptInfo,
        subpath: *mut Path,
        pathkeys: *mut List,
        presorted_keys: c_int,
        limit_tuples: f64,
    ) -> *mut super::IncrementalSortPath;
    pub fn create_groupingsets_path(
        root: *mut PlannerInfo,
        rel: *mut RelOptInfo,
        subpath: *mut Path,
        havingQual: *mut List,
        aggstrategy: AggStrategy,
        rollups: *mut List,
        agg_costs: *const AggClauseCosts,
    ) -> *mut super::GroupingSetsPath;
    pub fn initial_cost_hashjoin(
        root: *mut PlannerInfo,
        workspace: *mut JoinCostWorkspace,
        jointype: JoinType,
        hashclauses: *mut List,
        outer_path: *mut Path,
        inner_path: *mut Path,
        extra: *mut JoinPathExtraData,
        parallel_hash: bool,
    );
    pub fn create_hashjoin_path(
        root: *mut PlannerInfo,
        joinrel: *mut RelOptInfo,
        jointype: JoinType,
        workspace: *mut JoinCostWorkspace,
        extra: *mut JoinPathExtraData,
        outer_path: *mut Path,
        inner_path: *mut Path,
        parallel_hash: bool,
        restrict_clauses: *mut List,
        required_outer: *mut Bitmapset,
        hashclauses: *mut List,
    ) -> *mut super::HashPath;
    pub fn have_relevant_joinclause(root: *mut PlannerInfo, rel1: *mut RelOptInfo, rel2: *mut RelOptInfo) -> bool;
    pub fn get_cheapest_parallel_safe_total_inner(paths: *mut List) -> *mut Path;
    pub fn compare_fractional_path_costs(path1: *mut Path, path2: *mut Path, fraction: f64) -> c_int;
    pub fn find_placeholder_info(root: *mut PlannerInfo, phv: *mut PlaceHolderVar) -> *mut PlaceHolderInfo;
    pub fn pathkeys_contained_in(keys1: *mut List, keys2: *mut List) -> bool;
    pub fn grouping_is_hashable(groupClause: *mut List) -> bool;
    pub fn assignSortGroupRef(tle: *mut TargetEntry, tlist: *mut List) -> Index;
    pub fn expand_grouping_sets(grouping_sets: *mut List, groupdistinct: bool, limit: c_int) -> *mut List;
    pub fn pathkeys_count_contained_in(keys1: *mut List, keys2: *mut List, n_common: *mut c_int) -> bool;
    pub fn build_join_rel(
        root: *mut PlannerInfo,
        joinrelids: *mut Bitmapset,
        outer_rel: *mut RelOptInfo,
        inner_rel: *mut RelOptInfo,
        sjinfo: *mut SpecialJoinInfo,
        pushed_down_joins: *mut List,
        restrictlist_ptr: *mut *mut List,
    ) -> *mut RelOptInfo;
    pub fn add_paths_to_joinrel(
        root: *mut PlannerInfo,
        joinrel: *mut RelOptInfo,
        outerrel: *mut RelOptInfo,
        innerrel: *mut RelOptInfo,
        jointype: JoinType,
        sjinfo: *mut SpecialJoinInfo,
        restrictlist: *mut List,
    );
    pub fn final_cost_nestloop(
        root: *mut PlannerInfo,
        path: *mut NestPath,
        workspace: *mut JoinCostWorkspace,
        extra: *mut JoinPathExtraData,
    );
    pub fn makeBoolean(b: bool) -> *mut super::Boolean;
}
