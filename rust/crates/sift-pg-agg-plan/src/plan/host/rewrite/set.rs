#![cfg(feature = "host-pg")]
use super::u2p;
use crate::plan::host::client::field_pointer;
use crate::plan::host::client::{fd_set, fd_set_batch};
use crate::plan::host::fields::*;
use crate::plan::host::rewrite::throwing as ops;
use core::ptr;

fn field(node: u64, id: u16, value: u64) {
    fd_set(u2p(node), id, value);
}
fn fields<const N: usize>(node: u64, values: [(u16, u64); N]) {
    fd_set_batch(u2p(node), values);
}

pub(crate) fn query_quals(node: u64, value: u64) {
    let jt = field_pointer(u2p(node), FD_QUERY_JOINTREE);
    fd_set(jt, FD_FROMEXPR_QUALS, value);
}

pub(crate) fn having(node: u64, value: u64) {
    field(node, FD_QUERY_HAVINGQUAL, value)
}

pub(crate) fn target_list(node: u64, value: u64) {
    field(node, FD_QUERY_TARGETLIST, value)
}

pub(crate) fn set_operations(node: u64, value: u64) {
    field(node, FD_QUERY_SETOPERATIONS, value)
}

pub(crate) fn rtable(node: u64, value: u64) {
    field(node, FD_QUERY_RTABLE, value)
}

pub(crate) fn has_aggs(node: u64, value: u64) {
    field(node, FD_QUERY_HASAGGS, u64::from(value != 0))
}

pub(crate) fn has_sublinks(node: u64, value: u64) {
    field(node, FD_QUERY_HASSUBLINKS, u64::from(value != 0))
}

pub(crate) fn has_group_rte(node: u64, value: u64) {
    field(node, FD_QUERY_HASGROUPRTE, u64::from(value != 0))
}

pub(crate) fn can_set_tag(node: u64, value: u64) {
    field(node, FD_QUERY_CANSETTAG, u64::from(value != 0))
}

pub(crate) fn command_type(node: u64, value: u64) {
    field(node, FD_QUERY_COMMANDTYPE, value)
}

pub(crate) fn from_list(node: u64, value: u64) {
    let jt = field_pointer(u2p(node), FD_QUERY_JOINTREE);
    fd_set(jt, FD_FROMEXPR_FROMLIST, value);
}

pub(crate) fn group_clause(node: u64, value: u64) {
    field(node, FD_QUERY_GROUPCLAUSE, value)
}

pub(crate) fn distinct_clause(node: u64, value: u64) {
    field(node, FD_QUERY_DISTINCTCLAUSE, value)
}

pub(crate) fn cte_list(node: u64, value: u64) {
    field(node, FD_QUERY_CTELIST, value)
}

pub(crate) fn jointree(node: u64, value: u64) {
    field(node, FD_QUERY_JOINTREE, value)
}

pub(crate) fn permissions(node: u64, value: u64) {
    field(node, FD_QUERY_RTEPERMINFOS, value)
}

pub(crate) fn statement(node: u64, value: u64, extra: u64) {
    fields(
        node,
        [
            (FD_QUERY_QUERYID, value),
            (FD_QUERY_STMT_LOCATION, extra & 0xffff_ffff),
            (FD_QUERY_STMT_LEN, extra >> 32),
        ],
    )
}

pub(crate) fn source(node: u64, value: u64) {
    field(node, FD_QUERY_QUERYSOURCE, value)
}

pub(crate) fn replace_query(node: u64, value: u64) {
    let qsz = sift_pg_sys::pg_layout().size_query;
    unsafe { ptr::copy_nonoverlapping(u2p(value).cast::<u8>(), u2p(node).cast::<u8>(), qsz) };
}

pub(crate) fn rte_kind(node: u64, value: u64) {
    let rk = match value {
        1 => 0,
        2 => 1,
        3 => 2,
        4 => 3,
        5 => 5,
        6 => 6,
        _ => 8,
    };
    field(node, FD_RANGETBLENTRY_RTEKIND, rk);
}

