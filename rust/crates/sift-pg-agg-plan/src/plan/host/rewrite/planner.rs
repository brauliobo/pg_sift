use super::*;
use crate::pg::NodeOpt;
use crate::pg::p2u;
use crate::plan::consts::{LIMIT_OPTION_COUNT, LIMIT_OPTION_WITH_TIES};
use core::ptr;
use sift_abi::PgNode;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_sys::pg::{Path, PlannerInfo, Query, RelOptInfo};

pub(crate) fn query(node: Option<PgRef<'_, Query>>) -> [u64; 4] {
    let Some(n) = node else {
        return [u64::from(LIMIT_OPTION_COUNT == 0) << 18 | u64::from(LIMIT_OPTION_WITH_TIES == 0) << 19, 0, 0, 0];
    };
    let flags = u64::from(n.command_type().0 == 1)
        | (u64::from(n.has_aggs()) << 1)
        | (u64::from(n.has_sub_links()) << 2)
        | (u64::from(n.has_window_funcs()) << 3)
        | (u64::from(n.has_target_srfs()) << 4)
        | (u64::from(n.has_distinct_on()) << 5)
        | (u64::from(n.has_modifying_cte()) << 6)
        | (u64::from(n.has_row_security()) << 7)
        | (u64::from(n.set_operations().is_some()) << 8)
        | (u64::from(!n.group_clause().is_empty()) << 9)
        | (u64::from(!n.grouping_sets().is_empty()) << 10)
        | (u64::from(n.having_qual().is_some()) << 11)
        | (u64::from(!n.distinct_clause().is_empty()) << 12)
        | (u64::from(!n.sort_clause().is_empty()) << 13)
        | (u64::from(n.limit_count().is_some()) << 14)
        | (u64::from(n.limit_offset().is_some()) << 15)
        | (u64::from(!n.cte_list().is_empty()) << 16)
        | (u64::from(!n.row_marks().is_empty()) << 17)
        | (u64::from(u64::from(n.limit_option().0) == LIMIT_OPTION_COUNT) << 18)
        | (u64::from(u64::from(n.limit_option().0) == LIMIT_OPTION_WITH_TIES) << 19)
        | (u64::from(n.group_distinct()) << 20)
        | (u64::from(n.can_set_tag()) << 21)
        | (u64::from(!n.rteperminfos().is_empty()) << 22)
        | (u64::from(fd_get(n.as_ptr().cast(), FD_QUERY_HASGROUPRTE) != 0) << 23);
    [flags, p2u(n.rtable().as_ptr()), p2u(n.jointree().as_ptr()), p2u(n.target_list().as_ptr())]
}

pub(crate) fn dependencies(node: Option<PgRef<'_, Query>>) -> [u64; 4] {
    fd_batch(node.as_ptr().cast(), [FD_QUERY_CTELIST, FD_QUERY_WINDOWCLAUSE, FD_QUERY_RTEPERMINFOS, FD_QUERY_QUERYID])
}

pub(crate) fn statement(node: Option<PgRef<'_, Query>>) -> [u64; 4] {
    let Some(n) = node else { return [0; 4] };
    [u64::from(n.query_source().0), n.stmt_location() as u64, n.stmt_len() as u64, 0]
}

use sift_pg_sys::pg::RangeTblEntry;
type Entry<'a> = Option<PgRef<'a, RangeTblEntry>>;

pub(crate) fn rte(entry: Entry<'_>) -> [u64; 4] {
    let Some(r) = entry else { return [1, 0, 0, 0] };
    let kind = match r.rtekind().0 {
        k if k as i32 == sift_pg_sys::pg_layout().sift_rte_group => 7,
        k @ 0..=3 => u64::from(k) + 1,
        k @ (5 | 6) => u64::from(k),
        _ => 0,
    };
    let flags = kind
        | (u64::from(r.relkind() as u8) << 8)
        | (u64::from(r.inh()) << 16)
        | (u64::from(r.lateral()) << 17)
        | (u64::from(r.security_barrier()) << 18)
        | (u64::from(r.self_reference()) << 19)
        | (u64::from(r.tablesample().is_some()) << 20)
        | (u64::from(!r.security_quals().is_empty()) << 21)
        | (u64::from(r.in_from_cl()) << 22)
        | (u64::from(r.funcordinality()) << 23);
    [flags, u64::from(r.relid()), u64::from(r.ctelevelsup()), u64::from(r.perminfoindex())]
}

