#![cfg(feature = "host-pg")]
use crate::abi::consts;
use crate::pg::NodeOpt;
use crate::plan::fields::write_fields;
use crate::plan::host::client::{fd_set, fd_set_batch, fd_set_ptr};
use crate::plan::host::fields::*;
use crate::plan::host::rewrite::throwing as ops;
use crate::plan::join::pg::u64_p;
use sift_pg_base::pg::borrow::{PgIntList, PgListRef, PgOidList, PgRef, PgRefOpt};
fn fields<const N: usize>(node: *mut sift_abi::PgNode, values: [(u16, u64); N]) {
    fd_set_batch(node, values);
}
pub(crate) fn query_quals(node: PgRef<'_, sys::Query>, value: u64) {
    if let Some(tree) = node.jointree() {
        write_fields!(tree, quals = crate::pg::node_ptr(value).cast());
    }
}
pub(crate) fn from_list(node: PgRef<'_, sys::Query>, value: *mut sift_abi::PgNode) {
    if let Some(tree) = node.jointree() {
        write_fields!(tree, fromlist = value.cast());
    }
}
pub(crate) fn replace_query(node: PgRef<'_, sys::Query>, value: *mut sift_abi::PgNode) {
    let node = node.as_ptr().cast::<sift_abi::PgNode>();
    let qsz = sift_pg_sys::pg_layout().size_query;
    unsafe { sift_pg_base::guard::copy_opt(value.cast::<u8>(), node.cast::<u8>(), qsz) };
}
use sift_pg_sys::pg as sys;
use sift_pg_sys::pg::{Node, RTEKind, RangeTblEntry};

type Entry<'a> = PgRef<'a, RangeTblEntry>;
type Nodes<'a> = PgListRef<'a, Node>;

