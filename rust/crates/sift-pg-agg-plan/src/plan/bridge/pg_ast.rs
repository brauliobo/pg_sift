use crate::pg::tagged;
use crate::pg::{NodeOpt, planner_ints, planner_node, planner_oids};
use crate::plan::cte::leaf;
use crate::plan::cte::leaf::{
    NK_FROM, NK_JOIN, NK_QUERY, NK_RTR, NK_SETOP, NK_SUBLINK, PG_CMD_SELECT, PG_CTE_MAT_ALWAYS, PG_CTE_MAT_NEVER,
    PG_JOIN_ANTI, PG_JOIN_FULL, PG_JOIN_INNER, PG_JOIN_LEFT, PG_JOIN_RIGHT, PG_JOIN_SEMI, PG_RELKIND_FOREIGN,
    PG_RELKIND_PARTITIONED, PG_RTE_CTE, PG_RTE_FUNCTION, PG_RTE_GROUP, PG_RTE_JOIN, PG_RTE_RELATION, PG_RTE_SUBQUERY,
    PG_RTE_VALUES, PG_SET_COMBINE_UNION, QTW_IGNORE_CTE_SUBQUERIES, QTW_IGNORE_RT_SUBQUERIES, node_tags,
};
use crate::plan::cte::tree::{WalkCtrl, visit_nodes};
use crate::plan::fields::field;
use crate::plan::host::client::read;
use crate::plan::host::{client, pg};
use core::ffi::c_void;
use sift_abi::PgNode;
use sift_pg_sys::pg as pg_type;

