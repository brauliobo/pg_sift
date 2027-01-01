#![cfg(feature = "host-pg")]
use crate::abi::consts;
use crate::pg::NodeOpt;
use crate::plan::host::client::{fd_set, fd_set_batch, fd_set_ptr, field_pointer};
use crate::plan::host::fields::*;
use crate::plan::host::rewrite::throwing as ops;
use crate::plan::join::pg::u64_p;
use sift_pg_base::pg::borrow::{PgIntList, PgListRef, PgOidList, PgRef, PgRefOpt};
fn fields<const N: usize>(node: *mut sift_abi::PgNode, values: [(u16, u64); N]) {
    fd_set_batch(node, values);
}
pub(crate) fn query_quals(node: PgRef<'_, sys::Query>, value: u64) {
    let node = node.as_ptr().cast::<sift_abi::PgNode>();
    let jt = field_pointer(node, FD_QUERY_JOINTREE);
    fd_set_ptr(jt, FD_FROMEXPR_QUALS, crate::pg::node_ptr(value));
}
pub(crate) fn from_list(node: PgRef<'_, sys::Query>, value: *mut sift_abi::PgNode) {
    let node = node.as_ptr().cast::<sift_abi::PgNode>();
    let jt = field_pointer(node, FD_QUERY_JOINTREE);
    fd_set_ptr(jt, FD_FROMEXPR_FROMLIST, value);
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
    field(entry.as_ptr().cast(), FD_RANGETBLENTRY_RTEKIND, u64::from(kind.0));
}
pub(crate) fn join_type(entry: Entry<'_>, kind: u64) {
    field(entry.as_ptr().cast(), FD_RANGETBLENTRY_JOINTYPE, kind.min(3));
}
pub(crate) fn alias_columns(entry: Entry<'_>, columns: Nodes<'_>) {
    if let Some(alias) = entry.eref() {
        fd_set_ptr(alias.as_ptr().cast(), FD_ALIAS_COLNAMES, columns.as_ptr());
    }
}
pub(crate) fn clear_alias_columns(entry: Entry<'_>) {
    if let Some(alias) = entry.alias() {
        fd_set_ptr(alias.as_ptr().cast(), FD_ALIAS_COLNAMES, core::ptr::null_mut::<sift_pg_sys::List>());
    }
}
pub(crate) fn join_alias_vars(entry: Entry<'_>, vars: Nodes<'_>, right: Option<PgIntList<'_>>) {
    fd_set_ptr(entry.as_ptr().cast(), FD_RANGETBLENTRY_JOINALIASVARS, vars.as_ptr());
    if let Some(right) = right {
        fd_set_ptr(entry.as_ptr().cast(), FD_RANGETBLENTRY_JOINRIGHTCOLS, right.as_ptr());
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
    let node = node.as_ptr().cast::<sift_abi::PgNode>();
    field(
        node,
        FD_COMMONTABLEEXPR_CTEMATERIALIZED,
        if value == 1 {
            1
        } else if value == 2 {
            2
        } else {
            0
        },
    )
}
pub(crate) fn agg_transition(node: PgRef<'_, sys::Aggref>, value: u64, extra: u64) {
    let node = node.as_ptr().cast::<sift_abi::PgNode>();
    if value != u64::MAX {
        field(node, FD_AGGREF_AGGTRANSTYPE, value);
    }
    field(node, FD_AGGREF_AGGSTAR, u64::from(extra != 0));
}
pub(crate) fn placeholder(node: PgRef<'_, sys::PlaceHolderVar>, nulling_rels: u64, value: u64) {
    let node = node.as_ptr().cast::<sift_abi::PgNode>();
    field(node, FD_PLACEHOLDERVAR_PHNULLINGRELS, nulling_rels);
    if value != 0 {
        field(node, FD_PLACEHOLDERVAR_PHEXPR, value);
    }
}
pub(crate) fn operator_args(node: u64, value: *mut sift_abi::PgNode, extra: u64) {
    field(crate::pg::node_ptr(node), FD_OPEXPR_ARGS, u64_p(value));
    if extra != 0 {
        field(crate::pg::node_ptr(node), FD_OPEXPR_OPNO, extra);
    }
}
pub(crate) fn json_defaults(node: PgRef<'_, sys::JsonExpr>, value: u64, extra: *mut sift_abi::PgNode) {
    let node = node.as_ptr().cast::<sift_abi::PgNode>();
    field(node, FD_JSONEXPR_PASSING_VALUES, value);
    if !extra.is_null() {
        field(node, FD_JSONEXPR_ON_EMPTY, u64_p(extra));
    }
}
pub(crate) fn param(node: PgRef<'_, sys::Param>, value: u64, extra: u64) {
    let node = node.as_ptr().cast::<sift_abi::PgNode>();
    fields(
        node,
        [
            (FD_PARAM_PARAMKIND, 2),
            (FD_PARAM_PARAMID, value),
            (FD_PARAM_PARAMTYPE, extra & 0xFFFF_FFFF),
            (FD_PARAM_PARAMTYPMOD, extra >> 32),
        ],
    );
    field(node, FD_PARAM_LOCATION, (-1i64) as u64);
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
    fields(
        node.as_ptr().cast(),
        [(FD_RELOPTINFO_PATHLIST, 0), (FD_RELOPTINFO_CHEAPEST_STARTUP_PATH, 0), (FD_RELOPTINFO_CHEAPEST_TOTAL_PATH, 0)],
    );
}
pub(crate) fn path_parent<'a>(
    path: PgRef<'a, sys::Path>,
    parent: Option<PgRef<'a, sys::RelOptInfo>>,
    target: Option<PgRef<'a, sys::PathTarget>>,
) {
    let node = path.as_ptr().cast();
    fd_set_ptr(node, FD_PATH_PARENT, parent.map_or(core::ptr::null_mut(), |r| r.as_ptr()));
    if let Some(target) = target {
        fd_set_ptr(node, FD_PATH_PATHTARGET, target.as_ptr());
    }
}
pub(crate) fn path_keys(node: PgRef<'_, sys::Path>, value: *mut sift_abi::PgNode, extra: u64) {
    let node = node.as_ptr().cast::<sift_abi::PgNode>();
    field(node, FD_PATH_PATHKEYS, u64_p(value));
    if extra != 0 {
        field(node, FD_PATH_ROWS, extra);
    }
}
pub(crate) fn add_relation(
    root: PgRef<'_, sift_pg_sys::pg::PlannerInfo>,
    oid: u32,
) -> Result<(), sift_host::SiftError> {
    let glob = root.glob().ok_or_else(|| sift_host::SiftError::invariant("planner has no global state"))?;
    let oids = crate::plan::host::pg::append_oid(glob.relation_oids().as_ptr().cast(), u64::from(oid))?;
    fd_set_ptr(glob.as_ptr().cast(), FD_PLANNERGLOBAL_RELATIONOIDS, oids);
    Ok(())
}