pub(crate) fn rte_source(entry: Entry<'_>) -> [u64; 4] {
    let Some(r) = entry else { return [0; 4] };
    let p = r.as_ptr().cast();
    let [subquery, cte, values] =
        fd_batch(p, [FD_RANGETBLENTRY_SUBQUERY, FD_RANGETBLENTRY_CTENAME, FD_RANGETBLENTRY_VALUES_LISTS]);
    let name = r.alias().map_or(0, |a| fd_get(a.as_ptr().cast(), FD_ALIAS_ALIASNAME));
    [subquery, cte, name, values]
}
pub(crate) fn rte_join(entry: Entry<'_>) -> [u64; 4] {
    let Some(r) = entry else { return [0; 4] };
    let [aliases, funcs, groups] = fd_batch(
        r.as_ptr().cast(),
        [FD_RANGETBLENTRY_JOINALIASVARS, FD_RANGETBLENTRY_FUNCTIONS, FD_RANGETBLENTRY_GROUPEXPRS],
    );
    [aliases, funcs, groups, pl_jc(u64::from(r.jointype().0))]
}
pub(crate) fn column_names(entry: Entry<'_>) -> sift_pg_base::pg::borrow::PgListRef<'_, sift_pg_sys::pg::Node> {
    entry.and_then(|r| r.eref()).map(|a| a.colnames()).unwrap_or_default()
}
pub(crate) fn planner(node: Option<PgRef<'_, PlannerInfo>>) -> [u64; 4] {
    fd_batch(
        node.as_ptr().cast(),
        [
            FD_PLANNERINFO_PARSE,
            FD_PLANNERINFO_PARENT_ROOT,
            FD_PLANNERINFO_PROCESSED_GROUPCLAUSE,
            FD_PLANNERINFO_PROCESSED_TLIST,
        ],
    )
}

pub(crate) fn planner_global(node: Option<PgRef<'_, PlannerInfo>>) -> [u64; 4] {
    let Some(n) = node else { return [0; 4] };
    let [plans, oids] = fd_batch(n.glob().as_ptr().cast(), [FD_PLANNERGLOBAL_SUBPLANS, FD_PLANNERGLOBAL_RELATIONOIDS]);
    [
        u64::from(n.simple_rel_array_size().cast_unsigned()) | (u64::from(n.num_ordered_aggs().cast_unsigned()) << 32),
        u64::from(n.has_pseudo_constant_quals()) | (u64::from(n.query_level()) << 8),
        plans,
        oids,
    ]
}

pub(crate) fn relation(node: Option<PgRef<'_, RelOptInfo>>) -> [u64; 4] {
    let Some(n) = node else { return [0; 4] };
    let flags = inspect::rel_flags(n.as_ptr().cast());
    let id = u64::from(n.relid())
        | (u64::from(n.reloptkind().0) << 16)
        | (u64::from(n.rtekind().0) << 24)
        | (u64::from(n.max_attr().cast_unsigned()) << 32)
        | ((flags & 3) << 48);
    [id, p2u(n.relids().as_ptr()), p2u(n.notnullattnums().as_ptr()), p2u(n.baserestrictinfo().as_ptr())]
}

pub(crate) fn relation_cost(node: Option<PgRef<'_, RelOptInfo>>) -> [u64; 4] {
    let Some(n) = node else { return [0; 4] };
    let (startup, per_tuple) = n.reltarget().map_or((0, 0), |t| {
        let cost = t.cost();
        (cost.startup.to_bits(), cost.per_tuple.to_bits())
    });
    [n.rows().to_bits(), n.tuples().to_bits(), startup, per_tuple]
}

pub(crate) fn lateral_relations(a: NodeOpt<'_>) -> [*mut PgNode; 4] {
    let p = a.as_ptr().cast_const();
    let [lr, tpr] = [read::relopt_lateral_relids(a.as_ptr()), read::relopt_top_parent_relids(a.as_ptr())];
    [lr.cast(), tpr.cast(), inspect::part_count(p.cast_mut()), ptr::null_mut()]
}

pub(crate) fn path(node: Option<PgRef<'_, Path>>) -> [u64; 4] {
    let Some(n) = node else { return [1 << 18, 0, 0, 0] };
    let flags = u64::from(n.pathtype().0)
        | (u64::from(n.parallel_aware()) << 16)
        | (u64::from(n.parallel_safe()) << 17)
        | (u64::from(n.param_info().is_none()) << 18);
    let [parent, target, keys] = fd_batch(n.as_ptr().cast(), [FD_PATH_PARENT, FD_PATH_PATHTARGET, FD_PATH_PATHKEYS]);
    [flags, parent, target, keys]
}

pub(crate) fn path_cost(node: Option<PgRef<'_, Path>>) -> [u64; 4] {
    let Some(n) = node else { return [0; 4] };
    [
        n.rows().to_bits(),
        n.startup_cost().to_bits(),
        n.total_cost().to_bits(),
        n.param_info().map_or(0, |i| p2u(i.ppi_req_outer().as_ptr())),
    ]
}

pub(crate) fn path_children(node: Option<PgRef<'_, Path>>) -> [u64; 4] {
    let p = node.as_ptr().cast();
    let (_, _, _, path_tag, _) = node_tags(p, false);
    match path_tag {
        10 => fd_batch(
            p,
            [FD_CUSTOMPATH_CUSTOM_PATHS, FD_CUSTOMPATH_METHODS, FD_CUSTOMPATH_CUSTOM_PRIVATE, FD_CUSTOMPATH_FLAGS],
        ),
        11..=13 => {
            let o = fd_get(p, FD_JOINPATH_OUTERJOINPATH);
            let i = fd_get(p, FD_JOINPATH_INNERJOINPATH);
            [o, i, 0, 0]
        }
        14 => [fd_get(p, FD_APPENDPATH_SUBPATHS), 0, 0, 0],
        15 => [fd_get(p, FD_MERGEAPPENDPATH_SUBPATHS), 0, 0, 0],
        24 | 25 => [fd_get(p, FD_SORTPATH_SUBPATH), 0, 0, 0],
        22 => [fd_get(p, FD_PROJECTIONPATH_SUBPATH), 0, 0, 0],
        17 => [fd_get(p, FD_MATERIALPATH_SUBPATH), 0, 0, 0],
        18 => [fd_get(p, FD_MEMOIZEPATH_SUBPATH), 0, 0, 0],
        19 => [fd_get(p, FD_UNIQUEPATH_SUBPATH), 0, 0, 0],
        8 => [fd_get(p, FD_SUBQUERYSCANPATH_SUBPATH), 0, 0, 0],
        36 => [fd_get(p, FD_LIMITPATH_SUBPATH), 0, 0, 0],
        34 => [fd_get(p, FD_LOCKROWSPATH_SUBPATH), 0, 0, 0],
        28 => {
            let sp = fd_get(p, FD_AGGPATH_SUBPATH);
            let ng = fd_get(p, FD_AGGPATH_NUMGROUPS);
            [sp, ng, 0, 0]
        }
        26 => [fd_get(p, FD_GROUPPATH_SUBPATH), 0, 0, 0],
        29 => {
            let sp = fd_get(p, FD_GROUPINGSETSPATH_SUBPATH);
            let st = fd_get(p, FD_GROUPINGSETSPATH_AGGSTRATEGY);
            let rl = fd_get(p, FD_GROUPINGSETSPATH_ROLLUPS);
            [sp, st, rl, 0]
        }
        31 => {
            let sp = fd_get(p, FD_WINDOWAGGPATH_SUBPATH);
            let wc = fd_get(p, FD_WINDOWAGGPATH_WINCLAUSE);
            [sp, wc, 0, 0]
        }
        21 => [fd_get(p, FD_GATHERMERGEPATH_SUBPATH), 0, 0, 0],
        _ => [0; 4],
    }
}

pub(crate) fn partition_key(root: NodeOpt<'_>, index: u64) -> [u64; 4] {
    let key = inspect::part_key(root, index as i64);
    [key.exprs, key.family, key.collation, 0]
}

pub(crate) fn attribute(root: NodeOpt<'_>, index: u64) -> u64 {
    let attr = inspect::relation_attr(root.as_ptr(), index as i64);
    attr.ty | ((attr.typmod & 0xFFFF_FFFF) << 32)
}
pub(crate) fn grouping(node: Option<PgRef<'_, Query>>) -> [u64; 4] {
    fd_batch(
        node.as_ptr().cast(),
        [FD_QUERY_GROUPCLAUSE, FD_QUERY_GROUPINGSETS, FD_QUERY_HAVINGQUAL, FD_QUERY_SETOPERATIONS],
    )
}
pub(crate) fn ordering(node: Option<PgRef<'_, Query>>) -> [u64; 4] {
    fd_batch(
        node.as_ptr().cast(),
        [FD_QUERY_DISTINCTCLAUSE, FD_QUERY_SORTCLAUSE, FD_QUERY_LIMITCOUNT, FD_QUERY_LIMITOFFSET],
    )
}
pub(crate) fn relation_paths(node: Option<PgRef<'_, RelOptInfo>>) -> [*mut PgNode; 4] {
    let Some(n) = node else { return [ptr::null_mut(); 4] };
    [
        n.indexlist().as_ptr().cast(),
        n.joininfo().as_ptr().cast(),
        n.pathlist().as_ptr().cast(),
        n.cheapest_total_path().as_ptr().cast(),
    ]
}
pub(crate) use inspect::append_rel;
pub(crate) use inspect::partition_rel;
pub(crate) use inspect::upper_target;