use crate::plan::cte::leaf::small_cstr_ref;
use sift_host::SiftError;
use sift_plan_ir::pg_ast::{PgAstRead, PgCteInfo, PgJoinInfo, PgQueryInfo, PgRteInfo, PgVarInfo};
#[inline]
pub fn node_kind(node: NodeOpt<'_>) -> u8 {
    let k = client::node_tags(node.as_ptr().cast(), false).1;
    if k <= 23 { k } else { 24 }
}
fn enc_jtype_u8(jt: u64) -> u8 {
    match jt {
        PG_JOIN_INNER => 0,
        PG_JOIN_LEFT => 1,
        PG_JOIN_FULL => 2,
        PG_JOIN_RIGHT => 3,
        PG_JOIN_SEMI => 4,
        PG_JOIN_ANTI => 5,
        _ => 6,
    }
}
pub(crate) fn enc_rte_kind_u8(k: u64) -> u8 {
    match k {
        PG_RTE_RELATION => 0,
        PG_RTE_SUBQUERY => 1,
        PG_RTE_JOIN => 2,
        PG_RTE_FUNCTION => 3,
        PG_RTE_VALUES => 4,
        PG_RTE_CTE => 5,
        PG_RTE_GROUP => 6,
        _ => 7,
    }
}
#[inline]
pub fn query_flags(q: NodeOpt<'_>) -> u32 {
    if q.is_none() {
        return 0;
    }
    let query = tagged(q).and_then(|node| node.cast());
    let b = |set: bool, bit: u32| u32::from(set) << bit;
    u32::from(read::query_command_type(query) == PG_CMD_SELECT)
        | b(read::query_has_aggs(query) != 0, 1)
        | b(read::query_has_window_funcs(query) != 0, 2)
        | b(read::query_has_target_srfs(query) != 0, 3)
        | b(read::query_has_sub_links(query) != 0, 4)
        | b(read::query_has_distinct_on(query) != 0, 5)
        | b(read::query_has_modifying_cte(query) != 0, 6)
        | b(read::query_has_row_security(query) != 0, 7)
        | b(query.is_some_and(crate::plan::fields::has_group_rte), 8)
        | b(!read::query_grouping_sets(query).is_null(), 9)
        | b(!read::query_group_clause(query).is_null(), 10)
        | b(!read::query_distinct_clause(query).is_null(), 11)
        | b(!read::query_sort_clause(query).is_null(), 12)
        | b(!read::query_limit_count(query).is_null(), 13)
        | b(!read::query_row_marks(query).is_null(), 14)
        | b(!read::query_having_qual(query).is_null(), 15)
        | b(!read::query_set_operations(query).is_null(), 16)
        | b(!read::query_cte_list(query).is_null(), 17)
        | b(!read::query_rteperminfos(query).is_null(), 18)
        | b(!read::query_limit_offset(query).is_null(), 19)
}
#[inline]
pub(super) fn query_fields<'p, L: Default>(
    q: NodeOpt<'p>,
    list: impl Fn(NodeOpt<'p>) -> L,
) -> PgQueryInfo<NodeOpt<'p>, L> {
    if q.is_none() {
        return PgQueryInfo::default();
    }
    PgQueryInfo {
        flags: query_flags(q),
        rtable: list(crate::plan::fields::child!(q, Query, rtable)),
        jointree: crate::plan::fields::child!(q, Query, jointree),
        setops: crate::plan::fields::child!(q, Query, set_operations),
        tlist: list(crate::plan::fields::child!(q, Query, target_list)),
        ctes: list(crate::plan::fields::child!(q, Query, cte_list)),
        gclause: list(crate::plan::fields::child!(q, Query, group_clause)),
        wclause: list(crate::plan::fields::child!(q, Query, window_clause)),
        having: crate::plan::fields::child!(q, Query, having_qual),
    }
}
pub(super) fn join_fields(node: NodeOpt<'_>) -> PgJoinInfo<NodeOpt<'_>> {
    let mut out = PgJoinInfo::default();
    if node.is_none() {
        return out;
    }
    let k = node_kind(node);
    out.kind = k;
    let p = node.as_ptr().cast::<c_void>();
    match k {
        NK_RTR => out.rti = read::range_index(planner_node(&p.cast())) as i32,
        NK_FROM => {
            out.a = crate::plan::fields::child!(node, FromExpr, fromlist);
            out.quals = crate::plan::fields::child!(node, FromExpr, quals);
        }
        NK_JOIN => {
            out.jtype = enc_jtype_u8(read::join_type(planner_node(&p.cast())));
            out.rti = read::join_index(planner_node(&p.cast())) as i32;
            out.a = crate::plan::fields::child!(node, JoinExpr, larg);
            out.b = crate::plan::fields::child!(node, JoinExpr, rarg);
            out.quals = crate::plan::fields::child!(node, JoinExpr, quals);
        }
        NK_SETOP => {
            out.jtype = u8::from(
                field!(node, SetOperationStmt, op.0) as u64 == PG_SET_COMBINE_UNION
                    && field!(node, SetOperationStmt, all),
            );
            out.a = crate::plan::fields::child!(node, SetOperationStmt, larg);
            out.b = crate::plan::fields::child!(node, SetOperationStmt, rarg);
        }
        _ => {}
    }
    out
}
pub(super) fn rte_fields<'p, L: Default>(
    rte: NodeOpt<'p>,
    list: impl Fn(NodeOpt<'p>) -> L,
) -> PgRteInfo<NodeOpt<'p>, L> {
    if rte.is_none() {
        return PgRteInfo::default();
    }
    let entry = tagged(rte).and_then(|node| node.cast());
    let rk = read::rte_kind(entry);
    let rkind = if rk == PG_RTE_RELATION { read::rte_relkind(entry) } else { 0 };
    let flags = u32::from(read::rte_lateral(entry) != 0)
        | (u32::from(read::rte_self_reference(entry) != 0) << 1)
        | (u32::from(!read::rte_security_quals(entry).is_null()) << 2)
        | (u32::from(rk == PG_RTE_RELATION && !read::rte_tablesample(entry).is_null()) << 3)
        | (u32::from(read::rte_security_barrier(entry) != 0) << 4)
        | (u32::from(read::rte_inh(entry) != 0) << 5)
        | (u32::from(rkind == PG_RELKIND_PARTITIONED) << 6)
        | (u32::from(rkind == PG_RELKIND_FOREIGN) << 7);
    let aux = match rk {
        PG_RTE_JOIN => crate::plan::fields::child!(rte, RangeTblEntry, joinaliasvars),
        PG_RTE_FUNCTION => crate::plan::fields::child!(rte, RangeTblEntry, functions),
        _ => None,
    };
    PgRteInfo {
        kind: enc_rte_kind_u8(rk),
        jtype: if rk == PG_RTE_JOIN { enc_jtype_u8(read::rte_jointype(entry)) } else { 0 },
        flags,
        relid: if rk == PG_RTE_RELATION { read::rte_relid(entry) as u32 } else { 0 },
        ctelevelsup: if rk == PG_RTE_CTE { read::rte_ctelevelsup(entry) as u32 } else { 0 },
        subquery: if rk == PG_RTE_SUBQUERY { crate::plan::fields::child!(rte, RangeTblEntry, subquery) } else { None },
        aux: list(aux),
        ctename: if rk == PG_RTE_CTE { small_cstr_ref(leaf::node_name(rte)) } else { Default::default() },
    }
}
#[inline]
pub(super) fn cte_fields(cte: NodeOpt<'_>) -> PgCteInfo<NodeOpt<'_>> {
    if cte.is_none() {
        return PgCteInfo::default();
    }
    let m = field!(cte, CommonTableExpr, ctematerialized.0) as u64;
    PgCteInfo {
        mat: if m == PG_CTE_MAT_ALWAYS {
            1
        } else if m == PG_CTE_MAT_NEVER {
            2
        } else {
            0
        },
        recursive: field!(cte, CommonTableExpr, cterecursive),
        refcount: field!(cte, CommonTableExpr, cterefcount) as i32,
        ctequery: crate::plan::fields::child!(cte, CommonTableExpr, ctequery),
        name: small_cstr_ref(leaf::node_name(cte)),
    }
}
pub fn var_fields(var: NodeOpt<'_>) -> PgVarInfo {
    var.map(var_snapshot).unwrap_or_default()
}
pub(crate) fn var_snapshot(var: PgRef<'_, PgNode>) -> PgVarInfo {
    let p = var.as_ptr();
    PgVarInfo {
        varno: read::var_no(p) as u32,
        levelsup: read::var_levelsup(p) as u32,
        vartype: read::var_type(p) as u32,
        varcollid: read::var_collid(p) as u32,
        varattno: read::var_attno(p) as i16,
    }
}
pub fn pg_list_from<'pg>(nodes: impl IntoIterator<Item = NodeOpt<'pg>>) -> Result<NodeOpt<'pg>, SiftError> {
    nodes.into_iter().try_fold(None, crate::plan::host::cte::expressions::append)
}
pub fn collect_sublink_queries<'pg>(q: NodeOpt<'pg>) -> Result<Vec<NodeOpt<'pg>>, SiftError> {
    let mut out = Vec::new();
    if read::query_has_sub_links(tagged(q).and_then(|node| node.cast())) == 0 {
        return Ok(out);
    }
    visit_nodes(q, Some(QTW_IGNORE_RT_SUBQUERIES | QTW_IGNORE_CTE_SUBQUERIES), |n, kind| {
        if kind == NK_QUERY {
            return Ok(WalkCtrl::Skip);
        }
        if kind == NK_SUBLINK {
            let sub = crate::plan::fields::child!(n, SubLink, subselect);
            if sub.is_some() && node_tags(sub).1 == NK_QUERY {
                out.push(sub);
            }
        }
        Ok(WalkCtrl::Recurse)
    })?;
    Ok(out)
}
pub fn bms_members(bms: NodeOpt<'_>) -> Vec<u32> {
    let set = client::bitmap(bms.as_ptr().cast());
    let mut members = Vec::new();
    let mut x = set.next(-1);
    while x >= 0 {
        members.push(x as u32);
        x = set.next(x);
    }
    members
}
#[derive(Debug, Default)]
pub struct PgCteHost<'pg>(pub(crate) core::marker::PhantomData<&'pg PgNode>);
impl<'pg> PgAstRead for PgCteHost<'pg> {
    type Node = PgRef<'pg, PgNode>;
    type Error = SiftError;
    fn cte_inlined(&mut self, cte: NodeOpt<'pg>) -> Result<bool, SiftError> {
        sift_plan_ir::cte::read_eval_driver::run_cte_inlined(self, cte)
    }
    fn pull_vars(&mut self, expr: NodeOpt<'pg>) -> Result<Vec<NodeOpt<'pg>>, SiftError> {
        Ok(crate::plan::cte::leaf::p_list_vec(crate::plan::host::cte::expressions::pull_vars(expr)?))
    }
    fn query_info(&self, q: NodeOpt<'pg>) -> PgQueryInfo<NodeOpt<'pg>> {
        query_fields(q, core::convert::identity)
    }
    fn rte_info(&self, rte: NodeOpt<'pg>) -> PgRteInfo<NodeOpt<'pg>> {
        rte_fields(rte, core::convert::identity)
    }
    fn join_info(&self, n: NodeOpt<'pg>) -> PgJoinInfo<NodeOpt<'pg>> {
        join_fields(n)
    }
    fn cte_info(&self, cte: NodeOpt<'pg>) -> PgCteInfo<NodeOpt<'pg>> {
        cte_fields(cte)
    }
    fn var_info(&self, var: NodeOpt<'pg>) -> PgVarInfo {
        var_fields(var)
    }
    fn node_kind(&self, n: NodeOpt<'pg>) -> u8 {
        node_kind(n)
    }
    fn list_len(&self, list: NodeOpt<'pg>) -> usize {
        client::list_length(list.as_ptr().cast()) as usize
    }
    fn list_nth(&self, list: NodeOpt<'pg>, idx: usize) -> NodeOpt<'pg> {
        leaf::node_list(list).get(idx)
    }
    fn list_nth_int(&self, list: NodeOpt<'pg>, idx: usize) -> i32 {
        client::list_int(planner_ints(&(list.as_ptr() as *mut PgNode)), idx as i64) as i32
    }
    fn list_nth_oid(&self, list: NodeOpt<'pg>, idx: usize) -> u32 {
        client::list_oid(planner_oids(&(list.as_ptr() as *mut PgNode)), idx as i64) as u32
    }
    fn bms_member(&self, bms: NodeOpt<'pg>, x: i32) -> bool {
        bms_member(bms, x)
    }
    fn bms_empty(&self, bms: NodeOpt<'pg>) -> bool {
        bms.is_none()
    }
    fn bms_members(&self, bms: NodeOpt<'pg>) -> Vec<u32> {
        bms_members(bms)
    }
    fn sgc_ref(&self, sgc: NodeOpt<'pg>) -> u32 {
        planner_node::<pg_type::SortGroupClause>(&sgc.as_ptr().cast()).map_or(0, |v| v.tle_sort_group_ref() as u32)
    }
    fn wc_partition(&self, wc: NodeOpt<'pg>) -> NodeOpt<'pg> {
        crate::plan::fields::child!(wc, WindowClause, partition_clause)
    }
    fn check_stack_and_int(&mut self) -> Result<(), SiftError> {
        check_stack_and_int()
    }
    fn equal(&mut self, a: NodeOpt<'pg>, b: NodeOpt<'pg>) -> Result<bool, SiftError> {
        pg_equal(a, b)
    }
    fn contain_volatile(&mut self, n: NodeOpt<'pg>) -> Result<bool, SiftError> {
        pg_contain_volatile(n)
    }
    fn list_append(&mut self, list: NodeOpt<'pg>, elem: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
        crate::plan::host::cte::expressions::append(list, elem)
    }
    fn list_append_unique_ptr(&mut self, list: NodeOpt<'pg>, elem: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
        crate::plan::host::cte::expressions::append_unique(list, elem)
    }
    fn bms_add(&mut self, bms: NodeOpt<'pg>, x: i32) -> Result<NodeOpt<'pg>, SiftError> {
        crate::plan::host::cte::expressions::bitmap_add(bms, x as u64)
    }
    fn collect_sublink_queries(&mut self, q: NodeOpt<'pg>) -> Result<Vec<NodeOpt<'pg>>, SiftError> {
        collect_sublink_queries(q)
    }
}
pub fn pg_equal(a: NodeOpt<'_>, b: NodeOpt<'_>) -> Result<bool, SiftError> {
    Ok(pg::ast_equal(a.as_ptr(), b.as_ptr())? != 0)
}
pub fn pg_contain_volatile(node: NodeOpt<'_>) -> Result<bool, SiftError> {
    Ok(pg::ast_volatile(node.as_ptr())? != 0)
}
pub fn bms_member(bms: NodeOpt<'_>, x: i32) -> bool {
    x >= 0 && client::bitmap(bms.as_ptr().cast()).member(x)
}
pub fn check_stack_and_int() -> Result<(), SiftError> {
    pg::ast_check_stack()
}

use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
