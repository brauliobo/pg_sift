//! Generic PostgreSQL AST tree walker, mutator, `PlannedStmt` walker, and shared
//! CTE tree helpers built on `pl_cte_leaf` (`sift_pg_pl_cte_leaf`).

#![cfg(feature = "host-pg")]

use super::leaf::{child, node_list};
use crate::ile::jsonb;
use crate::pg::NodeOpt;
use crate::pg::borrow_node;
use crate::plan::bridge::pg_ast::PgCteHost;
use crate::plan::cte::fold;
use crate::plan::cte::leaf::{
    F_DATE_TIMESTAMPTZ, F_DATE_TRUNC_TEXT_TIMESTAMPTZ, F_TIMESTAMP_TIMESTAMPTZ, F_TIMESTAMPTZ_DATE,
    F_TIMESTAMPTZ_TIMESTAMP, FD_AGG_COLLID, FD_AGG_DIRECTARGS, FD_AGG_FILTER, FD_AGG_LVLSUP, FD_AGG_TYPE, FD_PLAN_LEFT,
    FD_PLAN_RIGHT, FD_PSTMT_SUBPLANS, FD_PSTMT_TREE, FD_Q_CMD_TYPE, FD_Q_DCLAUSE, FD_Q_GCLAUSE, FD_Q_HAS_AGGS,
    FD_Q_HAVING, FD_Q_JOINTREE, FD_Q_SCLAUSE, FD_Q_TLIST, FD_Q_WCLAUSE, FD_RTE_CTE_LVL, FD_RTE_EREF,
    FD_RTE_JOINALIASVARS, FD_RTE_KIND, FD_RTE_SEC_QUALS, FD_RTE_SELF_REF, FD_SL_SUBSELECT, FD_SL_TESTEXPR, FD_SL_TYPE,
    FD_SUBQ_SUBPLAN, FD_TE_SGREF, NK_AGGREF, NK_CASETEST, NK_CONST, NK_DISTINCT, NK_FROM, NK_FUNC, NK_JOIN, NK_LIST,
    NK_NULLIF, NK_OP, NK_PARAM, NK_QUERY, NK_SAOP, NK_SQLVAL, NK_SUBLINK, NK_TE, NK_VAR, PG_CMD_SELECT, PG_RTE_CTE,
    PG_RTE_JOIN, PG_RTE_RELATION, PG_RTE_SUBQUERY, PG_RTE_VALUES, PG_SL_ARRAY, PG_SL_EXPR, QTW_IGNORE_CTE_SUBQUERIES,
    QTW_IGNORE_JOINALIASES, arr_set, fd_get, fd_ptr, fd_set, fd_set_ptr, node_tags, p_bms_member, p_lappend,
    p_list_free, p_list_len, p_list_nth, with_cstr,
};
pub use crate::plan::cte::tree_walk::WalkCtrl;
use crate::plan::cte::tree_walk::{WalkVisitor, deep_mutate, deep_walk, deep_walk_with};
use crate::plan::host::cte::expressions;
use crate::plan::host::scope::shape::checks;
use crate::plan::host::{client, cte, pg};
use core::ptr;
use sift_abi::PgNode;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_core::sys::crt::host_cb;

use sift_host::SiftError;
use sift_plan_ir::cte::body_driver::CteBodyHost;
use sift_plan_ir::cte::read_eval_driver::run_float_agg_ok;

use crate::plan::consts::{F_INTERVAL_PL_TIMESTAMPTZ, F_TIMESTAMPTZ_MI_INTERVAL, F_TIMESTAMPTZ_PL_INTERVAL};
use crate::plan::host::client::read;

#[derive(Debug)]
pub struct TreeChildren {
    items: sift_host::StackVec<*mut PgNode, 16>,
    index: usize,
}

impl TreeChildren {
    pub fn remaining(&mut self) -> &mut [*mut PgNode] {
        &mut self.items[self.index..]
    }
}

impl Iterator for TreeChildren {
    type Item = *mut PgNode;

    #[inline]
    fn next(&mut self) -> Option<*mut PgNode> {
        let item = *self.items.get(self.index)?;
        self.index += 1;
        Some(item)
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let len = self.items.len() - self.index;
        (len, Some(len))
    }
}

impl ExactSizeIterator for TreeChildren {}