pub(crate) fn group_exprs(entry: Entry<'_>, expressions: u64) {
    field(entry.as_ptr().cast(), FD_RANGETBLENTRY_GROUPEXPRS, expressions)
}
pub(crate) fn rte_kind(entry: Entry<'_>, kind: RTEKind) {
    write_fields!(entry, rtekind = kind);
}
pub(crate) fn join_type(entry: Entry<'_>, kind: u64) {
    write_fields!(entry, jointype = sys::JoinType(kind.min(3) as _));
}
pub(crate) fn alias_columns(entry: Entry<'_>, columns: Nodes<'_>) {
    if let Some(alias) = entry.eref() {
        write_fields!(alias, colnames = columns.as_ptr().cast());
    }
}
pub(crate) fn clear_alias_columns(entry: Entry<'_>) {
    if let Some(alias) = entry.alias() {
        write_fields!(alias, colnames = core::ptr::null_mut::<sift_pg_sys::List>().cast());
    }
}
pub(crate) fn join_alias_vars(entry: Entry<'_>, vars: Nodes<'_>, right: Option<PgIntList<'_>>) {
    write_fields!(entry, joinaliasvars = vars.as_ptr().cast());
    if let Some(right) = right {
        write_fields!(entry, joinrightcols = right.as_ptr().cast());
    }
}
pub(crate) fn sublink_type(node: u64, value: u64) {
    field(
        crate::pg::node_ptr(node),
        FD_SUBLINK_SUBLINKTYPE,
        match value {
            0 => 0,
            1 => 1,
            2 => 2,
            3 => 4,
            _ => u64::from(consts::ARRAY_SUBLINK),
        },
    )
}
pub(crate) fn materialization(node: PgRef<'_, sys::CommonTableExpr>, value: u64) {
    let mode = match value {
        1 | 2 => value as u32,
        _ => 0,
    };
    write_fields!(node, ctematerialized = sys::CTEMaterialize(mode));
}
pub(crate) fn agg_transition(node: PgRef<'_, sys::Aggref>, value: u64, extra: u64) {
    if value != u64::MAX {
        write_fields!(node, aggtranstype = value as _);
    }
    write_fields!(node, aggstar = extra != 0);
}
pub(crate) fn placeholder(node: PgRef<'_, sys::PlaceHolderVar>, nulling_rels: u64, value: u64) {
    write_fields!(node, phnullingrels = crate::pg::node_ptr(nulling_rels).cast());
    if value != 0 {
        write_fields!(node, phexpr = crate::pg::node_ptr(value).cast());
    }
}
pub(crate) fn operator_args(node: u64, value: *mut sift_abi::PgNode, extra: u64) {
    field(crate::pg::node_ptr(node), FD_OPEXPR_ARGS, u64_p(value));
    if extra != 0 {
        field(crate::pg::node_ptr(node), FD_OPEXPR_OPNO, extra);
    }
}
pub(crate) fn json_defaults(node: PgRef<'_, sys::JsonExpr>, value: u64, extra: *mut sift_abi::PgNode) {
    write_fields!(node, passing_values = crate::pg::node_ptr(value).cast());
    if !extra.is_null() {
        write_fields!(node, on_empty = extra.cast());
    }
}
pub(crate) fn param(node: PgRef<'_, sys::Param>, value: u64, extra: u64) {
    write_fields!(
        node,
        paramkind = sys::ParamKind(2),
        paramid = value as _,
        paramtype = extra as _,
        paramtypmod = (extra >> 32) as _
    );
    write_fields!(node, location = -1);
}
pub(crate) fn array_operator(node: NodeOpt<'_>, value: u64, extra: u64) {
    fields(
        node.as_ptr(),
        [
            (FD_SCALARARRAYOPEXPR_OPNO, value),
            (FD_SCALARARRAYOPEXPR_OPFUNCID, extra & 0xFFFF_FFFF),
            (FD_SCALARARRAYOPEXPR_INPUTCOLLID, extra >> 32),
            (FD_SCALARARRAYOPEXPR_USEOR, 1),
        ],
    );
    field(node.as_ptr(), FD_SCALARARRAYOPEXPR_LOCATION, (-1i64) as u64);
}
pub(crate) fn clear_paths(node: PgRef<'_, sys::RelOptInfo>) {
    write_fields!(
        node,
        pathlist = core::ptr::null_mut(),
        cheapest_startup_path = core::ptr::null_mut(),
        cheapest_total_path = core::ptr::null_mut()
    );
}
pub(crate) fn path_parent<'a>(
    path: PgRef<'a, sys::Path>,
    parent: Option<PgRef<'a, sys::RelOptInfo>>,
    target: Option<PgRef<'a, sys::PathTarget>>,
) {
    write_fields!(path, parent = parent.as_ptr());
    if let Some(target) = target {
        write_fields!(path, pathtarget = target.as_ptr());
    }
}
pub(crate) fn path_keys(node: PgRef<'_, sys::Path>, value: *mut sift_abi::PgNode, extra: u64) {
    write_fields!(node, pathkeys = value.cast());
    if extra != 0 {
        write_fields!(node, rows = f64::from_bits(extra));
    }
}
pub(crate) fn add_relation(
    root: PgRef<'_, sift_pg_sys::pg::PlannerInfo>,
    oid: u32,
) -> Result<(), sift_host::SiftError> {
    let glob = root.glob().ok_or_else(|| sift_host::SiftError::invariant("planner has no global state"))?;
    let oids = crate::plan::host::pg::append_oid(glob.relation_oids().as_ptr().cast(), u64::from(oid))?;
    write_fields!(glob, relationOids = oids.cast());
    Ok(())
}

