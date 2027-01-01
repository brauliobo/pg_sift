#[cfg(feature = "host-pg")]
pub mod cat;
#[cfg(feature = "host-pg")]
pub mod cat_ops;
#[cfg(feature = "host-pg")]
pub mod cat_walk;
#[cfg(feature = "host-pg")]
pub mod exec;
#[cfg(feature = "host-pg")]
pub mod format;
#[cfg(feature = "host-pg")]
pub mod nodes;
#[cfg(feature = "host-pg")]
pub mod store;
pub use crate::pg::p2u;
use crate::pg::planner_node;
use crate::plan::consts::LIMIT_OPTION_COUNT;
use crate::plan::host::client as ap_host;
use crate::plan::host::client::{fd_get, list_length, list_ptr, node_tags, read};
use crate::plan::host::fields::*;
use crate::plan::host::{inspect, pg};
use crate::plan::join::pg::u64_p;
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt, PgSet};
const SCOPE_AST_MAP: [u8; 62] = {
    let mut t = [0u8; 62];
    t[6] = 1;
    t[7] = 2;
    t[9] = 3;
    t[10] = 4;
    t[14] = 5;
    t[11] = 6;
    t[12] = 7;
    t[15] = 8;
    t[8] = 9;
    t[30] = 10;
    t[31] = 11;
    t[33] = 12;
    t[18] = 13;
    t[16] = 14;
    t[13] = 15;
    t[32] = 16;
    t[38] = 17;
    t[39] = 18;
    t[27] = 19;
    t[28] = 20;
    t[17] = 21;
    t[29] = 22;
    t[22] = 23;
    t[21] = 24;
    t[60] = 25;
    t[61] = 26;
    t[1] = 27;
    t[20] = 28;
    t[52] = 29;
    t[53] = 29;
    t[54] = 29;
    t[46] = 30;
    t[37] = 31;
    t[4] = 32;
    t[3] = 33;
    t[2] = 34;
    t[44] = 39;
    t[40] = 40;
    t[34] = 41;
    t[50] = 42;
    t[36] = 43;
    t[35] = 44;
    t[51] = 45;
    t[58] = 46;
    t[59] = 47;
    t[5] = 48;
    t[19] = 49;
    t
};

const SCOPE_PLAN_MAP: [u8; 32] = {
    let mut t = [0u8; 32];
    t[7] = 50;
    t[21] = 51;
    t[22] = 52;
    t[23] = 53;
    t[24] = 54;
    t[3] = 55;
    t[1] = 56;
    t[2] = 57;
    t[17] = 58;
    t[31] = 59;
    t[18] = 60;
    t[19] = 61;
    t[25] = 62;
    t[26] = 63;
    t[27] = 64;
    t[20] = 65;
    t
};

