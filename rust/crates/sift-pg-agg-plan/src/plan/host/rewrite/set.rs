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
pub(crate) fn query_quals(node: *mut sift_abi::PgNode, value: u64) {
    let jt = field_pointer(node, FD_QUERY_JOINTREE);
    fd_set_ptr(jt, FD_FROMEXPR_QUALS, crate::pg::node_ptr(value));
}
pub(crate) fn from_list(node: *mut sift_abi::PgNode, value: *mut sift_abi::PgNode) {
    let jt = field_pointer(node, FD_QUERY_JOINTREE);
    fd_set_ptr(jt, FD_FROMEXPR_FROMLIST, value);
}
pub(crate) fn replace_query(node: *mut sift_abi::PgNode, value: *mut sift_abi::PgNode) {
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
pub(crate) fn materialization(node: *mut sift_abi::PgNode, value: u64) {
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
pub(crate) fn agg_transition(node: *mut sift_abi::PgNode, value: u64, extra: u64) {
    if value != u64::MAX {
        field(node, FD_AGGREF_AGGTRANSTYPE, value);
    }
    field(node, FD_AGGREF_AGGSTAR, u64::from(extra != 0));
}
pub(crate) fn placeholder(node: *mut sift_abi::PgNode, nulling_rels: u64, value: u64) {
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
pub(crate) fn json_defaults(node: *mut sift_abi::PgNode, value: u64, extra: *mut sift_abi::PgNode) {
    field(node, FD_JSONEXPR_PASSING_VALUES, value);
    if !extra.is_null() {
        field(node, FD_JSONEXPR_ON_EMPTY, u64_p(extra));
    }
}
pub(crate) fn param(node: *mut sift_abi::PgNode, value: u64, extra: u64) {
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
pub(crate) fn paths(node: *mut sift_abi::PgNode, value: *mut sift_abi::PgNode, extra: u64) {
    field(node, FD_RELOPTINFO_PATHLIST, u64_p(value));
    if extra != 0 {
        fields(node, [(FD_RELOPTINFO_CHEAPEST_STARTUP_PATH, 0), (FD_RELOPTINFO_CHEAPEST_TOTAL_PATH, 0)]);
    }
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
pub(crate) fn path_keys(node: *mut sift_abi::PgNode, value: *mut sift_abi::PgNode, extra: u64) {
    field(node, FD_PATH_PATHKEYS, u64_p(value));
    if extra != 0 {
        field(node, FD_PATH_ROWS, extra);
    }
}
pub(crate) fn relation_oids(node: NodeOpt<'_>, value: u64) {
    let glob = field_pointer(node.as_ptr(), FD_PLANNERINFO_GLOB);
    fd_set_ptr(glob, FD_PLANNERGLOBAL_RELATIONOIDS, crate::pg::node_ptr(value));
}

macro_rules! set_fields {
    (raw: $($name:ident => $fd:ident;)*) => {$(pub(crate) fn $name(node: *mut sift_abi::PgNode, value: u64) { field(node, $fd, value) })*};
    (bool: $($name:ident => $fd:ident;)*) => {$(pub(crate) fn $name(node: *mut sift_abi::PgNode, value: u64) { field(node, $fd, u64::from(value != 0)) })*};
    (ptr: $($name:ident => $fd:ident;)*) => {$(pub(crate) fn $name(node: *mut sift_abi::PgNode, value: *mut sift_abi::PgNode) { field(node, $fd, value as usize as u64) })*};
    (u64_raw: $($name:ident => $fd:ident;)*) => {$(pub(crate) fn $name(node: u64, value: u64) { field(crate::pg::node_ptr(node), $fd, value) })*};
    (u64_bool: $($name:ident => $fd:ident;)*) => {$(pub(crate) fn $name(node: u64, value: u64) { field(crate::pg::node_ptr(node), $fd, u64::from(value != 0)) })*};
    (u64_ptr: $($name:ident => $fd:ident;)*) => {$(pub(crate) fn $name(node: u64, value: *mut sift_abi::PgNode) { field(crate::pg::node_ptr(node), $fd, value as usize as u64) })*};
}
set_fields!(raw:
    set_operations => FD_QUERY_SETOPERATIONS;
    command_type => FD_QUERY_COMMANDTYPE;
    distinct_clause => FD_QUERY_DISTINCTCLAUSE;
    permissions => FD_QUERY_RTEPERMINFOS;
    source => FD_QUERY_QUERYSOURCE;
    alias => FD_RANGETBLENTRY_ALIAS;
    eref => FD_RANGETBLENTRY_EREF;
    cte_query => FD_COMMONTABLEEXPR_CTEQUERY;
    cte_refs => FD_COMMONTABLEEXPR_CTEREFCOUNT;
    agg_filter => FD_AGGREF_AGGFILTER;
    direct_args => FD_AGGREF_AGGDIRECTARGS;
    from_quals => FD_FROMEXPR_QUALS;
    join_quals => FD_JOINEXPR_QUALS;
    range_index => FD_RANGETBLREF_RTINDEX;
    target_expr => FD_TARGETENTRY_EXPR;
    boolean_arg => FD_BOOLEANTEST_ARG;
    null_arg => FD_NULLTEST_ARG;
    set_collations => FD_SETOPERATIONSTMT_COLCOLLATIONS;
    boolean_args => FD_BOOLEXPR_ARGS;
    behavior_expr => FD_JSONBEHAVIOR_EXPR;
    when_location => FD_CASEWHEN_LOCATION;
    param_collation => FD_PARAM_PARAMCOLLID;
    rel_target => FD_RELOPTINFO_RELTARGET;
    window_child => FD_WINDOWAGGPATH_SUBPATH;
    target_exprs => FD_PATHTARGET_EXPRS;
);
set_fields!(bool:
    has_aggs => FD_QUERY_HASAGGS;
    has_sublinks => FD_QUERY_HASSUBLINKS;
    has_group_rte => FD_QUERY_HASGROUPRTE;
    can_set_tag => FD_QUERY_CANSETTAG;
    hashable => FD_SORTGROUPCLAUSE_HASHABLE;
);
set_fields!(ptr:
    target_list => FD_QUERY_TARGETLIST;
    rtable => FD_QUERY_RTABLE;
    group_clause => FD_QUERY_GROUPCLAUSE;
    jointree => FD_QUERY_JOINTREE;
    subquery => FD_RANGETBLENTRY_SUBQUERY;
    cte_name => FD_RANGETBLENTRY_CTENAME;
    operator_name => FD_SUBLINK_OPERNAME;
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
pub(crate) fn statement(node: *mut sift_abi::PgNode, value: u64, extra: u64) {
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
pub(crate) fn cte_identity(node: *mut sift_abi::PgNode, value: *mut sift_abi::PgNode, extra: u64) {
    fields(node, [(FD_COMMONTABLEEXPR_CTENAME, u64_p(value)), (FD_COMMONTABLEEXPR_LOCATION, extra)])
}
pub(crate) fn agg_args(node: *mut sift_abi::PgNode, value: *mut sift_abi::PgNode) {
    field(node, FD_AGGREF_ARGS, u64_p(value))
}
pub(crate) fn agg_numbers(node: *mut sift_abi::PgNode, value: u64, extra: u64) {
    fields(node, [(FD_AGGREF_AGGNO, value), (FD_AGGREF_AGGTRANSNO, extra)])
}
pub(crate) fn agg_function(node: *mut sift_abi::PgNode, value: u64, extra: u64) {
    fields(node, [(FD_AGGREF_AGGFNOID, value), (FD_AGGREF_AGGTYPE, extra)])
}
pub(crate) fn agg_types(node: *mut sift_abi::PgNode, value: u64, extra: u64) {
    fields(node, [(FD_AGGREF_AGGARGTYPES, value), (FD_AGGREF_AGGDISTINCT, extra)])
}
pub(crate) fn agg_collations(node: *mut sift_abi::PgNode, value: u64, extra: u64) {
    fields(node, [(FD_AGGREF_AGGCOLLID, value), (FD_AGGREF_INPUTCOLLID, extra)])
}
pub(crate) fn agg_location(node: *mut sift_abi::PgNode, value: u64, extra: u64) {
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
pub(crate) fn var_level(node: *mut sift_abi::PgNode, value: u64, extra: u64) {
    fields(node, [(FD_VAR_VARLEVELSUP, value), (FD_VAR_LOCATION, extra)])
}
pub(crate) fn var_type(node: *mut sift_abi::PgNode, value: u64, extra: u64) {
    fields(node, [(FD_VAR_VARTYPE, value), (FD_VAR_VARTYPMOD, extra & 0xffff_ffff), (FD_VAR_VARCOLLID, extra >> 32)])
}
pub(crate) fn from_items(node: NodeOpt<'_>, value: NodeOpt<'_>) {
    field(node.as_ptr(), FD_FROMEXPR_FROMLIST, u64_p(value.as_ptr()))
}
pub(crate) fn join_args(node: *mut sift_abi::PgNode, value: u64, extra: u64) {
    fields(node, [(FD_JOINEXPR_LARG, value), (FD_JOINEXPR_RARG, extra)])
}
pub(crate) fn join_identity(node: *mut sift_abi::PgNode, value: u64, extra: u64) {
    fields(node, [(FD_JOINEXPR_JOINTYPE, value.min(3)), (FD_JOINEXPR_RTINDEX, extra)])
}
pub(crate) fn case_results(node: *mut sift_abi::PgNode, value: u64, extra: u64) {
    fields(node, [(FD_CASEEXPR_ARG, value), (FD_CASEEXPR_DEFRESULT, extra)])
}
pub(crate) fn when_results(node: *mut sift_abi::PgNode, value: u64, extra: u64) {
    fields(node, [(FD_CASEWHEN_EXPR, value), (FD_CASEWHEN_RESULT, extra)])
}
pub(crate) use ops::set_distinct_tag as distinct_tag;
pub(crate) fn array_args(node: *mut sift_abi::PgNode, value: *mut sift_abi::PgNode) {
    field(node, FD_SCALARARRAYOPEXPR_ARGS, u64_p(value))
}
pub(crate) fn set_types(node: *mut sift_abi::PgNode, value: u64, extra: *mut sift_abi::PgNode) {
    fields(node, [(FD_SETOPERATIONSTMT_COLTYPES, value), (FD_SETOPERATIONSTMT_COLTYPMODS, u64_p(extra))])
}
pub(crate) fn range_function(node: *mut sift_abi::PgNode, value: *mut sift_abi::PgNode) {
    field(node, FD_RANGETBLFUNCTION_FUNCEXPR, u64_p(value))
}
pub(crate) fn sort_operators(node: *mut sift_abi::PgNode, value: u64, extra: u64) {
    fields(
        node,
        [
            (FD_SORTGROUPCLAUSE_TLESORTGROUPREF, value),
            (FD_SORTGROUPCLAUSE_EQOP, extra & 0xffff_ffff),
            (FD_SORTGROUPCLAUSE_SORTOP, extra >> 32),
        ],
    )
}
pub(crate) fn coalesce_args(node: *mut sift_abi::PgNode, value: *mut sift_abi::PgNode) {
    field(node, FD_COALESCEEXPR_ARGS, u64_p(value))
}
pub(crate) fn row_args(node: *mut sift_abi::PgNode, value: u64, extra: u64) {
    fields(node, [(FD_ROWCOMPAREEXPR_LARGS, value), (FD_ROWCOMPAREEXPR_RARGS, extra)])
}
pub(crate) fn json_input(node: *mut sift_abi::PgNode, value: u64, extra: u64) {
    fields(node, [(FD_JSONEXPR_FORMATTED_EXPR, value), (FD_JSONEXPR_PATH_SPEC, extra)])
}
pub(crate) fn json_error(node: *mut sift_abi::PgNode, value: *mut sift_abi::PgNode) {
    field(node, FD_JSONEXPR_ON_ERROR, u64_p(value))
}
pub(crate) fn case_type(node: *mut sift_abi::PgNode, value: u64, extra: u64) {
    fields(
        node,
        [
            (FD_CASEEXPR_CASETYPE, value),
            (FD_CASEEXPR_CASECOLLID, extra & 0xffff_ffff),
            (FD_CASEEXPR_LOCATION, extra >> 32),
        ],
    )
}
pub(crate) fn case_args(node: *mut sift_abi::PgNode, value: *mut sift_abi::PgNode) {
    field(node, FD_CASEEXPR_ARGS, u64_p(value))
}
pub(crate) fn null_test(node: *mut sift_abi::PgNode, value: u64, extra: u64) {
    fields(node, [(FD_NULLTEST_NULLTESTTYPE, u64::from(value != 0)), (FD_NULLTEST_LOCATION, extra)])
}
pub(crate) fn boolean_test(node: *mut sift_abi::PgNode, value: u64) {
    fields(node, [(FD_BOOLEANTEST_BOOLTESTTYPE, value), (FD_BOOLEANTEST_LOCATION, (-1i64) as u64)])
}
pub(crate) fn coalesce_type(node: *mut sift_abi::PgNode, value: u64, extra: u64) {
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
pub(crate) fn path_cost(node: *mut sift_abi::PgNode, value: u64, extra: u64) {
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
pub(crate) fn custom_private(node: *mut sift_abi::PgNode, value: *mut sift_abi::PgNode) {
    field(node, FD_CUSTOMPATH_CUSTOM_PRIVATE, u64_p(value))
}
pub(crate) fn plan_output(node: NodeOpt<'_>, value: NodeOpt<'_>, extra: NodeOpt<'_>) {
    fields(node.as_ptr(), [(FD_PLAN_TARGETLIST, u64_p(value.as_ptr())), (FD_PLAN_QUAL, u64_p(extra.as_ptr()))])
}
pub(crate) fn scan_output(node: NodeOpt<'_>, value: u64, extra: u64) {
    fields(node.as_ptr(), [(FD_CUSTOMSCAN_CUSTOM_SCAN_TLIST, value), (FD_CUSTOMSCAN_CUSTOM_PRIVATE, extra)])
}
pub(crate) fn scan_children(node: NodeOpt<'_>, value: NodeOpt<'_>, extra: NodeOpt<'_>) {
    fields(
        node.as_ptr(),
        [(FD_CUSTOMSCAN_CUSTOM_PLANS, u64_p(value.as_ptr())), (FD_CUSTOMSCAN_METHODS, u64_p(extra.as_ptr()))],
    )
}
pub(crate) fn scan_flags(node: NodeOpt<'_>, value: u64, extra: u64) {
    fields(
        node.as_ptr(),
        [(FD_SCAN_SCANRELID, 0), (FD_CUSTOMSCAN_FLAGS, value), (FD_PLAN_PARALLEL_SAFE, u64::from(extra != 0))],
    )
}
pub(crate) fn scan_exprs(node: NodeOpt<'_>, value: NodeOpt<'_>) {
    field(node.as_ptr(), FD_CUSTOMSCAN_CUSTOM_EXPRS, u64_p(value.as_ptr()))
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
pub(crate) fn partition_attribute(node: NodeOpt<'_>, value: NodeOpt<'_>) {
    field(node.as_ptr(), FD_SIFTAGGRELSOURCE_PART_ATT, u64_p(value.as_ptr()))
}
pub(crate) fn source_index(node: NodeOpt<'_>, value: NodeOpt<'_>) {
    field(node.as_ptr(), FD_SIFTAGGRELSOURCE_IX, u64_p(value.as_ptr()))
}