pub(crate) fn has_group_rte(node: PgRef<'_, sys::Query>, value: u64) {
    field(node.as_ptr().cast(), FD_QUERY_HASGROUPRTE, u64::from(value != 0))
}
pub(crate) fn behavior_expr(node: PgRef<'_, sys::JsonBehavior>, value: u64) {
    field(node.as_ptr().cast(), FD_JSONBEHAVIOR_EXPR, value)
}
macro_rules! set_fields {
    ($value:ident: $kind:ty; $($name:ident: $ty:ident => $member:ident = $expr:expr;)*) => { $(
        pub(crate) fn $name(node: PgRef<'_, sys::$ty>, $value: $kind) {
            write_fields!(node, $member = $expr);
        }
    )* };
}
set_fields!(value: u64;
    set_operations: Query => setOperations = crate::pg::node_ptr(value).cast();
    command_type: Query => commandType = sys::CmdType(value as _);
    distinct_clause: Query => distinctClause = crate::pg::node_ptr(value).cast();
    permissions: Query => rteperminfos = crate::pg::node_ptr(value).cast();
    source: Query => querySource = sys::QuerySource(value as _);
    alias: RangeTblEntry => alias = crate::pg::node_ptr(value).cast();
    eref: RangeTblEntry => eref = crate::pg::node_ptr(value).cast();
    cte_query: CommonTableExpr => ctequery = crate::pg::node_ptr(value).cast();
    cte_refs: CommonTableExpr => cterefcount = value as _;
    agg_filter: Aggref => aggfilter = crate::pg::node_ptr(value).cast();
    direct_args: Aggref => aggdirectargs = crate::pg::node_ptr(value).cast();
    from_quals: FromExpr => quals = crate::pg::node_ptr(value).cast();
    join_quals: JoinExpr => quals = crate::pg::node_ptr(value).cast();
    range_index: RangeTblRef => rtindex = value as _;
    target_expr: TargetEntry => expr = crate::pg::node_ptr(value).cast();
    boolean_arg: BooleanTest => arg = crate::pg::node_ptr(value).cast();
    null_arg: NullTest => arg = crate::pg::node_ptr(value).cast();
    set_collations: SetOperationStmt => colCollations = crate::pg::node_ptr(value).cast();
    boolean_args: BoolExpr => args = crate::pg::node_ptr(value).cast();

    when_location: CaseWhen => location = value as _;
    param_collation: Param => paramcollid = value as _;
    rel_target: RelOptInfo => reltarget = crate::pg::node_ptr(value).cast();
    window_child: WindowAggPath => subpath = crate::pg::node_ptr(value).cast();
    target_exprs: PathTarget => exprs = crate::pg::node_ptr(value).cast();

    has_aggs: Query => hasAggs = value != 0;
    has_sublinks: Query => hasSubLinks = value != 0;

    can_set_tag: Query => canSetTag = value != 0;
    hashable: SortGroupClause => hashable = value != 0;
);
set_fields!(value: *mut sift_abi::PgNode;
    target_list: Query => targetList = value.cast();
    rtable: Query => rtable = value.cast();
    group_clause: Query => groupClause = value.cast();
    jointree: Query => jointree = value.cast();
    subquery: RangeTblEntry => subquery = value.cast();
    cte_name: RangeTblEntry => ctename = value.cast();
    operator_name: SubLink => operName = value.cast();
);
pub(crate) fn having(node: u64, value: u64) {
    field(crate::pg::node_ptr(node), FD_QUERY_HAVINGQUAL, value)
}
pub(crate) fn sublink_location(node: u64, value: u64) {
    field(crate::pg::node_ptr(node), FD_SUBLINK_LOCATION, value)
}
pub(crate) fn var_source(node: u64, value: u64, extra: u64) {
    fields(crate::pg::node_ptr(node), [(FD_VAR_VARNO, value), (FD_VAR_VARATTNO, extra)])
}
pub(crate) fn var_syntax(node: u64, value: u64, extra: u64) {
    fields(crate::pg::node_ptr(node), [(FD_VAR_VARNOSYN, value), (FD_VAR_VARATTNOSYN, extra)])
}
pub(crate) fn target_position(node: u64, value: u64, extra: u64) {
    fields(crate::pg::node_ptr(node), [(FD_TARGETENTRY_RESNO, value), (FD_TARGETENTRY_RESSORTGROUPREF, extra)])
}
pub(crate) fn operator_function(node: u64, value: u64) {
    field(crate::pg::node_ptr(node), FD_OPEXPR_OPFUNCID, value)
}
fn field(node: *mut sift_abi::PgNode, id: u16, value: u64) {
    fd_set(node, id, value);
}
pub(crate) fn cte_list(node: u64, value: *mut sift_abi::PgNode) {
    field(crate::pg::node_ptr(node), FD_QUERY_CTELIST, (value) as usize as u64)
}
pub(crate) fn statement(node: PgRef<'_, sys::Query>, value: u64, extra: u64) {
    write_fields!(node, queryId = value as _, stmt_location = extra as _, stmt_len = (extra >> 32) as _)
}
pub(crate) fn cte_reference(entry: Entry<'_>, levels: u32) {
    write_fields!(entry, ctelevelsup = levels, self_reference = false)
}
pub(crate) fn from_entry(entry: Entry<'_>) {
    write_fields!(entry, lateral = false, inFromCl = true)
}
pub(crate) fn column_types(entry: Entry<'_>, types: PgOidList<'_>, mods: PgIntList<'_>) {
    write_fields!(entry, coltypes = types.as_ptr().cast());
    write_fields!(entry, coltypmods = mods.as_ptr().cast());
}
pub(crate) fn column_values(entry: Entry<'_>, collations: PgOidList<'_>, values: Nodes<'_>) {
    write_fields!(entry, colcollations = collations.as_ptr().cast());
    write_fields!(entry, values_lists = values.as_ptr().cast());
}
pub(crate) fn clear_join_columns(entry: Entry<'_>) {
    write_fields!(entry, joinleftcols = core::ptr::null_mut(), join_using_alias = core::ptr::null_mut())
}
pub(crate) fn permission_index(entry: Entry<'_>, index: u32) {
    write_fields!(entry, perminfoindex = index)
}
pub(crate) fn clear_functions(entry: Entry<'_>) {
    write_fields!(entry, functions = core::ptr::null_mut())
}
pub(crate) fn sublink_body(node: u64, value: *mut sift_abi::PgNode, extra: u64) {
    fields(crate::pg::node_ptr(node), [(FD_SUBLINK_SUBSELECT, value as usize as u64), (FD_SUBLINK_TESTEXPR, extra)])
}
pub(crate) fn cte_identity(node: PgRef<'_, sys::CommonTableExpr>, value: *mut sift_abi::PgNode, extra: u64) {
    write_fields!(node, ctename = value.cast(), location = extra as _)
}
pub(crate) fn agg_args(node: PgRef<'_, sys::Aggref>, value: *mut sift_abi::PgNode) {
    write_fields!(node, args = value.cast())
}
pub(crate) fn agg_numbers(node: PgRef<'_, sys::Aggref>, value: u64, extra: u64) {
    write_fields!(node, aggno = value as _, aggtransno = extra as _)
}
pub(crate) fn agg_function(node: PgRef<'_, sys::Aggref>, value: u64, extra: u64) {
    write_fields!(node, aggfnoid = value as _, aggtype = extra as _)
}
pub(crate) fn agg_types(node: PgRef<'_, sys::Aggref>, value: u64, extra: u64) {
    write_fields!(
        node,
        aggargtypes = crate::pg::node_ptr(value).cast(),
        aggdistinct = crate::pg::node_ptr(extra).cast()
    )
}
pub(crate) fn agg_collations(node: PgRef<'_, sys::Aggref>, value: u64, extra: u64) {
    write_fields!(node, aggcollid = value as _, inputcollid = extra as _)
}
pub(crate) fn agg_location(node: PgRef<'_, sys::Aggref>, value: u64, extra: u64) {
    write_fields!(
        node,
        aggkind = b'n' as _,
        aggsplit = sys::AggSplit(0),
        agglevelsup = value as _,
        location = extra as _
    )
}
pub(crate) fn var_nulling(node: u64, value: *mut sift_abi::PgNode) {
    field(crate::pg::node_ptr(node), FD_VAR_VARNULLINGRELS, u64_p(value))
}
pub(crate) fn var_level(node: PgRef<'_, sys::Var>, value: u64, extra: u64) {
    write_fields!(node, varlevelsup = value as _, location = extra as _)
}
pub(crate) fn var_type(node: PgRef<'_, sys::Var>, value: u64, extra: u64) {
    write_fields!(node, vartype = value as _, vartypmod = extra as _, varcollid = (extra >> 32) as _)
}
pub(crate) fn from_items(node: NodeOpt<'_>, value: NodeOpt<'_>) {
    field(node.as_ptr(), FD_FROMEXPR_FROMLIST, u64_p(value.as_ptr()))
}
pub(crate) fn join_args(node: PgRef<'_, sys::JoinExpr>, value: u64, extra: u64) {
    write_fields!(node, larg = crate::pg::node_ptr(value).cast(), rarg = crate::pg::node_ptr(extra).cast())
}
pub(crate) fn join_identity(node: PgRef<'_, sys::JoinExpr>, value: u64, extra: u64) {
    write_fields!(node, jointype = sys::JoinType(value.min(3) as _), rtindex = extra as _)
}
pub(crate) fn case_results(node: PgRef<'_, sys::CaseExpr>, value: u64, extra: u64) {
    write_fields!(node, arg = crate::pg::node_ptr(value).cast(), defresult = crate::pg::node_ptr(extra).cast())
}
pub(crate) fn when_results(node: PgRef<'_, sys::CaseWhen>, value: u64, extra: u64) {
    write_fields!(node, expr = crate::pg::node_ptr(value).cast(), result = crate::pg::node_ptr(extra).cast())
}
pub(crate) use ops::set_distinct_tag as distinct_tag;
pub(crate) fn array_args(node: PgRef<'_, sys::ScalarArrayOpExpr>, value: *mut sift_abi::PgNode) {
    write_fields!(node, args = value.cast())
}
pub(crate) fn set_types(node: PgRef<'_, sys::SetOperationStmt>, value: u64, extra: *mut sift_abi::PgNode) {
    write_fields!(node, colTypes = crate::pg::node_ptr(value).cast(), colTypmods = extra.cast())
}
pub(crate) fn range_function(node: PgRef<'_, sys::RangeTblFunction>, value: *mut sift_abi::PgNode) {
    write_fields!(node, funcexpr = value.cast())
}
pub(crate) fn sort_operators(node: PgRef<'_, sys::SortGroupClause>, value: u64, extra: u64) {
    write_fields!(node, tleSortGroupRef = value as _, eqop = extra as _, sortop = (extra >> 32) as _)
}
pub(crate) fn coalesce_args(node: PgRef<'_, sys::CoalesceExpr>, value: *mut sift_abi::PgNode) {
    write_fields!(node, args = value.cast())
}
pub(crate) fn row_args(node: PgRef<'_, sys::RowCompareExpr>, value: u64, extra: u64) {
    write_fields!(node, largs = crate::pg::node_ptr(value).cast(), rargs = crate::pg::node_ptr(extra).cast())
}
pub(crate) fn json_input(node: PgRef<'_, sys::JsonExpr>, value: u64, extra: u64) {
    write_fields!(
        node,
        formatted_expr = crate::pg::node_ptr(value).cast(),
        path_spec = crate::pg::node_ptr(extra).cast()
    )
}
pub(crate) fn json_error(node: PgRef<'_, sys::JsonExpr>, value: *mut sift_abi::PgNode) {
    write_fields!(node, on_error = value.cast())
}
pub(crate) fn case_type(node: PgRef<'_, sys::CaseExpr>, value: u64, extra: u64) {
    write_fields!(node, casetype = value as _, casecollid = extra as _, location = (extra >> 32) as _)
}
pub(crate) fn case_args(node: PgRef<'_, sys::CaseExpr>, value: *mut sift_abi::PgNode) {
    write_fields!(node, args = value.cast())
}
pub(crate) fn null_test(node: PgRef<'_, sys::NullTest>, value: u64, extra: u64) {
    write_fields!(node, nulltesttype = sys::NullTestType(u64::from(value != 0) as _), location = extra as _)
}
pub(crate) fn boolean_test(node: PgRef<'_, sys::BooleanTest>, value: u64) {
    write_fields!(node, booltesttype = sys::BoolTestType(value as _), location = -1)
}
pub(crate) fn coalesce_type(node: PgRef<'_, sys::CoalesceExpr>, value: u64, extra: u64) {
    write_fields!(node, coalescetype = value as _, coalescecollid = extra as _, location = -1)
}
pub(crate) fn index_expressions(node: NodeOpt<'_>, value: u64, extra: u64) {
    fields(node.as_ptr(), [(FD_INDEXOPTINFO_INDPRED, value), (FD_INDEXOPTINFO_INDEXPRS, extra)])
}
pub(crate) fn index_keys(node: NodeOpt<'_>, value: NodeOpt<'_>) {
    field(node.as_ptr(), FD_INDEXOPTINFO_INDEXKEYS, u64_p(value.as_ptr()))
}
pub(crate) fn path_cost(node: PgRef<'_, sys::Path>, value: u64, extra: u64) {
    write_fields!(node, startup_cost = f64::from_bits(value), total_cost = f64::from_bits(extra))
}
pub(crate) fn parallelism(path: PgRef<'_, sys::Path>, aware: bool, safe: bool, workers: i32) {
    write_fields!(path, parallel_aware = aware, parallel_safe = safe, parallel_workers = workers)
}
pub(crate) fn custom_private(node: PgRef<'_, sys::CustomPath>, value: *mut sift_abi::PgNode) {
    write_fields!(node, custom_private = value.cast())
}
pub(crate) struct ScanPlan<'p> {
    plan: sift_pg_base::pg::planning::Planning<'p>,
    scan: PgRef<'p, sys::CustomScan>,
}