#[inline]
fn scope_code(ast: u8, plan: u8, path: u8) -> u64 {
    if let Some(&v) = SCOPE_AST_MAP.get(ast as usize)
        && v != 0
    {
        return u64::from(v);
    }
    if let Some(&v) = SCOPE_PLAN_MAP.get(plan as usize)
        && v != 0
    {
        return u64::from(v);
    }
    match path {
        10 => 35,
        20 => 36,
        11 => 37,
        _ => 38,
    }
}
#[inline]
pub fn node_tag(a: u64, b: u64) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    let (_, ast, plan, path, stripped) = node_tags(u2p(a), b == 1);
    out[1] = (stripped) as usize as u64;
    out[0] = if stripped.is_null() { 0 } else { scope_code(ast, plan, path) };
    Ok(out)
}
#[inline]
pub fn list_free(l: u64) -> Result<(), SiftError> {
    unsafe { sift_pg_base::pg::ast::list_free(u2p(l).cast()) };
    Ok(())
}
#[inline]
pub fn bms_free(b: u64) -> Result<(), SiftError> {
    if b != 0 {
        pg::bms_free(u2p(b))?;
    }
    Ok(())
}
#[inline]
pub fn variable(a: u64, c: i32) -> Result<[u64; 4], SiftError> {
    let p = crate::pg::node_ptr(a);
    Ok(if c == 0 {
        [read::var_no(p), read::var_attno(p), read::var_levelsup(p), u64_p(read::var_nulling(p))]
    } else {
        [read::var_type(p), read::var_typmod(p), read::var_collid(p), 0]
    })
}
#[inline]
pub fn constant(a: u64, c: i32) -> Result<[u64; 4], SiftError> {
    let p = crate::pg::node_ptr(a);
    let typed_p = planner_node(&p);
    Ok([
        if c == 1 { read::const_collid(typed_p) } else { read::const_isnull(typed_p) },
        read::const_type(typed_p),
        read::const_value(typed_p),
        read::const_byval(typed_p) | ((read::const_len(typed_p) & 0xffff) << 16),
    ])
}
#[inline]
pub fn query_shape(query: Query<'_>) -> [u64; 4] {
    let select = read::query_command_type(query) == 1;
    let jt = read::query_jointree(query);
    let base = select
        && read::query_has_aggs(query) == 0
        && read::query_has_window_funcs(query) == 0
        && read::query_has_target_srfs(query) == 0
        && read::query_has_modifying_cte(query) == 0
        && read::query_group_clause(query).is_null()
        && read::query_grouping_sets(query).is_null()
        && read::query_having_qual(query).is_null()
        && read::query_distinct_clause(query).is_null()
        && read::query_sort_clause(query).is_null()
        && read::query_limit_count(query).is_null()
        && read::query_limit_offset(query).is_null()
        && read::query_row_marks(query).is_null();
    let vshape = base
        && read::query_has_distinct_on(query) == 0
        && read::query_has_sub_links(query) == 0
        && read::query_has_row_security(query) == 0
        && read::query_set_operations(query).is_null()
        && read::query_cte_list(query).is_null()
        && !jt.is_null()
        && read::from_quals(planner_node(&jt.cast())).is_null();
    [
        u64::from(select) | (u64::from(vshape) << 1) | (u64::from(base) << 2),
        u64_p(read::query_rtable(query)),
        u64_p(jt),
        u64_p(read::query_target_list(query)),
    ]
}
pub fn query_fields(a: u64, c: i32) -> Result<[u64; 4], SiftError> {
    let p = crate::pg::node_ptr(a);
    let query = planner_node(&p);
    Ok(match c {
        0 => query_shape(query),
        1 => {
            let (set, ctes, having, sort) = query_clauses(query);
            [u64_p(set.as_ptr()), u64_p(ctes.as_ptr()), u64_p(having.as_ptr()), u64_p(sort.as_ptr())]
        }
        _ => query_limits(query).into(),
    })
}
#[inline]
pub fn range_entry(entry: Option<PgRef<'_, pg_type::RangeTblEntry>>) -> (u64, u64, u64) {
    let k = match read::rte_kind(entry) {
        5 => 1,
        1 => 2,
        6 => 3,
        3 => 4,
        0 => 5,
        2 => 6,
        _ => 0,
    };
    (
        k | (read::rte_lateral(entry) << 4)
            | (u64::from(!read::rte_security_quals(entry).is_null()) << 5)
            | (read::rte_self_reference(entry) << 6)
            | (read::rte_security_barrier(entry) << 8),
        match k {
            1 => u64_p(read::rte_values_lists(entry)),
            2 => u64_p(read::rte_subquery(entry)),
            _ => 0,
        },
        read::rte_ctelevelsup(entry),
    )
}
pub fn range_table(a: u64, c: i32) -> Result<[u64; 4], SiftError> {
    let p = crate::pg::node_ptr(a);
    let entry = planner_node(&p);
    Ok(match c {
        0 => {
            let (f, v, lvl) = range_entry(entry);
            [f, v, lvl, 0]
        }
        1 => [read::rte_relid(entry), read::rte_relkind(entry) & 0xFF, 0, 0],
        _ => range_details(entry).into(),
    })
}
pub fn planner_limits(root: Root<'_>) -> (u64, u64, u64, u64) {
    let security = root.map_or(0, |r| r.qual_security_level() as u64);
    let parallel = root.and_then(|r| r.glob()).is_some_and(|g| g.parallel_mode_ok());
    let size = root.map_or(0, |r| r.simple_rel_array_size() as u32);
    (
        security | (u64::from(parallel) << 32) | (u64::from(size) << 33),
        root.map_or(0, |r| r.limit_tuples().to_bits()),
        root.map_or(0, |r| u64_p(r.row_marks().as_ptr())),
        root.map_or(0, |r| u64_p(r.append_rel_list().as_ptr())),
    )
}
#[inline]
pub fn relation_shape(relation: Option<PgRef<'_, pg_type::RelOptInfo>>) -> (u64, u64, u64, u64) {
    let rok = read::relopt_reloptkind(relation);
    let rk = read::relopt_rtekind(relation);
    (
        u64::from(rok == 0)
            | (if rk == 1 {
                2
            } else if rk == 0 {
                4
            } else {
                0
            })
            | (u64::from(read::relopt_parallel(relation) != 0) << 3)
            | ((read::relopt_max_attr(relation) & 0xFFFF) << 16),
        u64_p(read::relopt_relids(relation)),
        relation.map_or(0, |v| u64_p(v.joininfo().as_ptr())),
        u64_p(read::relopt_cheapest_total_path(relation)),
    )
}
pub fn join_summary(planner: Root<'_>) -> [u64; 4] {
    let ji = read::planner_joins(planner).cast::<PgNode>();
    let iter = crate::plan::host::client::list_ptrs(ji.cast());
    let n = iter.len() as u64;
    let non_is = iter.into_iter().any(|sj| !matches!(read::special_join_type(sj), 0 | 4));
    [n, u64::from(non_is), 0, 0]
}
pub fn upper_target(
    root: PgRef<'_, pg_type::PlannerInfo>,
    kind: pg_type::UpperRelationKind,
) -> Option<PgRef<'_, pg_type::PathTarget>> {
    unsafe { PgRef::from_raw(root.upper_targets()[kind.0 as usize]) }
}
pub fn equivalence(a: u64, c: i32) -> Result<[u64; 4], SiftError> {
    let out;
    let p = u2p(a);
    if c == 0 {
        let node = crate::pg::planner_node::<pg_type::EquivalenceClass>(&p);
        let bk = u64::from(node.is_some_and(|v| v.ec_broken()));
        let hc = u64::from(node.is_some_and(|v| v.ec_has_const()));
        let hv = u64::from(node.is_some_and(|v| v.ec_has_volatile()));
        let rids = node.map_or(0, |v| u64_p(v.ec_relids().as_ptr()));
        let co = node.map_or(0, |v| v.ec_collation() as u64);
        out = [
            u64::from(bk != 0) | (u64::from(hc != 0) << 1) | (u64::from(hv != 0) << 2),
            inspect::parent_members(p)?,
            rids,
            co,
        ];
    } else if c == 1 {
        let opf =
            crate::pg::planner_node::<pg_type::EquivalenceClass>(&p).map_or(0, |v| u64_p(v.ec_opfamilies().as_ptr()));
        let ms = crate::pg::planner_node::<pg_type::EquivalenceClass>(&p).map_or(0, |v| u64_p(v.ec_members().as_ptr()));
        out = [opf, ms, 0, 0];
    } else {
        let node = crate::pg::planner_node::<pg_type::EquivalenceMember>(&p);
        let ex = node.map_or(0, |v| v.em_expr().map_or(0, |item| u64_p(item.as_ptr())));
        let ic = u64::from(node.is_some_and(|v| v.em_is_const()));
        let ich = u64::from(node.is_some_and(|v| v.em_is_child()));
        let rids = node.map_or(0, |v| u64_p(v.em_relids().as_ptr()));
        out = [ex, u64::from(ic != 0) | (u64::from(ich != 0) << 1), rids, 0];
    };
    Ok(out)
}
pub use crate::plan::host::join::u2p;
pub fn list_len(l: u64) -> Result<i32, SiftError> {
    Ok(list_length(l as *const _) as i32)
}
pub fn list_nth(l: u64, i: i32) -> Result<u64, SiftError> {
    Ok((list_ptr(l as *const _, i.into())) as usize as u64)
}
#[inline]
pub fn list_first(l: u64) -> Result<u64, SiftError> {
    list_nth(l, 0)
}
pub fn list_nth_int(l: u64, i: i32) -> Result<i32, SiftError> {
    Ok(ap_host::list_int(l as *const _, i.into()) as i32)
}
pub fn list_nth_oid(l: u64, i: i32) -> Result<u32, SiftError> {
    Ok(ap_host::list_oid(l as *const _, i.into()) as u32)
}
pub fn lappend(l: u64, v: u64) -> Result<u64, SiftError> {
    Ok((pg::append(u2p(l), u2p(v))?) as usize as u64)
}
pub fn list_concat(a: u64, b: u64) -> Result<u64, SiftError> {
    Ok((pg::concat(u2p(a), u2p(b))?) as usize as u64)
}
pub fn list_make1(a: u64) -> Result<u64, SiftError> {
    Ok((pg::list1(u2p(a))?) as usize as u64)
}
pub fn list_member(l: u64, v: u64) -> Result<bool, SiftError> {
    Ok(l != 0 && pg::list_member(u2p(l), u2p(v))? != 0)
}
pub fn lappend_oid(l: u64, v: u32) -> Result<u64, SiftError> {
    Ok((pg::append_oid(u2p(l), u64::from(v))?) as usize as u64)
}
pub fn list_member_oid(l: u64, v: u32) -> Result<bool, SiftError> {
    Ok(l != 0 && ap_host::contains_oid(l as *const _, u64::from(v)) != 0)
}
pub fn bms_is_member(x: i32, b: u64) -> Result<bool, SiftError> {
    Ok(b != 0 && ap_host::bitmap(b as *const _).member(x))
}
pub fn bms_add(b: u64, x: i32) -> Result<u64, SiftError> {
    Ok((pg::bms_add_member(u2p(b), i64::from(x))?) as usize as u64)
}
pub fn bms_overlap(a: u64, b: u64) -> Result<bool, SiftError> {
    Ok(a != 0 && b != 0 && ap_host::bitmap(a as *const _).overlaps(ap_host::bitmap(b as *const _)))
}
pub fn bms_is_subset(a: u64, b: u64) -> Result<bool, SiftError> {
    Ok(ap_host::bitmap(a as *const _).subset(ap_host::bitmap(b as *const _)))
}
pub fn bms_count(b: u64) -> Result<i32, SiftError> {
    Ok(ap_host::bitmap(b as *const _).count() as i32)
}
pub fn bms_del(b: u64, x: i32) -> Result<u64, SiftError> {
    Ok((pg::bms_del_member(u2p(b), i64::from(x))?) as usize as u64)
}
pub fn bms_copy(b: u64) -> Result<u64, SiftError> {
    Ok((pg::bms_copy(u2p(b))?) as usize as u64)
}
pub fn bms_union(a: u64, b: u64) -> Result<u64, SiftError> {
    Ok((pg::bms_union(u2p(a), u2p(b))?) as usize as u64)
}
pub fn bms_singleton(x: i32) -> Result<*mut PgNode, SiftError> {
    pg::bms_singleton(i64::from(x))
}
pub fn bms_is_empty(b: u64) -> Result<bool, SiftError> {
    Ok(b == 0)
}
pub fn bms_singleton_member(b: u64) -> Result<i32, SiftError> {
    Ok(ap_host::bitmap(b as *const _).next(-1))
}
pub fn list_concat_copy(a: u64, b: u64) -> Result<u64, SiftError> {
    Ok(u64_p(pg::concat_copy(u2p(a), u2p(b))?))
}
pub fn list_member_int(l: u64, x: i32) -> Result<bool, SiftError> {
    Ok(l != 0 && ap_host::contains_int(l as *const _, i64::from(x)) != 0)
}
pub fn list_make1_int(x: i32) -> Result<u64, SiftError> {
    Ok(u64_p(pg::int_list(i64::from(x))?))
}
pub fn expression(a: u64, b: u64, c: i32) -> Result<[u64; 4], SiftError> {
    nodes::scope_expr(a, b, c)
}
pub fn node_fields(a: u64, _: u64, c: i32) -> Result<[u64; 4], SiftError> {
    nodes::scope_node(unsafe { PgRef::from_raw(crate::pg::node_ptr(a)) }, c)
}
pub fn list_copy(l: *mut PgNode) -> Result<u64, SiftError> {
    Ok((pg::copy_list(l)?) as usize as u64)
}
pub fn lappend_int(l: *mut PgNode, v: i32) -> Result<*mut PgNode, SiftError> {
    pg::append_int(l, i64::from(v))
}
pub fn list_copy_tail(l: *mut PgNode, nskip: i32) -> Result<*mut PgNode, SiftError> {
    pg::copy_tail(l, i64::from(nskip))
}
pub fn bms_intersect(a: u64, b: PgSet<'_>) -> Result<u64, SiftError> {
    Ok(u64_p(pg::bms_intersect(u2p(a), b.as_ptr().cast())?))
}
pub fn bms_equal(a: u64, b: *mut sift_abi::PgBitmapset) -> Result<bool, SiftError> {
    Ok(ap_host::bitmap(a as *const _).equals(ap_host::bitmap(b.cast_const())))
}
pub fn query_features(query: Query<'_>) -> (u64, u64, u64, u64) {
    (
        read::query_has_aggs(query)
            | (read::query_has_window_funcs(query) << 1)
            | (read::query_has_target_srfs(query) << 2)
            | (read::query_has_row_security(query) << 3)
            | (read::query_has_distinct_on(query) << 4)
            | (read::query_has_sub_links(query) << 5)
            | (read::query_has_modifying_cte(query) << 6),
        u64_p(read::query_group_clause(query)),
        u64_p(read::query_grouping_sets(query)),
        u64_p(read::query_distinct_clause(query)),
    )
}
pub fn query_clauses(query: Query<'_>) -> (crate::pg::NodeOpt<'_>, List<'_>, crate::pg::NodeOpt<'_>, List<'_>) {
    (
        crate::pg::opt_abi(query.and_then(|q| q.set_operations())),
        query.map_or(PgListRef::NIL, |q| q.cte_list()),
        crate::pg::opt_abi(query.and_then(|q| q.having_qual())),
        query.map_or(PgListRef::NIL, |q| q.sort_clause()),
    )
}
pub fn query_limits(query: Query<'_>) -> (u64, u64, u64, u64) {
    (
        u64_p(read::query_limit_count(query)),
        u64_p(read::query_limit_offset(query)),
        u64::from(read::query_limit_option(query) == LIMIT_OPTION_COUNT),
        u64_p(read::query_row_marks(query)),
    )
}
pub fn range_details(entry: Option<PgRef<'_, pg_type::RangeTblEntry>>) -> (u64, u64, u64, u64) {
    (
        read::rte_inh(entry)
            | (u64::from(!read::rte_tablesample(entry).is_null()) << 1)
            | (read::rte_funcordinality(entry) << 2)
            | ((read::rte_jointype(entry) & 0xFFFF_FFFF) << 8),
        u64_p(read::rte_functions(entry)),
        u64_p(read::rte_ctename(entry)),
        u64_p(read::rte_joinaliasvars(entry)),
    )
}
pub fn range_relation(entry: Option<PgRef<'_, pg_type::RangeTblEntry>>) -> (u64, u64) {
    (read::rte_relid(entry), read::rte_relkind(entry) & 0xFF)
}
pub fn relation_base(relation: Option<PgRef<'_, pg_type::RelOptInfo>>) -> (u64, u64, u64, u64) {
    (
        read::relopt_relid(relation),
        relation.map_or(0, |v| u64_p(v.baserestrictinfo().as_ptr())),
        u64_p(read::relopt_lateral_relids(relation)),
        read::relopt_eclass(relation),
    )
}
type Root<'a> = Option<PgRef<'a, pg_type::PlannerInfo>>;
pub(super) type Query<'a> = Option<PgRef<'a, pg_type::Query>>;
type List<'a> = PgListRef<'a, pg_type::Node>;
pub fn planner_query(root: Root<'_>) -> (Query<'_>, PgSet<'_>, List<'_>, Root<'_>) {
    (
        root.and_then(|p| p.parse()),
        root.map_or(PgSet::EMPTY, |p| p.all_baserels()),
        root.map_or(PgListRef::NIL, |p| p.processed_group_clause()),
        root.and_then(|p| p.parent_root()),
    )
}
pub fn relation_paths(relation: Option<PgRef<'_, pg_type::RelOptInfo>>) -> (u64, u64, u64, u64) {
    (
        u64_p(read::relopt_reltarget(relation)),
        relation.map_or(0, |rel| u64_p(crate::plan::host::pg::RelationPaths::new(rel).paths().as_ptr())),
        relation.map_or(0, |v| u64_p(v.notnullattnums().as_ptr())),
        read::relopt_tuples(relation),
    )
}
pub fn relation_size(relation: Option<PgRef<'_, pg_type::RelOptInfo>>) -> [u64; 4] {
    [
        read::relopt_rows(relation),
        read::relopt_pages(relation),
        u64_p(read::relopt_indexlist(relation)),
        relation.map_or(0, |v| v.subroot().map_or(0, |item| u64_p(item.as_ptr()))),
    ]
}
pub fn planner_join_info(planner: Root<'_>) -> (u64, u64) {
    (u64_p(read::planner_classes(planner)), u64_p(read::planner_joins(planner)))
}

use sift_pg_sys::pg as pg_type;