pub(crate) fn subquery(node: u64, value: u64) {
    field(node, FD_RANGETBLENTRY_SUBQUERY, value)
}

pub(crate) fn group_exprs(node: u64, value: u64) {
    field(node, FD_RANGETBLENTRY_GROUPEXPRS, value)
}

pub(crate) fn cte_name(node: u64, value: u64) {
    field(node, FD_RANGETBLENTRY_CTENAME, value)
}

pub(crate) fn cte_reference(node: u64, value: u64, extra: u64) {
    fields(
        node,
        [
            (FD_RANGETBLENTRY_CTELEVELSUP, value),
            (FD_RANGETBLENTRY_SELF_REFERENCE, u64::from(extra != 0)),
        ],
    )
}

pub(crate) fn rte_flags(node: u64, value: u64, extra: u64) {
    fields(
        node,
        [
            (FD_RANGETBLENTRY_LATERAL, u64::from(value != 0)),
            (FD_RANGETBLENTRY_INFROMCL, u64::from(extra != 0)),
        ],
    )
}

pub(crate) fn join_type(node: u64, value: u64) {
    field(
        node,
        FD_RANGETBLENTRY_JOINTYPE,
        match value {
            0 => 0,
            1 => 1,
            2 => 2,
            _ => 3,
        },
    )
}

pub(crate) fn alias(node: u64, value: u64) {
    field(node, FD_RANGETBLENTRY_ALIAS, value)
}

pub(crate) fn eref(node: u64, value: u64) {
    field(node, FD_RANGETBLENTRY_EREF, value)
}

pub(crate) fn alias_columns(node: u64, value: u64, extra: u64) {
    let al = field_pointer(
        u2p(node),
        if extra == 0 {
            FD_RANGETBLENTRY_EREF
        } else {
            FD_RANGETBLENTRY_ALIAS
        },
    );
    if !al.is_null() {
        fd_set(al, FD_ALIAS_COLNAMES, value);
    }
}

pub(crate) fn column_types(node: u64, value: u64, extra: u64) {
    fields(
        node,
        [
            (FD_RANGETBLENTRY_COLTYPES, value),
            (FD_RANGETBLENTRY_COLTYPMODS, extra),
        ],
    )
}

pub(crate) fn column_values(node: u64, value: u64, extra: u64) {
    fields(
        node,
        [
            (FD_RANGETBLENTRY_COLCOLLATIONS, value),
            (FD_RANGETBLENTRY_VALUES_LISTS, extra),
        ],
    )
}

pub(crate) fn join_alias_vars(node: u64, value: u64, extra: u64) {
    field(node, FD_RANGETBLENTRY_JOINALIASVARS, value);
    if extra != u64::MAX {
        field(node, FD_RANGETBLENTRY_JOINRIGHTCOLS, extra);
    }
}

pub(crate) fn join_columns(node: u64, value: u64, extra: u64) {
    fields(
        node,
        [
            (FD_RANGETBLENTRY_JOINLEFTCOLS, value),
            (FD_RANGETBLENTRY_JOIN_USING_ALIAS, extra),
        ],
    )
}

pub(crate) fn functions(node: u64, value: u64, extra: u64) {
    fields(
        node,
        [
            (FD_RANGETBLENTRY_FUNCTIONS, value),
            (FD_RANGETBLENTRY_PERMINFOINDEX, extra),
        ],
    )
}

pub(crate) fn sublink_type(node: u64, value: u64) {
    field(
        node,
        FD_SUBLINK_SUBLINKTYPE,
        match value {
            0 => 0,
            1 => 1,
            2 => 2,
            3 => 4,
            _ => u64::from(crate::abi::consts::ARRAY_SUBLINK),
        },
    )
}

pub(crate) fn sublink_body(node: u64, value: u64, extra: u64) {
    fields(
        node,
        [(FD_SUBLINK_SUBSELECT, value), (FD_SUBLINK_TESTEXPR, extra)],
    )
}

