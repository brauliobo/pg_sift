use crate::pg::NodeOpt;
use crate::pg::borrow_node;
use crate::plan::cte::leaf::{
    FD_CTE_MAT, FD_CTE_NAME, FD_CTE_QUERY, FD_CTE_REC, FD_CTE_REFCOUNT, FD_Q_HAS_GROUP_RTE, FD_SET_COMBINE_ALL,
    FD_SET_COMBINE_LARG, FD_SET_COMBINE_OP, FD_SET_COMBINE_RARG, FD_SGC_REF, FD_SL_SUBSELECT, FD_WC_PART, NK_FROM,
    NK_JOIN, NK_QUERY, NK_RTR, NK_SETOP, NK_SUBLINK, PG_CMD_SELECT, PG_CTE_MAT_ALWAYS, PG_CTE_MAT_NEVER, PG_JOIN_ANTI,
    PG_JOIN_FULL, PG_JOIN_INNER, PG_JOIN_LEFT, PG_JOIN_RIGHT, PG_JOIN_SEMI, PG_RELKIND_FOREIGN, PG_RELKIND_PARTITIONED,
    PG_RTE_CTE, PG_RTE_FUNCTION, PG_RTE_GROUP, PG_RTE_JOIN, PG_RTE_RELATION, PG_RTE_SUBQUERY, PG_RTE_VALUES,
    PG_SET_COMBINE_UNION, QTW_IGNORE_CTE_SUBQUERIES, QTW_IGNORE_RT_SUBQUERIES, fd_get, fd_ptr, node_tags,
};
use crate::plan::cte::tree::{WalkCtrl, walk_query};
use crate::plan::host::client::read;
use crate::plan::host::{client, pg};
use core::ffi::c_void;