pub(crate) fn tree_children(
    node: *mut PgNode,
    query: bool,
    mutate: bool,
    flags: u64,
) -> Result<TreeChildren, SiftError> {
    if node.is_null() {
        return Ok(TreeChildren { items: sift_host::StackVec::new(), index: 0 });
    }
    let mut items = sift_host::StackVec::<*mut PgNode, 16>::new();
    if !query && crate::plan::host::client::try_expr_children_ptrs(node, mutate, &mut items) {
        return Ok(TreeChildren { items, index: 0 });
    }
    if mutate {
        let collect = |buf: &mut [*mut PgNode]| {
            let (ptr, cap) = (buf.as_mut_ptr().cast(), buf.len());
            if query {
                pg::mutate_query_buffer(node, ptr, cap, false, flags as i32)
            } else {
                pg::mutate_expr_buffer(node, ptr, cap, false)
            }
            .map(|n| n as usize)
        };
        let mut local = [ptr::null_mut(); 16];
        let count = collect(&mut local)?;
        if count <= local.len() {
            items.extend_from_slice(&local[..count]);
        } else {
            items.resize(count, ptr::null_mut());
            collect(items.as_mut_slice())?;
        }
    } else {
        let collect = |buf: &mut [u64]| {
            host_cb::pg_children_into(crate::plan::join::pg::u64_p(node), i32::from(query), flags as i32, false, buf)
        };
        let mut local = [0u64; 16];
        let count = collect(&mut local)?;
        if count <= local.len() {
            for &p in &local[..count] {
                items.push(crate::pg::node_ptr(p));
            }
        } else {
            let mut heap = vec![0u64; count];
            collect(&mut heap)?;
            for p in heap {
                items.push(crate::pg::node_ptr(p));
            }
        }
    }
    Ok(TreeChildren { items, index: 0 })
}

pub(super) fn borrowed_children<'p>(
    node: PgRef<'p, PgNode>,
    query: bool,
    flags: u64,
) -> Result<impl Iterator<Item = PgRef<'p, PgNode>>, SiftError> {
    Ok(walk_children(Some(node), query, flags)?.flatten())
}

pub(crate) fn walk_children<'pg>(
    node: NodeOpt<'pg>,
    query: bool,
    flags: u64,
) -> Result<impl ExactSizeIterator<Item = NodeOpt<'pg>>, SiftError> {
    let children = tree_children(node.as_ptr(), query, false, flags)?;
    Ok(children.map(|child| unsafe { borrow_node(child) }))
}