impl<'p> ScanPlan<'p> {
    pub(crate) fn new(
        plan: sift_pg_base::pg::planning::Planning<'p>,
        flags: u64,
        parallel_safe: bool,
    ) -> Result<Self, sift_host::SiftError> {
        use sift_pg_base::pg::McxtOps;
        let node = plan.memory().switch(|| crate::plan::host::pg::make_or_copy(22, core::ptr::null_mut()))?;
        let scan = unsafe { plan.required(node.cast())? };
        fields(
            node,
            [(FD_SCAN_SCANRELID, 0), (FD_CUSTOMSCAN_FLAGS, flags), (FD_PLAN_PARALLEL_SAFE, u64::from(parallel_safe))],
        );
        Ok(Self { plan, scan })
    }
    pub(crate) fn output(&mut self, targets: PgListRef<'p, sys::TargetEntry>, quals: Nodes<'p>) {
        let scan = self.scan.as_ptr().cast();
        fd_set_ptr(scan, FD_PLAN_TARGETLIST, targets.as_ptr());
        fd_set_ptr(scan, FD_PLAN_QUAL, quals.as_ptr());
    }
    pub(crate) fn data(
        &mut self,
        targets: PgListRef<'p, sys::TargetEntry>,
        private: Nodes<'_>,
        expressions: Nodes<'_>,
    ) -> Result<(), sift_host::SiftError> {
        let copy = |nodes: Nodes<'_>| nodes.node().map(|list| self.plan.copy(list)).transpose();
        let private = copy(private)?;
        let expressions = copy(expressions)?;
        write_fields!(
            self.scan,
            custom_scan_tlist = targets.as_ptr(),
            custom_private = private.as_ptr().cast(),
            custom_exprs = expressions.as_ptr().cast()
        );
        Ok(())
    }
    pub(crate) fn finish(
        self,
        children: PgListRef<'p, sys::Plan>,
        methods: PgRef<'p, sys::CustomScanMethods>,
    ) -> PgRef<'p, sys::CustomScan> {
        write_fields!(self.scan, custom_plans = children.as_ptr(), methods = methods.as_ptr());
        self.scan
    }
}
pub(crate) fn custom_path<'a>(
    node: PgRef<'a, sys::CustomPath>,
    methods: Option<PgRef<'a, sys::CustomPathMethods>>,
    children: PgListRef<'a, sys::Path>,
    private: PgListRef<'a, Node>,
) {
    let p = node.as_ptr().cast();
    fd_set(p, FD_PATH_PATHTYPE, sift_pg_sys::pg_layout().t_customscan as u64);
    write_fields!(
        node,
        methods = methods.as_ptr(),
        custom_paths = children.as_ptr(),
        custom_private = private.as_ptr()
    );
}