macro_rules! set_fields {
    ($kind:ident: $($name:ident: $ty:ident => $fd:ident;)*) => { $(
        pub(crate) fn $name(node: PgRef<'_, sys::$ty>, value: set_fields!(@ty $kind)) {
            field(node.as_ptr().cast(), $fd, set_fields!(@value $kind value))
        }
    )* };
    (@ty raw) => { u64 };
    (@ty bool) => { u64 };
    (@ty ptr) => { *mut sift_abi::PgNode };
    (@value raw $v:ident) => { $v };
    (@value bool $v:ident) => { u64::from($v != 0) };
    (@value ptr $v:ident) => { u64_p($v) };
}
set_fields!(raw:
    set_operations: Query => FD_QUERY_SETOPERATIONS;
    command_type: Query => FD_QUERY_COMMANDTYPE;
    distinct_clause: Query => FD_QUERY_DISTINCTCLAUSE;
    permissions: Query => FD_QUERY_RTEPERMINFOS;
    source: Query => FD_QUERY_QUERYSOURCE;
    alias: RangeTblEntry => FD_RANGETBLENTRY_ALIAS;
    eref: RangeTblEntry => FD_RANGETBLENTRY_EREF;
    cte_query: CommonTableExpr => FD_COMMONTABLEEXPR_CTEQUERY;
    cte_refs: CommonTableExpr => FD_COMMONTABLEEXPR_CTEREFCOUNT;
    agg_filter: Aggref => FD_AGGREF_AGGFILTER;
    direct_args: Aggref => FD_AGGREF_AGGDIRECTARGS;
    from_quals: FromExpr => FD_FROMEXPR_QUALS;
    join_quals: JoinExpr => FD_JOINEXPR_QUALS;
    range_index: RangeTblRef => FD_RANGETBLREF_RTINDEX;
    target_expr: TargetEntry => FD_TARGETENTRY_EXPR;
    boolean_arg: BooleanTest => FD_BOOLEANTEST_ARG;
    null_arg: NullTest => FD_NULLTEST_ARG;
    set_collations: SetOperationStmt => FD_SETOPERATIONSTMT_COLCOLLATIONS;
    boolean_args: BoolExpr => FD_BOOLEXPR_ARGS;
    behavior_expr: JsonBehavior => FD_JSONBEHAVIOR_EXPR;
    when_location: CaseWhen => FD_CASEWHEN_LOCATION;
    param_collation: Param => FD_PARAM_PARAMCOLLID;
    rel_target: RelOptInfo => FD_RELOPTINFO_RELTARGET;
    window_child: WindowAggPath => FD_WINDOWAGGPATH_SUBPATH;
    target_exprs: PathTarget => FD_PATHTARGET_EXPRS;
);
set_fields!(bool:
    has_aggs: Query => FD_QUERY_HASAGGS;
    has_sublinks: Query => FD_QUERY_HASSUBLINKS;
    has_group_rte: Query => FD_QUERY_HASGROUPRTE;
    can_set_tag: Query => FD_QUERY_CANSETTAG;
    hashable: SortGroupClause => FD_SORTGROUPCLAUSE_HASHABLE;
);
set_fields!(ptr:
    target_list: Query => FD_QUERY_TARGETLIST;
    rtable: Query => FD_QUERY_RTABLE;
    group_clause: Query => FD_QUERY_GROUPCLAUSE;
    jointree: Query => FD_QUERY_JOINTREE;
    subquery: RangeTblEntry => FD_RANGETBLENTRY_SUBQUERY;
    cte_name: RangeTblEntry => FD_RANGETBLENTRY_CTENAME;
    operator_name: SubLink => FD_SUBLINK_OPERNAME;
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
    let node = node.as_ptr().cast::<sift_abi::PgNode>();
    fields(
        node,
        [(FD_QUERY_QUERYID, value), (FD_QUERY_STMT_LOCATION, extra & 0xffff_ffff), (FD_QUERY_STMT_LEN, extra >> 32)],
    )
}
pub(crate) fn cte_reference(entry: Entry<'_>, levels: u32) {
    fields(
        entry.as_ptr().cast(),
        [(FD_RANGETBLENTRY_CTELEVELSUP, u64::from(levels)), (FD_RANGETBLENTRY_SELF_REFERENCE, 0)],
    )
}
pub(crate) fn from_entry(entry: Entry<'_>) {
    fields(entry.as_ptr().cast(), [(FD_RANGETBLENTRY_LATERAL, 0), (FD_RANGETBLENTRY_INFROMCL, 1)])
}
pub(crate) fn column_types(entry: Entry<'_>, types: PgOidList<'_>, mods: PgIntList<'_>) {
    fd_set_ptr(entry.as_ptr().cast(), FD_RANGETBLENTRY_COLTYPES, types.as_ptr());
    fd_set_ptr(entry.as_ptr().cast(), FD_RANGETBLENTRY_COLTYPMODS, mods.as_ptr());
}
pub(crate) fn column_values(entry: Entry<'_>, collations: PgOidList<'_>, values: Nodes<'_>) {
    fd_set_ptr(entry.as_ptr().cast(), FD_RANGETBLENTRY_COLCOLLATIONS, collations.as_ptr());
    fd_set_ptr(entry.as_ptr().cast(), FD_RANGETBLENTRY_VALUES_LISTS, values.as_ptr());
}
pub(crate) fn clear_join_columns(entry: Entry<'_>) {
    fields(entry.as_ptr().cast(), [(FD_RANGETBLENTRY_JOINLEFTCOLS, 0), (FD_RANGETBLENTRY_JOIN_USING_ALIAS, 0)])
}
pub(crate) fn permission_index(entry: Entry<'_>, index: u32) {
    field(entry.as_ptr().cast(), FD_RANGETBLENTRY_PERMINFOINDEX, u64::from(index))
}
pub(crate) fn clear_functions(entry: Entry<'_>) {
    field(entry.as_ptr().cast(), FD_RANGETBLENTRY_FUNCTIONS, 0)
}
pub(crate) fn sublink_body(node: u64, value: *mut sift_abi::PgNode, extra: u64) {
    fields(crate::pg::node_ptr(node), [(FD_SUBLINK_SUBSELECT, value as usize as u64), (FD_SUBLINK_TESTEXPR, extra)])
}
pub(crate) fn cte_identity(node: PgRef<'_, sys::CommonTableExpr>, value: *mut sift_abi::PgNode, extra: u64) {
    let node = node.as_ptr().cast::<sift_abi::PgNode>();
    fields(node, [(FD_COMMONTABLEEXPR_CTENAME, u64_p(value)), (FD_COMMONTABLEEXPR_LOCATION, extra)])
}
pub(crate) fn agg_args(node: PgRef<'_, sys::Aggref>, value: *mut sift_abi::PgNode) {
    let node = node.as_ptr().cast::<sift_abi::PgNode>();
    field(node, FD_AGGREF_ARGS, u64_p(value))
}
pub(crate) fn agg_numbers(node: PgRef<'_, sys::Aggref>, value: u64, extra: u64) {
    let node = node.as_ptr().cast::<sift_abi::PgNode>();
    fields(node, [(FD_AGGREF_AGGNO, value), (FD_AGGREF_AGGTRANSNO, extra)])
}
pub(crate) fn agg_function(node: PgRef<'_, sys::Aggref>, value: u64, extra: u64) {
    let node = node.as_ptr().cast::<sift_abi::PgNode>();
    fields(node, [(FD_AGGREF_AGGFNOID, value), (FD_AGGREF_AGGTYPE, extra)])
}
pub(crate) fn agg_types(node: PgRef<'_, sys::Aggref>, value: u64, extra: u64) {
    let node = node.as_ptr().cast::<sift_abi::PgNode>();
    fields(node, [(FD_AGGREF_AGGARGTYPES, value), (FD_AGGREF_AGGDISTINCT, extra)])
}
pub(crate) fn agg_collations(node: PgRef<'_, sys::Aggref>, value: u64, extra: u64) {
    let node = node.as_ptr().cast::<sift_abi::PgNode>();
    fields(node, [(FD_AGGREF_AGGCOLLID, value), (FD_AGGREF_INPUTCOLLID, extra)])
}
pub(crate) fn agg_location(node: PgRef<'_, sys::Aggref>, value: u64, extra: u64) {
    let node = node.as_ptr().cast::<sift_abi::PgNode>();
    fields(
        node,
        [
            (FD_AGGREF_AGGKIND, u64::from(b'n')),
            (FD_AGGREF_AGGSPLIT, 0),
            (FD_AGGREF_AGGLEVELSUP, value),
            (FD_AGGREF_LOCATION, extra),
        ],
    )
}
pub(crate) fn var_nulling(node: u64, value: *mut sift_abi::PgNode) {
    field(crate::pg::node_ptr(node), FD_VAR_VARNULLINGRELS, u64_p(value))
}
pub(crate) fn var_level(node: PgRef<'_, sys::Var>, value: u64, extra: u64) {
    let node = node.as_ptr().cast::<sift_abi::PgNode>();
    fields(node, [(FD_VAR_VARLEVELSUP, value), (FD_VAR_LOCATION, extra)])
}
pub(crate) fn var_type(node: PgRef<'_, sys::Var>, value: u64, extra: u64) {
    let node = node.as_ptr().cast::<sift_abi::PgNode>();
    fields(node, [(FD_VAR_VARTYPE, value), (FD_VAR_VARTYPMOD, extra & 0xffff_ffff), (FD_VAR_VARCOLLID, extra >> 32)])
}
pub(crate) fn from_items(node: NodeOpt<'_>, value: NodeOpt<'_>) {
    field(node.as_ptr(), FD_FROMEXPR_FROMLIST, u64_p(value.as_ptr()))
}
pub(crate) fn join_args(node: PgRef<'_, sys::JoinExpr>, value: u64, extra: u64) {
    let node = node.as_ptr().cast::<sift_abi::PgNode>();
    fields(node, [(FD_JOINEXPR_LARG, value), (FD_JOINEXPR_RARG, extra)])
}
pub(crate) fn join_identity(node: PgRef<'_, sys::JoinExpr>, value: u64, extra: u64) {
    let node = node.as_ptr().cast::<sift_abi::PgNode>();
    fields(node, [(FD_JOINEXPR_JOINTYPE, value.min(3)), (FD_JOINEXPR_RTINDEX, extra)])
}
pub(crate) fn case_results(node: PgRef<'_, sys::CaseExpr>, value: u64, extra: u64) {
    let node = node.as_ptr().cast::<sift_abi::PgNode>();
    fields(node, [(FD_CASEEXPR_ARG, value), (FD_CASEEXPR_DEFRESULT, extra)])
}
pub(crate) fn when_results(node: PgRef<'_, sys::CaseWhen>, value: u64, extra: u64) {
    let node = node.as_ptr().cast::<sift_abi::PgNode>();
    fields(node, [(FD_CASEWHEN_EXPR, value), (FD_CASEWHEN_RESULT, extra)])
}
pub(crate) use ops::set_distinct_tag as distinct_tag;
pub(crate) fn array_args(node: PgRef<'_, sys::ScalarArrayOpExpr>, value: *mut sift_abi::PgNode) {
    let node = node.as_ptr().cast::<sift_abi::PgNode>();
    field(node, FD_SCALARARRAYOPEXPR_ARGS, u64_p(value))
}
pub(crate) fn set_types(node: PgRef<'_, sys::SetOperationStmt>, value: u64, extra: *mut sift_abi::PgNode) {
    let node = node.as_ptr().cast::<sift_abi::PgNode>();
    fields(node, [(FD_SETOPERATIONSTMT_COLTYPES, value), (FD_SETOPERATIONSTMT_COLTYPMODS, u64_p(extra))])
}
pub(crate) fn range_function(node: PgRef<'_, sys::RangeTblFunction>, value: *mut sift_abi::PgNode) {
    let node = node.as_ptr().cast::<sift_abi::PgNode>();
    field(node, FD_RANGETBLFUNCTION_FUNCEXPR, u64_p(value))
}
pub(crate) fn sort_operators(node: PgRef<'_, sys::SortGroupClause>, value: u64, extra: u64) {
    let node = node.as_ptr().cast::<sift_abi::PgNode>();
    fields(
        node,
        [
            (FD_SORTGROUPCLAUSE_TLESORTGROUPREF, value),
            (FD_SORTGROUPCLAUSE_EQOP, extra & 0xffff_ffff),
            (FD_SORTGROUPCLAUSE_SORTOP, extra >> 32),
        ],
    )
}
pub(crate) fn coalesce_args(node: PgRef<'_, sys::CoalesceExpr>, value: *mut sift_abi::PgNode) {
    let node = node.as_ptr().cast::<sift_abi::PgNode>();
    field(node, FD_COALESCEEXPR_ARGS, u64_p(value))
}
pub(crate) fn row_args(node: PgRef<'_, sys::RowCompareExpr>, value: u64, extra: u64) {
    let node = node.as_ptr().cast::<sift_abi::PgNode>();
    fields(node, [(FD_ROWCOMPAREEXPR_LARGS, value), (FD_ROWCOMPAREEXPR_RARGS, extra)])
}
pub(crate) fn json_input(node: PgRef<'_, sys::JsonExpr>, value: u64, extra: u64) {
    let node = node.as_ptr().cast::<sift_abi::PgNode>();
    fields(node, [(FD_JSONEXPR_FORMATTED_EXPR, value), (FD_JSONEXPR_PATH_SPEC, extra)])
}
pub(crate) fn json_error(node: PgRef<'_, sys::JsonExpr>, value: *mut sift_abi::PgNode) {
    let node = node.as_ptr().cast::<sift_abi::PgNode>();
    field(node, FD_JSONEXPR_ON_ERROR, u64_p(value))
}
pub(crate) fn case_type(node: PgRef<'_, sys::CaseExpr>, value: u64, extra: u64) {
    let node = node.as_ptr().cast::<sift_abi::PgNode>();
    fields(
        node,
        [
            (FD_CASEEXPR_CASETYPE, value),
            (FD_CASEEXPR_CASECOLLID, extra & 0xffff_ffff),
            (FD_CASEEXPR_LOCATION, extra >> 32),
        ],
    )
}
pub(crate) fn case_args(node: PgRef<'_, sys::CaseExpr>, value: *mut sift_abi::PgNode) {
    let node = node.as_ptr().cast::<sift_abi::PgNode>();
    field(node, FD_CASEEXPR_ARGS, u64_p(value))
}
pub(crate) fn null_test(node: PgRef<'_, sys::NullTest>, value: u64, extra: u64) {
    let node = node.as_ptr().cast::<sift_abi::PgNode>();
    fields(node, [(FD_NULLTEST_NULLTESTTYPE, u64::from(value != 0)), (FD_NULLTEST_LOCATION, extra)])
}
pub(crate) fn boolean_test(node: PgRef<'_, sys::BooleanTest>, value: u64) {
    let node = node.as_ptr().cast::<sift_abi::PgNode>();
    fields(node, [(FD_BOOLEANTEST_BOOLTESTTYPE, value), (FD_BOOLEANTEST_LOCATION, (-1i64) as u64)])
}
pub(crate) fn coalesce_type(node: PgRef<'_, sys::CoalesceExpr>, value: u64, extra: u64) {
    let node = node.as_ptr().cast::<sift_abi::PgNode>();
    fields(
        node,
        [
            (FD_COALESCEEXPR_COALESCETYPE, value),
            (FD_COALESCEEXPR_COALESCECOLLID, extra),
            (FD_COALESCEEXPR_LOCATION, (-1i64) as u64),
        ],
    )
}
pub(crate) fn index_expressions(node: NodeOpt<'_>, value: u64, extra: u64) {
    fields(node.as_ptr(), [(FD_INDEXOPTINFO_INDPRED, value), (FD_INDEXOPTINFO_INDEXPRS, extra)])
}
pub(crate) fn index_keys(node: NodeOpt<'_>, value: NodeOpt<'_>) {
    field(node.as_ptr(), FD_INDEXOPTINFO_INDEXKEYS, u64_p(value.as_ptr()))
}
pub(crate) fn path_cost(node: PgRef<'_, sys::Path>, value: u64, extra: u64) {
    let node = node.as_ptr().cast::<sift_abi::PgNode>();
    fields(node, [(FD_PATH_STARTUP_COST, value), (FD_PATH_TOTAL_COST, extra)])
}
pub(crate) fn parallelism(path: PgRef<'_, sys::Path>, aware: bool, safe: bool, workers: i32) {
    fields(
        path.as_ptr().cast(),
        [
            (FD_PATH_PARALLEL_AWARE, u64::from(aware)),
            (FD_PATH_PARALLEL_SAFE, u64::from(safe)),
            (FD_PATH_PARALLEL_WORKERS, workers as u64),
        ],
    )
}
pub(crate) fn custom_private(node: PgRef<'_, sys::CustomPath>, value: *mut sift_abi::PgNode) {
    let node = node.as_ptr().cast::<sift_abi::PgNode>();
    field(node, FD_CUSTOMPATH_CUSTOM_PRIVATE, u64_p(value))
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
        let scan = self.scan.as_ptr().cast();
        fd_set_ptr(scan, FD_CUSTOMSCAN_CUSTOM_SCAN_TLIST, targets.as_ptr());
        fd_set_ptr(scan, FD_CUSTOMSCAN_CUSTOM_PRIVATE, private.as_ptr());
        fd_set_ptr(scan, FD_CUSTOMSCAN_CUSTOM_EXPRS, expressions.as_ptr());
        Ok(())
    }
    pub(crate) fn finish(
        self,
        children: PgListRef<'p, sys::Plan>,
        methods: PgRef<'p, sys::CustomScanMethods>,
    ) -> PgRef<'p, sys::CustomScan> {
        let scan = self.scan.as_ptr().cast();
        fd_set_ptr(scan, FD_CUSTOMSCAN_CUSTOM_PLANS, children.as_ptr());
        fd_set_ptr(scan, FD_CUSTOMSCAN_METHODS, methods.as_ptr());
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
    fd_set_ptr(p, FD_CUSTOMPATH_METHODS, methods.map_or(core::ptr::null_mut(), |m| m.as_ptr()));
    fd_set_ptr(p, FD_CUSTOMPATH_CUSTOM_PATHS, children.as_ptr());
    fd_set_ptr(p, FD_CUSTOMPATH_CUSTOM_PRIVATE, private.as_ptr());
}