/// Walks a node tree tracking Query sublevel depth, passing `(node, depth)` to `f`.
pub fn walk_with_depth<'pg, F>(node: NodeOpt<'pg>, depth: i32, qtw_flags: u64, f: &mut F) -> Result<bool, SiftError>
where
    F: FnMut(PgRef<'pg, PgNode>, i32) -> Result<WalkCtrl, SiftError>,
{
    let Some(current) = node else { return Ok(false) };
    if !crate::plan::host::pg::stack_ok() {
        pg::ast_check_stack()?;
    }
    if expressions::const_list(node)? != 0 {
        return Ok(false);
    }
    match f(current, depth)? {
        WalkCtrl::Stop => return Ok(true),
        WalkCtrl::Skip => return Ok(false),
        WalkCtrl::Recurse => {}
    }
    let is_q = node_tags(node.as_ptr()).1 == NK_QUERY;
    let nd = if is_q { depth + 1 } else { depth };
    if !is_q {
        if let Some(hit) = client::try_visit_expr_children(node.as_ptr(), false, |c| {
            walk_with_depth(unsafe { borrow_node(c) }, nd, qtw_flags, f)
        })? {
            return Ok(hit);
        }
    }
    let flags = if is_q { qtw_flags } else { 0 };
    for c in walk_children(node, is_q, flags)? {
        if walk_with_depth(c, nd, qtw_flags, f)? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn walk_expr<F>(node: *mut PgNode, skip_const_list: bool, f: &mut F) -> Result<bool, SiftError>
where
    F: FnMut(*mut PgNode) -> Result<WalkCtrl, SiftError>,
{
    deep_walk(node, None, 0, skip_const_list, f)
}

pub fn walk_query<F>(q: *mut PgNode, qtw_flags: u64, skip_const_list: bool, f: &mut F) -> Result<bool, SiftError>
where
    F: FnMut(*mut PgNode) -> Result<WalkCtrl, SiftError>,
{
    deep_walk(q, Some(qtw_flags as i32), 0, skip_const_list, f)
}

pub(in crate::plan) fn visit_nodes<'pg>(
    root: NodeOpt<'pg>,
    query_flags: Option<u64>,
    mut visit: impl FnMut(NodeOpt<'pg>, u8) -> Result<WalkCtrl, SiftError>,
) -> Result<bool, SiftError> {
    deep_walk(root.as_ptr(), query_flags.map(|flags| flags as i32), 0, true, &mut |raw| {
        let current = unsafe { borrow_node(raw) };
        visit(current, node_tags(raw).1)
    })
}

pub(super) fn query_parts<'pg>(q: NodeOpt<'pg>, mut visitor: impl FnMut(NodeOpt<'pg>, u8)) -> Result<(), SiftError> {
    fn visit<'pg>(n: NodeOpt<'pg>, visitor: &mut impl FnMut(NodeOpt<'pg>, u8)) -> Result<(), SiftError> {
        visit_nodes(n, None, |node, kind| {
            if kind == NK_QUERY {
                return Ok(WalkCtrl::Skip);
            }
            if matches!(kind, NK_JOIN | NK_SUBLINK) {
                visitor(node, kind);
                if kind == NK_SUBLINK {
                    visit(super::leaf::child(node, FD_SL_TESTEXPR), visitor)?;
                    return Ok(WalkCtrl::Skip);
                }
            }
            Ok(WalkCtrl::Recurse)
        })?;
        Ok(())
    }
    let flags = QTW_IGNORE_JOINALIASES | super::leaf::QTW_IGNORE_RT_SUBQUERIES | QTW_IGNORE_CTE_SUBQUERIES;
    visit_nodes(q, Some(flags), |node, _| {
        visit(node, &mut visitor)?;
        Ok(WalkCtrl::Skip)
    })?;
    Ok(())
}

pub(in crate::plan) fn mutate<'pg>(
    node: NodeOpt<'pg>,
    query_flags: Option<u64>,
    mut replace: impl FnMut(NodeOpt<'pg>) -> Result<Option<NodeOpt<'pg>>, SiftError>,
) -> Result<NodeOpt<'pg>, SiftError> {
    let out = deep_mutate(node.as_ptr(), query_flags.is_some(), query_flags.unwrap_or_default() as i32, &mut |raw| {
        let child = unsafe { borrow_node(raw) };
        Ok(replace(child)?.map(sift_pg_base::pg::borrow::PgRefOpt::as_ptr))
    })?;
    Ok(unsafe { borrow_node(out) })
}

/// Mutates an expression tree using `f(node) -> Result<Option<*mut PgNode>, SiftError>`.
/// Returning `Some(replacement)` substitutes the node; `None` recurses via PG's mutator.
pub fn mutate_expr<F>(node: *mut PgNode, f: &mut F) -> Result<*mut PgNode, SiftError>
where
    F: FnMut(*mut PgNode) -> Result<Option<*mut PgNode>, SiftError>,
{
    deep_mutate(node, false, 0, f)
}

pub fn mutate_query<F>(q: *mut PgNode, qtw_flags: u64, f: &mut F) -> Result<*mut PgNode, SiftError>
where
    F: FnMut(*mut PgNode) -> Result<Option<*mut PgNode>, SiftError>,
{
    deep_mutate(q, true, qtw_flags as i32, f)
}

/// Walks a `PlannedStmt` in exact `sift_agg_stmt_walk` order.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum PlanWalkAct {
    Continue,
    Skip,
    Stop,
}

fn plan_walk_rec<'pg, F>(p: NodeOpt<'pg>, in_nl_inner: bool, visit: &mut F) -> Result<bool, SiftError>
where
    F: FnMut(PgRef<'pg, PgNode>, bool) -> Result<PlanWalkAct, SiftError>,
{
    let Some(plan) = p else { return Ok(false) };
    if !crate::plan::host::pg::stack_ok() {
        pg::ast_check_stack()?;
    }
    match visit(plan, in_nl_inner)? {
        PlanWalkAct::Stop => return Ok(true),
        PlanWalkAct::Skip => return Ok(false),
        PlanWalkAct::Continue => {}
    }
    let (_, _, pk) = node_tags(p.as_ptr());
    let children = match pk {
        20 => child(p, crate::plan::cte::leaf::FD_CSCAN_PLANS),
        21 => child(p, crate::plan::cte::leaf::FD_APP_PLANS),
        22 => child(p, crate::plan::cte::leaf::FD_MAPP_PLANS),
        _ => None,
    };
    for c in node_list(children).iter() {
        if plan_walk_rec(c, in_nl_inner, visit)? {
            return Ok(true);
        }
    }
    if pk == 7 {
        let sub = child(p, FD_SUBQ_SUBPLAN);
        if plan_walk_rec(sub, in_nl_inner, visit)? {
            return Ok(true);
        }
    }
    if plan_walk_rec(child(p, FD_PLAN_LEFT), in_nl_inner, visit)? {
        return Ok(true);
    }
    plan_walk_rec(child(p, FD_PLAN_RIGHT), in_nl_inner || pk == 3, visit)
}

pub fn stmt_walk<'pg, F, T>(stmt: PgRef<'pg, T>, visit: &mut F) -> Result<bool, SiftError>
where
    F: FnMut(PgRef<'pg, PgNode>, bool) -> Result<PlanWalkAct, SiftError>,
{
    let stmt = crate::pg::opt_abi(Some(stmt));
    if plan_walk_rec(child(stmt, FD_PSTMT_TREE), false, visit)? {
        return Ok(true);
    }
    for sp in node_list(child(stmt, FD_PSTMT_SUBPLANS)).iter() {
        if plan_walk_rec(sp, false, visit)? {
            return Ok(true);
        }
    }
    Ok(false)
}

// =========================================================================
// Shared CTE AST walkers & mutators (replaces C helpers across 14 files)
// =========================================================================

struct PlannerReplacesVisitor;

impl WalkVisitor for PlannerReplacesVisitor {
    #[inline(always)]
    fn visit(&mut self, x: crate::pg::NodeOpt<'_>) -> Result<WalkCtrl, SiftError> {
        let x = x.map_or(core::ptr::null_mut(), sift_pg_base::pg::borrow::PgRef::as_ptr);
        let (_, k, _) = node_tags(x);
        Ok(if k == NK_PARAM || k == NK_SUBLINK { WalkCtrl::Stop } else { WalkCtrl::Recurse })
    }
}

pub fn no_sql_func(n: NodeOpt<'_>) -> Result<bool, SiftError> {
    let found = walk_expr(n.as_ptr(), true, &mut |x| {
        let (_, k, _) = node_tags(x);
        if k == NK_QUERY {
            return Ok(WalkCtrl::Skip);
        }
        if k == NK_FUNC {
            let fid = read::func_id(crate::pg::planner_node(&x));
            let fl = cte::procedure_flags(fid)?;
            if (fl & 4) != 0 {
                return Ok(WalkCtrl::Stop);
            }
        }
        Ok(WalkCtrl::Recurse)
    })?;
    Ok(!found)
}

pub fn dummy_cte_rte(sec_quals: NodeOpt<'_>) -> Result<*mut PgNode, SiftError> {
    let rte = expressions::new_rte()?.as_ptr();
    fd_set(rte, FD_RTE_KIND, PG_RTE_VALUES);
    let alias = expressions::make_alias(c"cte", None)?.as_ptr();
    fd_set_ptr(rte, FD_RTE_EREF, alias);
    fd_set_ptr(rte, FD_RTE_SEC_QUALS, sec_quals.as_ptr());
    Ok(rte)
}

fn strip_sublinks_rec(node: NodeOpt<'_>, strip_sl: bool, depth: i32) -> Result<(), SiftError> {
    if node.is_none() {
        return Ok(());
    }
    if !crate::plan::host::pg::stack_ok() {
        pg::ast_check_stack()?;
    }
    let (_, k, _) = node_tags(node.as_ptr());
    if strip_sl && depth == 0 && k == NK_SUBLINK {
        let sub = super::leaf::child(node, FD_SL_SUBSELECT);
        if sub.is_some() && node_tags(sub.as_ptr()).1 == NK_QUERY {
            let clean = expressions::new_query()?.as_ptr();
            fd_set(clean, FD_Q_CMD_TYPE, PG_CMD_SELECT);
            fd_set(clean, FD_Q_HAS_AGGS, checks::query_one_row(sub)?);
            let slt = fd_get(node.as_ptr(), FD_SL_TYPE);
            let tlist = super::leaf::node_list(super::leaf::child(sub, FD_Q_TLIST));
            if (slt == PG_SL_ARRAY || slt == PG_SL_EXPR) && !tlist.is_empty() {
                let e = super::leaf::child(tlist.get(0), super::leaf::FD_TE_EXPR);
                let ti = expressions::expression_info(e)?;
                let nc_node = expressions::null_const(ti[0], ti[1], ti[2])?;

                let te = expressions::target_entry(nc_node, 1, None, false)?.as_ptr();
                fd_set_ptr(clean, FD_Q_TLIST, p_lappend(ptr::null_mut(), te)?);
            }
            fd_set_ptr(node.as_ptr(), FD_SL_SUBSELECT, clean);
        }
        return strip_sublinks_rec(crate::plan::cte::leaf::child(node, FD_SL_TESTEXPR), strip_sl, depth);
    }
    if k == NK_QUERY {
        let nd = depth + 1;
        let rt = super::leaf::child(node, super::leaf::FD_Q_RTABLE);
        for (i, entry) in super::leaf::node_list(rt).iter().enumerate() {
            let rte = entry.as_ptr();
            let rk = read::rte_kind(crate::pg::planner_node(&rte));
            let is_sub = nd == 0 && rk == PG_RTE_SUBQUERY;
            let is_cte =
                rk == PG_RTE_CTE && fd_get(rte, FD_RTE_SELF_REF) == 0 && (fd_get(rte, FD_RTE_CTE_LVL) as i32) >= nd;
            if is_sub || is_cte {
                let dummy = dummy_cte_rte(super::leaf::child(entry, FD_RTE_SEC_QUALS))?;
                let slot = expressions::list_slot(rt, i as u64)?;
                arr_set(slot, 8, 0, crate::plan::join::pg::u64_p(dummy))?;
            }
        }
        let kids = walk_children(node, true, QTW_IGNORE_JOINALIASES | QTW_IGNORE_CTE_SUBQUERIES)?;
        for c in kids {
            strip_sublinks_rec(c, strip_sl, nd)?;
        }
        return Ok(());
    }
    for c in walk_children(node, false, 0)? {
        strip_sublinks_rec(c, strip_sl, depth)?;
    }
    Ok(())
}

struct ColRefsState<'pg> {
    varno: u32,
    depth: i32,
    qstack: sift_host::StackVec<NodeOpt<'pg>, 8>,
    all: bool,
    guaranteed: bool,
    folded_cache: NodeOpt<'pg>,
    cols: NodeOpt<'pg>,
}