use crate::plan::cte::leaf::small_cstr_ref;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_plan_ir::pg_ast::{PgAstRead, PgCteInfo, PgJoinInfo, PgQueryInfo, PgRteInfo, PgVarInfo};
pub unsafe fn req_mut<'a, T>(ptr: *mut T, name: &str) -> Result<&'a mut T, SiftError> {
    unsafe { ptr.as_mut() }.ok_or_else(|| SiftError::invalid(format!("null {name}")))
}
#[inline]
pub fn node_kind(node: NodeOpt<'_>) -> u8 {
    let k = client::node_tags(node.cast(), false).1;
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
    let p = q.cast::<c_void>();
    let b = |set: bool, bit: u32| u32::from(set) << bit;
    u32::from(read::query_command_type(p) == PG_CMD_SELECT)
        | b(read::query_has_aggs(p) != 0, 1)
        | b(read::query_has_window_funcs(p) != 0, 2)
        | b(read::query_has_target_srfs(p) != 0, 3)
        | b(read::query_has_sub_links(p) != 0, 4)
        | b(read::query_has_distinct_on(p) != 0, 5)
        | b(read::query_has_modifying_cte(p) != 0, 6)
        | b(read::query_has_row_security(p) != 0, 7)
        | b(fd_get(p.cast(), FD_Q_HAS_GROUP_RTE) != 0, 8)
        | b(!read::query_grouping_sets(p).is_null(), 9)
        | b(!read::query_group_clause(p).is_null(), 10)
        | b(!read::query_distinct_clause(p).is_null(), 11)
        | b(!read::query_sort_clause(p).is_null(), 12)
        | b(!read::query_limit_count(p).is_null(), 13)
        | b(!read::query_row_marks(p).is_null(), 14)
        | b(!read::query_having_qual(p).is_null(), 15)
        | b(!read::query_set_operations(p).is_null(), 16)
        | b(!read::query_cte_list(p).is_null(), 17)
        | b(!read::query_rteperminfos(p).is_null(), 18)
        | b(!read::query_limit_offset(p).is_null(), 19)
}
#[inline]
pub(super) fn query_fields<'p, L: Default>(
    q: NodeOpt<'p>,
    list: impl Fn(PgListRef<'p, PgNode>) -> L,
) -> PgQueryInfo<NodeOpt<'p>, L> {
    let Some(query) = q else { return PgQueryInfo::default() };
    let p = query.as_ptr();
    unsafe {
        PgQueryInfo {
            flags: query_flags(q),
            rtable: list(PgListRef::from_raw(read::query_rtable(p).cast())),
            jointree: borrow_node(read::query_jointree(p)),
            setops: borrow_node(read::query_set_operations(p)),
            tlist: list(PgListRef::from_raw(read::query_target_list(p).cast())),
            ctes: list(PgListRef::from_raw(read::query_cte_list(p).cast())),
            gclause: list(PgListRef::from_raw(read::query_group_clause(p).cast())),
            wclause: list(PgListRef::from_raw(read::query_window_clause(p).cast())),
            having: borrow_node(read::query_having_qual(p)),
        }
    }
}
pub(super) fn join_fields(node: NodeOpt<'_>) -> PgJoinInfo<NodeOpt<'_>> {
    let mut out = PgJoinInfo::default();
    if node.is_none() {
        return out;
    }
    let k = node_kind(node);
    out.kind = k;
    let p = node.cast::<c_void>();
    match k {
        NK_RTR => out.rti = read::range_index(p) as i32,
        NK_FROM => {
            out.a = unsafe { borrow_node(read::from_list(p)) };
            out.quals = unsafe { borrow_node(read::from_quals(p)) };
        }
        NK_JOIN => {
            out.jtype = enc_jtype_u8(read::join_type(p));
            out.rti = read::join_index(p) as i32;
            out.a = unsafe { borrow_node(read::join_left(p)) };
            out.b = unsafe { borrow_node(read::join_right(p)) };
            out.quals = unsafe { borrow_node(read::join_quals(p)) };
        }
        NK_SETOP => {
            out.jtype = u8::from(
                fd_get(p.cast(), FD_SET_COMBINE_OP) == PG_SET_COMBINE_UNION
                    && fd_get(p.cast(), FD_SET_COMBINE_ALL) != 0,
            );
            out.a = unsafe { borrow_node(fd_ptr(p.cast(), FD_SET_COMBINE_LARG)) };
            out.b = unsafe { borrow_node(fd_ptr(p.cast(), FD_SET_COMBINE_RARG)) };
        }
        _ => {}
    }
    out
}
pub(super) fn rte_fields<'p, L: Default>(
    rte: NodeOpt<'p>,
    list: impl Fn(PgListRef<'p, PgNode>) -> L,
) -> PgRteInfo<NodeOpt<'p>, L> {
    if rte.is_none() {
        return PgRteInfo::default();
    }
    let p = rte.cast::<c_void>();
    let rk = read::rte_kind(p);
    let rkind = if rk == PG_RTE_RELATION { read::rte_relkind(p) } else { 0 };
    let flags = u32::from(read::rte_lateral(p) != 0)
        | (u32::from(read::rte_self_reference(p) != 0) << 1)
        | (u32::from(!read::rte_security_quals(p).is_null()) << 2)
        | (u32::from(rk == PG_RTE_RELATION && !read::rte_tablesample(p).is_null()) << 3)
        | (u32::from(read::rte_security_barrier(p) != 0) << 4)
        | (u32::from(read::rte_inh(p) != 0) << 5)
        | (u32::from(rkind == PG_RELKIND_PARTITIONED) << 6)
        | (u32::from(rkind == PG_RELKIND_FOREIGN) << 7);
    let aux = if rk == PG_RTE_JOIN {
        read::rte_joinaliasvars(p).cast::<c_void>()
    } else if rk == PG_RTE_FUNCTION {
        read::rte_functions(p).cast::<c_void>()
    } else {
        core::ptr::null_mut()
    };
    PgRteInfo {
        kind: enc_rte_kind_u8(rk),
        jtype: if rk == PG_RTE_JOIN { enc_jtype_u8(read::rte_jointype(p)) } else { 0 },
        flags,
        relid: if rk == PG_RTE_RELATION { read::rte_relid(p) as u32 } else { 0 },
        ctelevelsup: if rk == PG_RTE_CTE { read::rte_ctelevelsup(p) as u32 } else { 0 },
        subquery: if rk == PG_RTE_SUBQUERY { unsafe { borrow_node(read::rte_subquery(p)) } } else { None },
        aux: list(unsafe { PgListRef::from_raw(aux.cast()) }),
        ctename: if rk == PG_RTE_CTE {
            small_cstr_ref(unsafe { PgRef::from_raw(read::rte_ctename(p).cast()) })
        } else {
            Default::default()
        },
    }
}
#[inline]
pub(super) fn cte_fields(cte: NodeOpt<'_>) -> PgCteInfo<NodeOpt<'_>> {
    if cte.is_none() {
        return PgCteInfo::default();
    }
    let p = cte.cast::<c_void>();
    let m = fd_get(p.cast(), FD_CTE_MAT);
    PgCteInfo {
        mat: if m == PG_CTE_MAT_ALWAYS {
            1
        } else if m == PG_CTE_MAT_NEVER {
            2
        } else {
            0
        },
        recursive: fd_get(p.cast(), FD_CTE_REC) != 0,
        refcount: fd_get(p.cast(), FD_CTE_REFCOUNT) as i32,
        ctequery: crate::plan::cte::leaf::child(cte, FD_CTE_QUERY),
        name: small_cstr_ref(unsafe { PgRef::from_raw(fd_ptr(p.cast(), FD_CTE_NAME).cast()) }),
    }
}
pub fn var_fields(var: NodeOpt<'_>) -> PgVarInfo {
    var.map(var_snapshot).unwrap_or_default()
}
pub(crate) fn var_snapshot(var: sift_pg_base::pg::borrow::PgRef<'_, sift_abi::PgNode>) -> PgVarInfo {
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
    if read::query_has_sub_links(q.node()) == 0 {
        return Ok(out);
    }
    walk_query(q.cast(), QTW_IGNORE_RT_SUBQUERIES | QTW_IGNORE_CTE_SUBQUERIES, true, &mut |n| {
        let (_, kind, _) = node_tags(n);
        if kind == NK_QUERY {
            return Ok(WalkCtrl::Skip);
        }
        if kind == NK_SUBLINK {
            let sub = fd_ptr(n, FD_SL_SUBSELECT).cast::<sift_abi::PgNode>();
            if !sub.is_null() && node_tags(sub.cast()).1 == NK_QUERY {
                out.push(unsafe { borrow_node(sub) });
            }
        }
        Ok(WalkCtrl::Recurse)
    })?;
    Ok(out)
}
pub fn bms_members(bms: NodeOpt<'_>) -> Vec<u32> {
    let set = client::bitmap(bms.cast());
    let mut members = Vec::new();
    let mut x = set.next(-1);
    while x >= 0 {
        members.push(x as u32);
        x = set.next(x);
    }
    members
}
#[derive(Debug, Default)]
pub struct PgCteHost<'pg>(pub(crate) core::marker::PhantomData<&'pg sift_abi::PgNode>);
impl<'pg> PgAstRead for PgCteHost<'pg> {
    type Node = sift_pg_base::pg::borrow::PgRef<'pg, sift_abi::PgNode>;
    type Error = SiftError;
    fn cte_inlined(&mut self, cte: NodeOpt<'pg>) -> Result<bool, SiftError> {
        sift_plan_ir::cte::read_eval_driver::run_cte_inlined(self, cte)
    }
    fn pull_vars(&mut self, expr: NodeOpt<'pg>) -> Result<Vec<NodeOpt<'pg>>, SiftError> {
        Ok(crate::plan::cte::leaf::p_list_vec(crate::plan::host::cte::expressions::pull_vars(expr)?))
    }
    fn query_info(&self, q: NodeOpt<'pg>) -> PgQueryInfo<NodeOpt<'pg>> {
        query_fields(q, |list| unsafe { borrow_node(list.as_ptr()) })
    }
    fn rte_info(&self, rte: NodeOpt<'pg>) -> PgRteInfo<NodeOpt<'pg>> {
        rte_fields(rte, |list| unsafe { borrow_node(list.as_ptr()) })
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
        client::list_length(list.cast()) as usize
    }
    fn list_nth(&self, list: NodeOpt<'pg>, idx: usize) -> NodeOpt<'pg> {
        unsafe { PgListRef::from_raw(list.cast()) }.get(idx)
    }
    fn list_nth_int(&self, list: NodeOpt<'pg>, idx: usize) -> i32 {
        client::list_int(list.cast(), idx as i64) as i32
    }
    fn list_nth_oid(&self, list: NodeOpt<'pg>, idx: usize) -> u32 {
        client::list_oid(list.cast(), idx as i64) as u32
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
        client::fd_get(sgc.cast(), FD_SGC_REF) as u32
    }
    fn wc_partition(&self, wc: NodeOpt<'pg>) -> NodeOpt<'pg> {
        crate::plan::cte::leaf::child(wc, FD_WC_PART)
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
pub trait NodePtr: Copy {
    fn cast<T>(self) -> *mut T {
        self.node().cast()
    }
    fn node(self) -> *mut sift_abi::PgNode;
}

impl NodePtr for NodeOpt<'_> {
    #[inline(always)]
    fn node(self) -> *mut sift_abi::PgNode {
        sift_pg_base::pg::borrow::PgRefOpt::as_ptr(self)
    }
}

pub fn pg_equal(a: NodeOpt<'_>, b: NodeOpt<'_>) -> Result<bool, SiftError> {
    Ok(pg::ast_equal(a.node(), b.node())? != 0)
}
pub fn pg_contain_volatile(node: NodeOpt<'_>) -> Result<bool, SiftError> {
    Ok(pg::ast_volatile(node.node())? != 0)
}
pub fn bms_member(bms: NodeOpt<'_>, x: i32) -> bool {
    x >= 0 && client::bitmap(bms.cast()).member(x)
}
pub fn check_stack_and_int() -> Result<(), SiftError> {
    pg::ast_check_stack()
}