pub(crate) fn sublink_location(node: u64, value: u64) {
    field(node, FD_SUBLINK_LOCATION, value)
}

pub(crate) fn operator_name(node: u64, value: u64) {
    field(node, FD_SUBLINK_OPERNAME, value)
}

pub(crate) fn cte_query(node: u64, value: u64) {
    field(node, FD_COMMONTABLEEXPR_CTEQUERY, value)
}

pub(crate) fn cte_refs(node: u64, value: u64) {
    field(node, FD_COMMONTABLEEXPR_CTEREFCOUNT, value)
}

pub(crate) fn cte_identity(node: u64, value: u64, extra: u64) {
    fields(
        node,
        [
            (FD_COMMONTABLEEXPR_CTENAME, value),
            (FD_COMMONTABLEEXPR_LOCATION, extra),
        ],
    )
}

pub(crate) fn materialization(node: u64, value: u64) {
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

pub(crate) fn agg_filter(node: u64, value: u64) {
    field(node, FD_AGGREF_AGGFILTER, value)
}

pub(crate) fn agg_args(node: u64, value: u64) {
    field(node, FD_AGGREF_ARGS, value)
}

pub(crate) fn agg_numbers(node: u64, value: u64, extra: u64) {
    fields(
        node,
        [(FD_AGGREF_AGGNO, value), (FD_AGGREF_AGGTRANSNO, extra)],
    )
}

pub(crate) fn agg_function(node: u64, value: u64, extra: u64) {
    fields(
        node,
        [(FD_AGGREF_AGGFNOID, value), (FD_AGGREF_AGGTYPE, extra)],
    )
}

pub(crate) fn agg_types(node: u64, value: u64, extra: u64) {
    fields(
        node,
        [
            (FD_AGGREF_AGGARGTYPES, value),
            (FD_AGGREF_AGGDISTINCT, extra),
        ],
    )
}

pub(crate) fn agg_collations(node: u64, value: u64, extra: u64) {
    fields(
        node,
        [(FD_AGGREF_AGGCOLLID, value), (FD_AGGREF_INPUTCOLLID, extra)],
    )
}

pub(crate) fn agg_transition(node: u64, value: u64, extra: u64) {
    if value != u64::MAX {
        field(node, FD_AGGREF_AGGTRANSTYPE, value);
    }
    field(node, FD_AGGREF_AGGSTAR, u64::from(extra != 0));
}

pub(crate) fn agg_location(node: u64, value: u64, extra: u64) {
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

pub(crate) fn direct_args(node: u64, value: u64) {
    field(node, FD_AGGREF_AGGDIRECTARGS, value)
}

pub(crate) fn var_nulling(node: u64, value: u64) {
    field(node, FD_VAR_VARNULLINGRELS, value)
}

pub(crate) fn var_source(node: u64, value: u64, extra: u64) {
    fields(node, [(FD_VAR_VARNO, value), (FD_VAR_VARATTNO, extra)])
}

pub(crate) fn var_syntax(node: u64, value: u64, extra: u64) {
    fields(
        node,
        [(FD_VAR_VARNOSYN, value), (FD_VAR_VARATTNOSYN, extra)],
    )
}

pub(crate) fn var_level(node: u64, value: u64, extra: u64) {
    fields(
        node,
        [(FD_VAR_VARLEVELSUP, value), (FD_VAR_LOCATION, extra)],
    )
}

pub(crate) fn var_type(node: u64, value: u64, extra: u64) {
    fields(
        node,
        [
            (FD_VAR_VARTYPE, value),
            (FD_VAR_VARTYPMOD, extra & 0xffff_ffff),
            (FD_VAR_VARCOLLID, extra >> 32),
        ],
    )
}

pub(crate) fn placeholder(node: u64, nulling_rels: u64, value: u64) {
    field(node, FD_PLACEHOLDERVAR_PHNULLINGRELS, nulling_rels);
    if value != 0 {
        field(node, FD_PLACEHOLDERVAR_PHEXPR, value);
    }
}

pub(crate) fn from_quals(node: u64, value: u64) {
    field(node, FD_FROMEXPR_QUALS, value)
}

pub(crate) fn from_items(node: u64, value: u64) {
    field(node, FD_FROMEXPR_FROMLIST, value)
}

pub(crate) fn join_quals(node: u64, value: u64) {
    field(node, FD_JOINEXPR_QUALS, value)
}

pub(crate) fn join_args(node: u64, value: u64, extra: u64) {
    fields(node, [(FD_JOINEXPR_LARG, value), (FD_JOINEXPR_RARG, extra)])
}

pub(crate) fn join_identity(node: u64, value: u64, extra: u64) {
    fields(
        node,
        [
            (FD_JOINEXPR_JOINTYPE, value.min(3)),
            (FD_JOINEXPR_RTINDEX, extra),
        ],
    )
}

pub(crate) fn range_index(node: u64, value: u64) {
    field(node, FD_RANGETBLREF_RTINDEX, value)
}

pub(crate) fn target_expr(node: u64, value: u64) {
    field(node, FD_TARGETENTRY_EXPR, value)
}

pub(crate) fn target_position(node: u64, value: u64, extra: u64) {
    fields(
        node,
        [
            (FD_TARGETENTRY_RESNO, value),
            (FD_TARGETENTRY_RESSORTGROUPREF, extra),
        ],
    )
}

pub(crate) fn boolean_arg(node: u64, value: u64) {
    field(node, FD_BOOLEANTEST_ARG, value)
}

pub(crate) fn case_results(node: u64, value: u64, extra: u64) {
    fields(
        node,
        [(FD_CASEEXPR_ARG, value), (FD_CASEEXPR_DEFRESULT, extra)],
    )
}

pub(crate) fn when_results(node: u64, value: u64, extra: u64) {
    fields(
        node,
        [(FD_CASEWHEN_EXPR, value), (FD_CASEWHEN_RESULT, extra)],
    )
}

pub(crate) fn operator_args(node: u64, value: u64, extra: u64) {
    field(node, FD_OPEXPR_ARGS, value);
    if extra != 0 {
        field(node, FD_OPEXPR_OPNO, extra);
    }
}

pub(crate) fn operator_function(node: u64, value: u64) {
    field(node, FD_OPEXPR_OPFUNCID, value)
}

pub(crate) fn distinct_tag(node: u64) {
    ops::set_distinct_tag(u2p(node))
}

pub(crate) fn null_arg(node: u64, value: u64) {
    field(node, FD_NULLTEST_ARG, value)
}

pub(crate) fn array_args(node: u64, value: u64) {
    field(node, FD_SCALARARRAYOPEXPR_ARGS, value)
}

pub(crate) fn set_types(node: u64, value: u64, extra: u64) {
    fields(
        node,
        [
            (FD_SETOPERATIONSTMT_COLTYPES, value),
            (FD_SETOPERATIONSTMT_COLTYPMODS, extra),
        ],
    )
}

pub(crate) fn set_collations(node: u64, value: u64) {
    field(node, FD_SETOPERATIONSTMT_COLCOLLATIONS, value)
}

pub(crate) fn range_function(node: u64, value: u64) {
    field(node, FD_RANGETBLFUNCTION_FUNCEXPR, value)
}

pub(crate) fn sort_operators(node: u64, value: u64, extra: u64) {
    fields(
        node,
        [
            (FD_SORTGROUPCLAUSE_TLESORTGROUPREF, value),
            (FD_SORTGROUPCLAUSE_EQOP, extra & 0xffff_ffff),
            (FD_SORTGROUPCLAUSE_SORTOP, extra >> 32),
        ],
    )
}

pub(crate) fn hashable(node: u64, value: u64) {
    field(node, FD_SORTGROUPCLAUSE_HASHABLE, u64::from(value != 0))
}

pub(crate) fn coalesce_args(node: u64, value: u64) {
    field(node, FD_COALESCEEXPR_ARGS, value)
}

pub(crate) fn boolean_args(node: u64, value: u64) {
    field(node, FD_BOOLEXPR_ARGS, value)
}

pub(crate) fn row_args(node: u64, value: u64, extra: u64) {
    fields(
        node,
        [
            (FD_ROWCOMPAREEXPR_LARGS, value),
            (FD_ROWCOMPAREEXPR_RARGS, extra),
        ],
    )
}

pub(crate) fn json_input(node: u64, value: u64, extra: u64) {
    fields(
        node,
        [
            (FD_JSONEXPR_FORMATTED_EXPR, value),
            (FD_JSONEXPR_PATH_SPEC, extra),
        ],
    )
}

pub(crate) fn json_defaults(node: u64, value: u64, extra: u64) {
    field(node, FD_JSONEXPR_PASSING_VALUES, value);
    if extra != 0 {
        field(node, FD_JSONEXPR_ON_EMPTY, extra);
    }
}

pub(crate) fn json_error(node: u64, value: u64) {
    field(node, FD_JSONEXPR_ON_ERROR, value)
}

pub(crate) fn behavior_expr(node: u64, value: u64) {
    field(node, FD_JSONBEHAVIOR_EXPR, value)
}

pub(crate) fn case_type(node: u64, value: u64, extra: u64) {
    fields(
        node,
        [
            (FD_CASEEXPR_CASETYPE, value),
            (FD_CASEEXPR_CASECOLLID, extra & 0xffff_ffff),
            (FD_CASEEXPR_LOCATION, extra >> 32),
        ],
    )
}

pub(crate) fn case_args(node: u64, value: u64) {
    field(node, FD_CASEEXPR_ARGS, value)
}

pub(crate) fn when_location(node: u64, value: u64) {
    field(node, FD_CASEWHEN_LOCATION, value)
}

pub(crate) fn null_test(node: u64, value: u64, extra: u64) {
    fields(
        node,
        [
            (FD_NULLTEST_NULLTESTTYPE, u64::from(value != 0)),
            (FD_NULLTEST_LOCATION, extra),
        ],
    )
}

pub(crate) fn boolean_test(node: u64, value: u64) {
    fields(
        node,
        [
            (FD_BOOLEANTEST_BOOLTESTTYPE, value),
            (FD_BOOLEANTEST_LOCATION, (-1i64) as u64),
        ],
    )
}

pub(crate) fn coalesce_type(node: u64, value: u64, extra: u64) {
    fields(
        node,
        [
            (FD_COALESCEEXPR_COALESCETYPE, value),
            (FD_COALESCEEXPR_COALESCECOLLID, extra),
            (FD_COALESCEEXPR_LOCATION, (-1i64) as u64),
        ],
    )
}

pub(crate) fn param(node: u64, value: u64, extra: u64) {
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

pub(crate) fn param_collation(node: u64, value: u64) {
    field(node, FD_PARAM_PARAMCOLLID, value)
}

pub(crate) fn array_operator(node: u64, value: u64, extra: u64) {
    fields(
        node,
        [
            (FD_SCALARARRAYOPEXPR_OPNO, value),
            (FD_SCALARARRAYOPEXPR_OPFUNCID, extra & 0xFFFF_FFFF),
            (FD_SCALARARRAYOPEXPR_INPUTCOLLID, extra >> 32),
            (FD_SCALARARRAYOPEXPR_USEOR, 1),
        ],
    );
    field(node, FD_SCALARARRAYOPEXPR_LOCATION, (-1i64) as u64);
}

pub(crate) fn rel_target(node: u64, value: u64) {
    field(node, FD_RELOPTINFO_RELTARGET, value)
}

pub(crate) fn paths(node: u64, value: u64, extra: u64) {
    field(node, FD_RELOPTINFO_PATHLIST, value);
    if extra != 0 {
        fields(
            node,
            [
                (FD_RELOPTINFO_CHEAPEST_STARTUP_PATH, 0),
                (FD_RELOPTINFO_CHEAPEST_TOTAL_PATH, 0),
            ],
        );
    }
}

pub(crate) fn index_expressions(node: u64, value: u64, extra: u64) {
    fields(
        node,
        [
            (FD_INDEXOPTINFO_INDPRED, value),
            (FD_INDEXOPTINFO_INDEXPRS, extra),
        ],
    )
}

pub(crate) fn index_keys(node: u64, value: u64) {
    field(node, FD_INDEXOPTINFO_INDEXKEYS, value)
}

pub(crate) fn path_parent(node: u64, value: u64, extra: u64) {
    field(node, FD_PATH_PARENT, value);
    if extra != 0 {
        field(node, FD_PATH_PATHTARGET, extra);
    }
}

pub(crate) fn path_keys(node: u64, value: u64, extra: u64) {
    field(node, FD_PATH_PATHKEYS, value);
    if extra != 0 {
        field(node, FD_PATH_ROWS, extra);
    }
}

pub(crate) fn path_cost(node: u64, value: u64, extra: u64) {
    fields(
        node,
        [(FD_PATH_STARTUP_COST, value), (FD_PATH_TOTAL_COST, extra)],
    )
}

pub(crate) fn parallelism(node: u64, value: u64, extra: u64) {
    fields(
        node,
        [
            (FD_PATH_PARALLEL_AWARE, u64::from((value & 1) != 0)),
            (FD_PATH_PARALLEL_SAFE, u64::from((value & 2) != 0)),
            (FD_PATH_PARALLEL_WORKERS, extra),
        ],
    )
}

pub(crate) fn custom_private(node: u64, value: u64) {
    field(node, FD_CUSTOMPATH_CUSTOM_PRIVATE, value)
}

pub(crate) fn window_child(node: u64, value: u64) {
    field(node, FD_WINDOWAGGPATH_SUBPATH, value)
}

pub(crate) fn relation_oids(node: u64, value: u64) {
    let glob = field_pointer(u2p(node), FD_PLANNERINFO_GLOB);
    fd_set(glob, FD_PLANNERGLOBAL_RELATIONOIDS, value);
}

pub(crate) fn target_exprs(node: u64, value: u64) {
    field(node, FD_PATHTARGET_EXPRS, value)
}

pub(crate) fn plan_output(node: u64, value: u64, extra: u64) {
    fields(node, [(FD_PLAN_TARGETLIST, value), (FD_PLAN_QUAL, extra)])
}

pub(crate) fn scan_output(node: u64, value: u64, extra: u64) {
    fields(
        node,
        [
            (FD_CUSTOMSCAN_CUSTOM_SCAN_TLIST, value),
            (FD_CUSTOMSCAN_CUSTOM_PRIVATE, extra),
        ],
    )
}

pub(crate) fn scan_children(node: u64, value: u64, extra: u64) {
    fields(
        node,
        [
            (FD_CUSTOMSCAN_CUSTOM_PLANS, value),
            (FD_CUSTOMSCAN_METHODS, extra),
        ],
    )
}

pub(crate) fn scan_flags(node: u64, value: u64, extra: u64) {
    fields(
        node,
        [
            (FD_SCAN_SCANRELID, 0),
            (FD_CUSTOMSCAN_FLAGS, value),
            (FD_PLAN_PARALLEL_SAFE, u64::from(extra != 0)),
        ],
    )
}

pub(crate) fn scan_exprs(node: u64, value: u64) {
    field(node, FD_CUSTOMSCAN_CUSTOM_EXPRS, value)
}

pub(crate) fn custom_path(node: u64, value: u64, extra: u64) {
    ops::set_custom_path_init(u2p(node), value, extra);
}

pub(crate) fn partition_attribute(node: u64, value: u64) {
    field(node, FD_SIFTAGGRELSOURCE_PART_ATT, value)
}

pub(crate) fn source_index(node: u64, value: u64) {
    field(node, FD_SIFTAGGRELSOURCE_IX, value)
}