fn kept_col_refs_walk<'pg>(n: NodeOpt<'pg>, st: &mut ColRefsState<'pg>) -> Result<(), SiftError> {
    if n.is_none() || expressions::const_list(n)? != 0 {
        return Ok(());
    }
    let (_, k, _) = node_tags(n.as_ptr());
    if matches!(k, NK_LIST | NK_FROM | NK_JOIN | NK_TE) || k == crate::plan::cte::leaf::NK_CTE {
        for c in walk_children(n, false, 0)? {
            kept_col_refs_walk(c, st)?;
        }
        return Ok(());
    }
    if k == NK_QUERY || !planner_replaces(n.as_ptr())? {
        col_refs_walk(n, st)?;
    }
    Ok(())
}

fn col_refs_visit_tagged<'pg>(n: NodeOpt<'pg>, ast: u8, st: &mut ColRefsState<'pg>) -> Result<WalkCtrl, SiftError> {
    match ast {
        NK_VAR => col_refs_var(n, st)?,
        NK_QUERY => {
            let q = if st.folded_cache.is_some() { fold::folded_query_cached_rs(st.folded_cache, n)? } else { n };
            if q.is_none() {
                return Ok(WalkCtrl::Skip);
            }
            st.depth += 1;
            st.qstack.insert(0, q);
            if st.guaranteed {
                for c in walk_children(q, true, QTW_IGNORE_JOINALIASES)? {
                    kept_col_refs_walk(c, st)?;
                }
            } else {
                col_refs_walk_at(q, Some(QTW_IGNORE_JOINALIASES as i32), st)?;
            }
            st.qstack.remove(0);
            st.depth -= 1;
        }
        _ => return Ok(WalkCtrl::Recurse),
    }
    Ok(WalkCtrl::Skip)
}

