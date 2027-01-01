use crate::plan::fields::{Child, child};

use super::*;
use crate::pg::{NodeOpt, p2u};
use crate::plan::consts::{LIMIT_OPTION_COUNT, LIMIT_OPTION_WITH_TIES};
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_sys::pg as pg_type;
use sift_pg_sys::pg::{Path, PlannerInfo, Query, RelOptInfo};

macro_rules! child_words {
    ($($child:expr),+ $(,)?) => {
        [$(Child::node_opt($child)),+].map(|node| p2u(node.as_ptr()))
    };
}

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
        | (u64::from(crate::plan::fields::has_group_rte(n)) << 23);
    let [a, b, c] = child_words!(n.rtable(), n.jointree(), n.target_list());
    [flags, a, b, c]
}

pub(crate) fn dependencies(node: Option<PgRef<'_, Query>>) -> [u64; 4] {
    let Some(n) = node else { return [0; 4] };
    [
        n.cte_list().as_ptr() as u64,
        n.window_clause().as_ptr() as u64,
        n.rteperminfos().as_ptr() as u64,
        n.query_id() as u64,
    ]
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
    let name = r.alias().and_then(|a| a.aliasname());
    child_words!(r.subquery(), r.ctename(), name, r.values_lists())
}
pub(crate) fn rte_join(entry: Entry<'_>) -> [u64; 4] {
    let Some(r) = entry else { return [0; 4] };
    let groups = crate::plan::fields::group_expressions(crate::pg::opt_abi(entry));
    let [aliases, functions, groups] = child_words!(r.joinaliasvars(), r.functions(), groups);
    [aliases, functions, groups, pl_jc(u64::from(r.jointype().0))]
}
pub(crate) fn column_names(entry: Entry<'_>) -> sift_pg_base::pg::borrow::PgListRef<'_, sift_pg_sys::pg::Node> {
    entry.and_then(|r| r.eref()).map(|a| a.colnames()).unwrap_or_default()
}
pub(crate) fn planner(node: Option<PgRef<'_, PlannerInfo>>) -> [u64; 4] {
    let Some(n) = node else { return [0; 4] };
    child_words!(n.parse(), n.parent_root(), n.processed_group_clause(), n.processed_tlist())
}

pub(crate) fn planner_global(node: Option<PgRef<'_, PlannerInfo>>) -> [u64; 4] {
    let Some(n) = node else { return [0; 4] };
    let [plans, oids] = n.glob().map_or([0; 2], |g| child_words!(g.subplans(), g.relation_oids()));
    [
        u64::from(n.simple_rel_array_size().cast_unsigned()) | (u64::from(n.num_ordered_aggs().cast_unsigned()) << 32),
        u64::from(n.has_pseudo_constant_quals()) | (u64::from(n.query_level()) << 8),
        plans,
        oids,
    ]
}

pub(crate) fn relation(node: Option<PgRef<'_, RelOptInfo>>) -> [u64; 4] {
    let Some(n) = node else { return [0; 4] };
    let flags = inspect::rel_flags(n);
    let id = u64::from(n.relid())
        | (u64::from(n.reloptkind().0) << 16)
        | (u64::from(n.rtekind().0) << 24)
        | (u64::from(n.max_attr().cast_unsigned()) << 32)
        | ((flags & 3) << 48);
    let [a, b, c] = child_words!(n.relids(), n.notnullattnums(), n.baserestrictinfo());
    [id, a, b, c]
}

pub(crate) fn relation_cost(node: Option<PgRef<'_, RelOptInfo>>) -> [u64; 4] {
    let Some(n) = node else { return [0; 4] };
    let (startup, per_tuple) = n.reltarget().map_or((0, 0), |t| {
        let cost = t.cost();
        (cost.startup.to_bits(), cost.per_tuple.to_bits())
    });
    [n.rows().to_bits(), n.tuples().to_bits(), startup, per_tuple]
}

pub(crate) fn path(node: Option<PgRef<'_, Path>>) -> [u64; 4] {
    let Some(n) = node else { return [1 << 18, 0, 0, 0] };
    let flags = u64::from(n.pathtype().0)
        | (u64::from(n.parallel_aware()) << 16)
        | (u64::from(n.parallel_safe()) << 17)
        | (u64::from(n.param_info().is_none()) << 18);
    let [a, b, c] = child_words!(n.parent(), n.pathtarget(), n.pathkeys());
    [flags, a, b, c]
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
        10 => node.and_then(|n| n.cast::<pg_type::CustomPath>()).map_or([0; 4], |c| {
            let [paths, private] = child_words!(c.custom_paths(), c.custom_private());
            [paths, p2u(c.methods()), private, u64::from(c.flags())]
        }),
        11..=13 => node.and_then(|n| n.cast::<pg_type::JoinPath>()).map_or([0; 4], |j| {
            let [outer, inner] = child_words!(j.outerjoinpath(), j.innerjoinpath());
            [outer, inner, 0, 0]
        }),
        14 => [child!(&p, AppendPath, subpaths).as_ptr() as u64, 0, 0, 0],
        15 => [child!(&p, MergeAppendPath, subpaths).as_ptr() as u64, 0, 0, 0],
        17 | 19 | 21 | 22 | 24..=26 => [p2u(node.and_then(|n| n.whole_input()).as_ptr()), 0, 0, 0],
        18 => [child!(&p, MemoizePath, subpath).as_ptr() as u64, 0, 0, 0],
        8 => [child!(&p, SubqueryScanPath, subpath).as_ptr() as u64, 0, 0, 0],
        36 => [child!(&p, LimitPath, subpath).as_ptr() as u64, 0, 0, 0],
        34 => [child!(&p, LockRowsPath, subpath).as_ptr() as u64, 0, 0, 0],
        28 => node
            .and_then(|n| n.cast::<pg_type::AggPath>())
            .map_or([0; 4], |a| [p2u(a.subpath().as_ptr()), a.num_groups().to_bits(), 0, 0]),
        29 => node.and_then(|n| n.cast::<pg_type::GroupingSetsPath>()).map_or([0; 4], |g| {
            let [path, rollups] = child_words!(g.subpath(), g.rollups());
            [path, u64::from(g.aggstrategy().0), rollups, 0]
        }),
        31 => node.and_then(|n| n.cast::<pg_type::WindowAggPath>()).map_or([0; 4], |w| {
            let [path, clause] = child_words!(w.subpath(), w.winclause());
            [path, clause, 0, 0]
        }),
        _ => [0; 4],
    }
}

pub(crate) fn attribute(root: NodeOpt<'_>, index: u64) -> u64 {
    let attr = inspect::relation_attr(root.as_ptr(), index as i64);
    attr.ty | ((attr.typmod & 0xFFFF_FFFF) << 32)
}
pub(crate) fn grouping(node: Option<PgRef<'_, Query>>) -> [u64; 4] {
    let Some(n) = node else { return [0; 4] };
    child_words!(n.group_clause(), n.grouping_sets(), n.having_qual(), n.set_operations())
}
pub(crate) fn ordering(node: Option<PgRef<'_, Query>>) -> [u64; 4] {
    let Some(n) = node else { return [0; 4] };
    child_words!(n.distinct_clause(), n.sort_clause(), n.limit_count(), n.limit_offset())
}
pub(crate) use inspect::upper_target;