fn col_refs_var<'pg>(n: NodeOpt<'pg>, st: &mut ColRefsState<'pg>) -> Result<(), SiftError> {
    let vno = read::var_no(n.as_ptr()) as u32;
    let vlvl = read::var_levelsup(n.as_ptr()) as i32;
    let vatt = read::var_attno(n.as_ptr()) as i32;
    if vno == st.varno && vlvl == st.depth {
        if vatt <= 0 {
            st.all = true;
        } else {
            st.cols = expressions::bitmap_add(st.cols, vatt as u64)?;
        }
        return Ok(());
    }
    if (vlvl as usize) < st.qstack.len() {
        let vq = st.qstack[vlvl as usize];
        let rt = super::leaf::node_list(super::leaf::child(vq, super::leaf::FD_Q_RTABLE));
        let rlen = rt.len();
        if vno >= 1 && (vno as usize) <= rlen {
            let rte = rt.get((vno - 1) as usize);
            if read::rte_kind(crate::pg::tagged(rte).and_then(|node| node.cast())) == PG_RTE_JOIN {
                let javs = super::leaf::child(rte, FD_RTE_JOINALIASVARS);
                let aliases = super::leaf::node_list(javs);
                let jlen = aliases.len() as i32;
                if vatt < 0 || vatt > jlen {
                    st.all = true;
                    return Ok(());
                }
                let saved_depth = st.depth;
                let saved_stack = core::mem::take(&mut st.qstack);
                st.qstack = sift_host::StackVec::from_slice(&saved_stack[vlvl as usize..]);
                st.depth -= vlvl;
                let target = if vatt == 0 { javs } else { aliases.get((vatt - 1) as usize) };
                let res = col_refs_walk(target, st);
                st.qstack = saved_stack;
                st.depth = saved_depth;
                return res;
            }
        }
    }
    Ok(())
}

pub fn child_cols_read<'pg>(
    q: NodeOpt<'pg>,
    rti: u32,
    all: bool,
    used: NodeOpt<'pg>,
    folded_cache: NodeOpt<'pg>,
    guaranteed: bool,
) -> Result<(NodeOpt<'pg>, bool), SiftError> {
    let mut qstack = sift_host::StackVec::new();
    qstack.push(q);
    let mut st = ColRefsState { varno: rti, depth: 0, qstack, all: false, guaranteed, folded_cache, cols: None };
    for te in super::leaf::node_list(super::leaf::child(q, super::leaf::FD_Q_TLIST)).iter() {
        if cte_kept(te, all, used) {
            let e = super::leaf::child(te, super::leaf::FD_TE_EXPR);
            if guaranteed {
                kept_col_refs_walk(e, &mut st)?;
            } else {
                col_refs_walk(e, &mut st)?;
            }
        }
    }
    let rest_copy = expressions::shallow_query(q)?;
    let rest = rest_copy.as_ptr();
    fd_set(rest, FD_Q_TLIST, 0);
    let kids = walk_children(Some(rest_copy), true, QTW_IGNORE_JOINALIASES)?;
    for c in kids {
        if guaranteed {
            kept_col_refs_walk(c, &mut st)?;
        } else {
            col_refs_walk(c, &mut st)?;
        }
    }
    pg::free(rest)?;
    Ok((st.cols, st.all))
}

enum ExprSubst<'pg> {
    Keep,
    Replace(NodeOpt<'pg>),
    Refuse,
}

fn substitute_expr<'pg>(
    expr: NodeOpt<'pg>,
    mut subst: impl FnMut(NodeOpt<'pg>) -> Result<ExprSubst<'pg>, SiftError>,
) -> Result<Option<NodeOpt<'pg>>, SiftError> {
    let mut ok = true;
    let out = mutate(expr, None, |n| {
        if !ok {
            return Ok(Some(None));
        }
        match subst(n)? {
            ExprSubst::Replace(node) => return Ok(Some(node)),
            ExprSubst::Keep if !matches!(node_tags(n.as_ptr()).1, NK_PARAM | NK_SUBLINK | NK_QUERY) => {
                return Ok(None);
            }
            ExprSubst::Keep | ExprSubst::Refuse => ok = false,
        }
        Ok(Some(None))
    })?;
    Ok(ok.then_some(out))
}

pub fn remap_reader_expr<'pg>(
    expr: NodeOpt<'pg>,
    body: NodeOpt<'pg>,
    rti: u32,
    depth: i32,
    plain_cols: bool,
) -> Result<Option<NodeOpt<'pg>>, SiftError> {
    let body_tlist = super::leaf::child(body, FD_Q_TLIST);
    let body_rt = read::query_rtable(crate::pg::tagged(body).and_then(|node| node.cast())).cast::<PgNode>();
    substitute_expr(expr, |n| {
        let (_, k, _) = node_tags(n.as_ptr());
        if k == NK_VAR {
            let vlvl = read::var_levelsup(n.as_ptr()) as i32;
            let vno = read::var_no(n.as_ptr()) as u32;
            let vatt = read::var_attno(n.as_ptr()) as i32;
            if vlvl != depth || vno != rti || vatt <= 0 {
                return Ok(ExprSubst::Refuse);
            }
            let te = expressions::target_by_resno(body_tlist, vatt as u64)?;
            if te.is_none() || read::tle_resjunk(crate::pg::tagged(te).and_then(|node| node.cast())) != 0 {
                return Ok(ExprSubst::Refuse);
            }
            let expr = super::leaf::child(te, super::leaf::FD_TE_EXPR);
            let e = expr.as_ptr();
            if plain_cols {
                let valid_bv = node_tags(e).1 == NK_VAR
                    && read::var_levelsup(e) == 0
                    && (read::var_attno(e) as i32) > 0
                    && fd_get(p_list_nth(body_rt, (read::var_no(e) as usize).saturating_sub(1)), FD_RTE_KIND)
                        == PG_RTE_RELATION;
                if !valid_bv {
                    return Ok(ExprSubst::Refuse);
                }
            }
            return Ok(ExprSubst::Replace(expressions::copy_node(expr)?));
        }
        Ok(ExprSubst::Keep)
    })
}

pub fn postagg_raises(
    chk: NodeOpt<'_>,
    skip_tlist: bool,
    rest_only: bool,
    float_fold: bool,
) -> Result<bool, SiftError> {
    let mut raises = false;
    let strip = |field, raises: &mut bool| {
        mutate(super::leaf::child(chk, field), None, |current| {
            let n = current.as_ptr();
            if *raises {
                return Ok(Some(None));
            }
            if node_tags(n).1 == NK_AGGREF && fd_get(n, FD_AGG_LVLSUP) == 0 {
                let mut host = PgCteHost::default();
                let fok = float_fold && run_float_agg_ok(&mut host, current, chk, false)?;
                if !fok {
                    let ar = !rest_only && checks::agg_raises(current)? != 0;
                    let l3 = crate::plan::bridge::pg_ast::pg_list_from([
                        super::leaf::child(current, FD_AGG_DIRECTARGS),
                        child(current, crate::plan::host::fields::FD_AGGREF_ARGS),
                        super::leaf::child(current, FD_AGG_FILTER),
                    ])?;
                    let er = checks::query_expr_raises(chk, l3)? != 0;
                    p_list_free(l3.as_ptr());
                    if ar || er {
                        *raises = true;
                    }
                }
                let p =
                    checks::external_param(fd_get(n, FD_AGG_TYPE), (-1i32) as i64 as u64, fd_get(n, FD_AGG_COLLID))?;
                return Ok(Some(p));
            }
            Ok(None)
        })
    };
    let tl = if skip_tlist { None } else { strip(FD_Q_TLIST, &mut raises)? };
    fd_set_ptr(chk.as_ptr(), FD_Q_TLIST, tl.as_ptr());
    let hv = strip(FD_Q_HAVING, &mut raises)?;
    fd_set_ptr(chk.as_ptr(), FD_Q_HAVING, hv.as_ptr());
    if raises {
        return Ok(true);
    }
    let l2 = crate::plan::bridge::pg_ast::pg_list_from([tl, hv])?;
    let mr = checks::query_expr_raises(chk, l2)? != 0;
    p_list_free(l2.as_ptr());
    Ok(mr)
}

pub fn body_may_raise(chk: NodeOpt<'_>) -> Result<bool, SiftError> {
    let clean = if checks::jsonb_srf(chk)? != 0 {
        let c = expressions::copy_node(chk)?;
        jsonb::strip_srfs(c, None, None, None, None)?;
        c
    } else {
        chk
    };
    if checks::query_raises(clean)? == 0 {
        return Ok(false);
    }
    let jt = fd_ptr(clean.as_ptr(), FD_Q_JOINTREE);
    if jt.is_null() || fd_ptr(jt, crate::plan::cte::leaf::FD_FROM_QUALS).is_null() || checks::sorts_raise(clean)? != 0 {
        return Ok(true);
    }
    let rest_copy = expressions::shallow_query(clean)?;
    let rest = rest_copy.as_ptr();
    for &f in &[FD_Q_TLIST, FD_Q_WCLAUSE, FD_Q_GCLAUSE, FD_Q_DCLAUSE, FD_Q_SCLAUSE, FD_Q_HAVING] {
        fd_set(rest, f, 0);
    }
    let rr = checks::query_raises(Some(rest_copy))? != 0;
    pg::free(rest)?;
    if rr {
        return Ok(true);
    }
    let l2 = crate::plan::bridge::pg_ast::pg_list_from([
        super::leaf::child(clean, FD_Q_TLIST),
        super::leaf::child(clean, FD_Q_HAVING),
    ])?;
    let mr = checks::query_expr_raises(clean, l2)? != 0;
    p_list_free(l2.as_ptr());
    Ok(mr)
}

pub fn series_subst_mutator<'pg>(
    expr: NodeOpt<'pg>,
    varno: u32,
    keep_varno: u32,
    fn_varno: u32,
    fn_ptr: NodeOpt<'pg>,
    fn_val: NodeOpt<'pg>,
    row: NodeOpt<'pg>,
) -> Result<Option<NodeOpt<'pg>>, SiftError> {
    let rlen = p_list_len(row.as_ptr()) as i32;
    substitute_expr(expr, |n| {
        if fn_ptr.is_some() && n == fn_ptr {
            if fn_val.is_some() {
                return Ok(ExprSubst::Replace(expressions::copy_node(fn_val)?));
            }
            return Ok(ExprSubst::Refuse);
        }
        let (_, k, _) = node_tags(n.as_ptr());
        if k == NK_VAR {
            let vlvl = read::var_levelsup(n.as_ptr()) as i32;
            let vno = read::var_no(n.as_ptr()) as u32;
            let vatt = read::var_attno(n.as_ptr()) as i32;
            if vlvl == 0 && fn_varno != 0 && vno == fn_varno {
                if vatt != 1 || fn_val.is_none() {
                    return Ok(ExprSubst::Refuse);
                }
                return Ok(ExprSubst::Replace(expressions::copy_node(fn_val)?));
            }
            if vlvl == 0 && keep_varno != 0 && vno == keep_varno {
                return Ok(ExprSubst::Replace(expressions::copy_node(n)?));
            }
            if vlvl != 0 || vno != varno || vatt < 1 || vatt > rlen {
                return Ok(ExprSubst::Refuse);
            }
            return Ok(ExprSubst::Replace(expressions::copy_node(node_list(row).get((vatt - 1) as usize))?));
        }
        Ok(ExprSubst::Keep)
    })
}

pub fn fold_values_expr<'pg>(n: NodeOpt<'pg>) -> Result<Option<NodeOpt<'pg>>, SiftError> {
    let Some(mut folded) = PgCteHost::default().fold_spine_expr(n)? else { return Ok(None) };
    if folded.is_some() && client::node_tags(folded.as_ptr(), false).1 != NK_CONST {
        let bad = walk_expr(folded.as_ptr(), true, &mut |x| {
            let (_, k, _) = node_tags(x);
            if matches!(
                k,
                NK_VAR
                    | NK_PARAM
                    | NK_SUBLINK
                    | crate::plan::cte::leaf::NK_SUBPLAN
                    | NK_QUERY
                    | NK_CASETEST
                    | NK_SQLVAL
                    | NK_DISTINCT
                    | NK_NULLIF
                    | NK_SAOP
            ) {
                return Ok(WalkCtrl::Stop);
            }
            if k == NK_FUNC || k == NK_OP {
                let fid = if k == NK_FUNC {
                    read::func_id(crate::pg::planner_node(&x)) as u32
                } else {
                    expressions::operator_function(read::op_no(x))? as u32
                };
                if fid == 0 {
                    return Ok(WalkCtrl::Stop);
                }
                let fl = cte::procedure_flags(u64::from(fid))?;
                if (fl & 2) == 0 && !is_tz_calendar_fn(fid) {
                    return Ok(WalkCtrl::Stop);
                }
            }
            Ok(WalkCtrl::Recurse)
        })?;
        if !bad {
            let ev = pg::evaluate_node(1, folded.as_ptr())?;
            if ev.ok == 0 {
                return Ok(None);
            }
            folded = unsafe { borrow_node(ev.node) };
        }
    }
    Ok(Some(folded))
}

pub fn make_null_const_like(expr: NodeOpt<'_>) -> Result<*mut PgNode, SiftError> {
    let ti = expressions::expression_info(expr)?;
    expressions::null_const(ti[0], ti[1], ti[2]).map(|p: NodeOpt<'_>| p.as_ptr())
}

pub(crate) use expressions::make_var;

pub fn make_tle<'pg>(
    expr: NodeOpt<'pg>,
    resno: i16,
    name: Option<&str>,
    resjunk: bool,
) -> Result<NodeOpt<'pg>, SiftError> {
    match name {
        Some(name) => with_cstr(name, |s| expressions::target_entry(expr, resno, Some(s), resjunk)),
        None => expressions::target_entry(expr, resno, None, resjunk),
    }
}

pub fn collect_and_clauses<'pg>(quals: NodeOpt<'pg>, out: &mut Vec<NodeOpt<'pg>>) -> Result<(), SiftError> {
    if quals.is_none() {
        return Ok(());
    }
    let (_, k, _) = node_tags(quals.as_ptr());
    if k == crate::plan::cte::leaf::NK_BOOL
        && fd_get(quals.as_ptr(), crate::plan::cte::leaf::FD_BOOL_OP) == crate::plan::cte::leaf::PG_BOOL_AND
    {
        for arg in node_list(child(quals, super::leaf::FD_BOOL_ARGS)).iter() {
            collect_and_clauses(arg, out)?;
        }
    } else {
        out.push(quals);
    }
    Ok(())
}

pub fn unwrap_relabel(mut n: NodeOpt<'_>) -> NodeOpt<'_> {
    while n.is_some() && node_tags(n.as_ptr()).1 == super::leaf::NK_RELABEL {
        n = super::leaf::child(n, super::leaf::FD_RELABEL_ARG);
    }
    n
}
fn is_tz_calendar_fn(fid: u32) -> bool {
    matches!(
        fid,
        F_DATE_TIMESTAMPTZ
            | F_TIMESTAMPTZ_DATE
            | F_TIMESTAMPTZ_TIMESTAMP
            | F_TIMESTAMP_TIMESTAMPTZ
            | F_DATE_TRUNC_TEXT_TIMESTAMPTZ
            | F_TIMESTAMPTZ_PL_INTERVAL
            | F_TIMESTAMPTZ_MI_INTERVAL
            | F_INTERVAL_PL_TIMESTAMPTZ
    )
}
pub fn make_int_const(typid: u32, is_i32: bool, val: i64) -> Result<*mut PgNode, SiftError> {
    expressions::make_const(u64::from(typid), u64::from(is_i32), val as u64).map(|p: NodeOpt<'_>| p.as_ptr())
}
pub fn planner_replaces(n: *mut PgNode) -> Result<bool, SiftError> {
    deep_walk_with(n, None, 0, true, PlannerReplacesVisitor)
}
pub fn strip_sublinks(node: NodeOpt<'_>, strip_sl: bool) -> Result<(), SiftError> {
    strip_sublinks_rec(node, strip_sl, -1)
}
pub fn cte_kept(te: NodeOpt<'_>, all: bool, used: NodeOpt<'_>) -> bool {
    all || fd_get(te.as_ptr(), FD_TE_SGREF) != 0
        || p_bms_member(used.as_ptr(), read::tle_resno(crate::pg::tagged(te).and_then(|node| node.cast())) as i32)
}
fn col_refs_walk<'pg>(n: NodeOpt<'pg>, st: &mut ColRefsState<'pg>) -> Result<(), SiftError> {
    col_refs_walk_at(n, None, st)
}
fn col_refs_walk_at<'pg>(n: NodeOpt<'pg>, flags: Option<i32>, st: &mut ColRefsState<'pg>) -> Result<(), SiftError> {
    deep_walk(n.as_ptr(), flags, 10, true, &mut |raw| {
        col_refs_visit_tagged(unsafe { borrow_node(raw) }, node_tags(raw).1, st)
    })?;
    Ok(())
}

use sift_pg_base::pg::borrow::PgRefOpt;
