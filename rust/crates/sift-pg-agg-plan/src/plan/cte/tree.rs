//! Generic PostgreSQL AST tree walker, mutator, `PlannedStmt` walker, and shared
//! CTE tree helpers built on `pl_cte_leaf` (`sift_pg_pl_cte_leaf`).

#![cfg(feature = "host-pg")]

use crate::ile::jsonb;
use crate::pg::NodeOpt;
use crate::pg::borrow_node;
use crate::plan::bridge::pg_ast::{NodePtr, PgCteHost};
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
    QTW_IGNORE_JOINALIASES, arr_set, fd_get, fd_ptr, fd_set, fd_set_ptr, node_tags, p_bms_add, p_bms_member, p_lappend,
    p_list_free, p_list_len, p_list_nth, p_list_of, p_list_slice, with_cstr,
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
    Ok(walk_children(node.as_ptr(), query, flags)?.filter_map(|c| unsafe { PgRef::from_raw(c) }))
}

pub fn walk_children(
    node: *mut PgNode,
    query: bool,
    flags: u64,
) -> Result<impl ExactSizeIterator<Item = *mut PgNode>, SiftError> {
    tree_children(node, query, false, flags)
}

/// Walks a node tree tracking Query sublevel depth, passing `(node, depth)` to `f`.
pub fn walk_with_depth<F>(node: NodeOpt<'_>, depth: i32, qtw_flags: u64, f: &mut F) -> Result<bool, SiftError>
where
    F: FnMut(*mut PgNode, i32) -> Result<WalkCtrl, SiftError>,
{
    if node.is_none() {
        return Ok(false);
    }
    if !crate::plan::host::pg::stack_ok() {
        pg::ast_check_stack()?;
    }
    if expressions::const_list(node)? != 0 {
        return Ok(false);
    }
    match f(node.node(), depth)? {
        WalkCtrl::Stop => return Ok(true),
        WalkCtrl::Skip => return Ok(false),
        WalkCtrl::Recurse => {}
    }
    let is_q = node_tags(node.node()).1 == NK_QUERY;
    let nd = if is_q { depth + 1 } else { depth };
    if !is_q {
        if let Some(hit) = client::try_visit_expr_children(node.node(), false, |c| {
            walk_with_depth(unsafe { borrow_node(c) }, nd, qtw_flags, f)
        })? {
            return Ok(hit);
        }
    }
    let flags = if is_q { qtw_flags } else { 0 };
    for c in walk_children(node.node(), is_q, flags)? {
        if walk_with_depth(unsafe { borrow_node(c) }, nd, qtw_flags, f)? {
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

fn plan_walk_rec<F>(p: NodeOpt<'_>, in_nl_inner: bool, visit: &mut F) -> Result<bool, SiftError>
where
    F: FnMut(*mut PgNode, bool) -> Result<PlanWalkAct, SiftError>,
{
    if p.is_none() {
        return Ok(false);
    }
    if !crate::plan::host::pg::stack_ok() {
        pg::ast_check_stack()?;
    }
    match visit(p.node(), in_nl_inner)? {
        PlanWalkAct::Stop => return Ok(true),
        PlanWalkAct::Skip => return Ok(false),
        PlanWalkAct::Continue => {}
    }
    let (_, _, pk) = node_tags(p.node());
    let children = match pk {
        20 => fd_ptr(p.node(), crate::plan::cte::leaf::FD_CSCAN_PLANS),
        21 => fd_ptr(p.node(), crate::plan::cte::leaf::FD_APP_PLANS),
        22 => fd_ptr(p.node(), crate::plan::cte::leaf::FD_MAPP_PLANS),
        _ => ptr::null_mut(),
    };
    for &c in p_list_slice(children) {
        if plan_walk_rec(unsafe { borrow_node(c) }, in_nl_inner, visit)? {
            return Ok(true);
        }
    }
    if pk == 7 {
        let sub = fd_ptr(p.node(), FD_SUBQ_SUBPLAN);
        if plan_walk_rec(unsafe { borrow_node(sub) }, in_nl_inner, visit)? {
            return Ok(true);
        }
    }
    if plan_walk_rec(crate::plan::cte::leaf::child(p, FD_PLAN_LEFT), in_nl_inner, visit)? {
        return Ok(true);
    }
    plan_walk_rec(crate::plan::cte::leaf::child(p, FD_PLAN_RIGHT), in_nl_inner || pk == 3, visit)
}

pub fn stmt_walk<F>(stmt: *mut PgNode, visit: &mut F) -> Result<bool, SiftError>
where
    F: FnMut(*mut PgNode, bool) -> Result<PlanWalkAct, SiftError>,
{
    if stmt.is_null() {
        return Ok(false);
    }
    if plan_walk_rec(unsafe { borrow_node(fd_ptr(stmt, FD_PSTMT_TREE)) }, false, visit)? {
        return Ok(true);
    }
    for &sp in p_list_slice(fd_ptr(stmt, FD_PSTMT_SUBPLANS)) {
        if plan_walk_rec(unsafe { borrow_node(sp) }, false, visit)? {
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
    fn visit(&mut self, x: *mut PgNode) -> Result<WalkCtrl, SiftError> {
        let (_, k, _) = node_tags(x);
        Ok(if k == NK_PARAM || k == NK_SUBLINK { WalkCtrl::Stop } else { WalkCtrl::Recurse })
    }
}

pub fn no_sql_func(n: NodeOpt<'_>) -> Result<bool, SiftError> {
    let found = walk_expr(n.node(), true, &mut |x| {
        let (_, k, _) = node_tags(x);
        if k == NK_QUERY {
            return Ok(WalkCtrl::Skip);
        }
        if k == NK_FUNC {
            let fid = read::func_id(x);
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
    let rte = expressions::new_rte()?.node();
    fd_set(rte, FD_RTE_KIND, PG_RTE_VALUES);
    let alias = with_cstr("cte", |s| {
        expressions::make_alias(unsafe { borrow_node(s) }, Default::default()).map(|p: NodeOpt<'_>| p.node())
    })?;
    fd_set_ptr(rte, FD_RTE_EREF, alias);
    fd_set_ptr(rte, FD_RTE_SEC_QUALS, sec_quals.node());
    Ok(rte)
}

fn strip_sublinks_rec(node: NodeOpt<'_>, strip_sl: bool, depth: i32) -> Result<(), SiftError> {
    if node.is_none() {
        return Ok(());
    }
    if !crate::plan::host::pg::stack_ok() {
        pg::ast_check_stack()?;
    }
    let (_, k, _) = node_tags(node.node());
    if strip_sl && depth == 0 && k == NK_SUBLINK {
        let sub = fd_ptr(node.node(), FD_SL_SUBSELECT);
        if !sub.is_null() && node_tags(sub).1 == NK_QUERY {
            let clean = expressions::new_query()?.node();
            fd_set(clean, FD_Q_CMD_TYPE, PG_CMD_SELECT);
            fd_set(clean, FD_Q_HAS_AGGS, checks::query_one_row(unsafe { borrow_node(sub) })?);
            let slt = fd_get(node.node(), FD_SL_TYPE);
            let tlist = read::query_target_list(sub).cast::<PgNode>();
            if (slt == PG_SL_ARRAY || slt == PG_SL_EXPR) && !tlist.is_null() {
                let e = read::tle_expr(p_list_nth(tlist, 0));
                let ti = expressions::expression_info(unsafe { borrow_node(e) })?;
                let nc_node = expressions::null_const(ti[0], ti[1], ti[2])?;

                let te = expressions::target_entry(nc_node, 1, Default::default(), 0)?.node();
                fd_set_ptr(clean, FD_Q_TLIST, p_lappend(ptr::null_mut(), te)?);
            }
            fd_set_ptr(node.node(), FD_SL_SUBSELECT, clean);
        }
        return strip_sublinks_rec(crate::plan::cte::leaf::child(node, FD_SL_TESTEXPR), strip_sl, depth);
    }
    if k == NK_QUERY {
        let nd = depth + 1;
        let rt = read::query_rtable(node.node()).cast::<PgNode>();
        for (i, rte) in crate::plan::host::client::list_ptrs(rt).enumerate() {
            let rk = read::rte_kind(rte);
            let is_sub = nd == 0 && rk == PG_RTE_SUBQUERY;
            let is_cte =
                rk == PG_RTE_CTE && fd_get(rte, FD_RTE_SELF_REF) == 0 && (fd_get(rte, FD_RTE_CTE_LVL) as i32) >= nd;
            if is_sub || is_cte {
                let dummy = dummy_cte_rte(unsafe { borrow_node(fd_ptr(rte, FD_RTE_SEC_QUALS)) })?;
                let slot = expressions::list_slot(unsafe { borrow_node(rt) }, i as u64)?;
                arr_set(slot, 8, 0, crate::plan::join::pg::u64_p(dummy))?;
            }
        }
        let kids = walk_children(node.node(), true, QTW_IGNORE_JOINALIASES | QTW_IGNORE_CTE_SUBQUERIES)?;
        for c in kids {
            strip_sublinks_rec(unsafe { borrow_node(c) }, strip_sl, nd)?;
        }
        return Ok(());
    }
    for c in walk_children(node.node(), false, 0)? {
        strip_sublinks_rec(unsafe { borrow_node(c) }, strip_sl, depth)?;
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
    let (_, k, _) = node_tags(n.node());
    if matches!(k, NK_LIST | NK_FROM | NK_JOIN | NK_TE) || k == crate::plan::cte::leaf::NK_CTE {
        for c in walk_children(n.node(), false, 0)? {
            kept_col_refs_walk(unsafe { borrow_node(c) }, st)?;
        }
        return Ok(());
    }
    if k == NK_QUERY || !planner_replaces(n.node())? {
        col_refs_walk(n, st)?;
    }
    Ok(())
}

struct ColRefsVisitor<'a, 'pg> {
    st: &'a mut ColRefsState<'pg>,
}

impl WalkVisitor for ColRefsVisitor<'_, '_> {
    #[inline(always)]
    fn visit(&mut self, p: *mut PgNode) -> Result<WalkCtrl, SiftError> {
        col_refs_visit_tagged(unsafe { borrow_node(p) }, node_tags(p).1, self.st)
    }

    #[inline(always)]
    fn visit_tagged(&mut self, p: *mut PgNode, ast: u8) -> Result<WalkCtrl, SiftError> {
        col_refs_visit_tagged(unsafe { borrow_node(p) }, ast, self.st)
    }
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
                for c in walk_children(q.node(), true, QTW_IGNORE_JOINALIASES)? {
                    kept_col_refs_walk(unsafe { borrow_node(c) }, st)?;
                }
            } else {
                deep_walk_with(q.node(), Some(QTW_IGNORE_JOINALIASES as i32), 10, true, ColRefsVisitor { st })?;
            }
            st.qstack.remove(0);
            st.depth -= 1;
        }
        _ => return Ok(WalkCtrl::Recurse),
    }
    Ok(WalkCtrl::Skip)
}

fn col_refs_var<'pg>(n: NodeOpt<'pg>, st: &mut ColRefsState<'pg>) -> Result<(), SiftError> {
    let vno = read::var_no(n.node()) as u32;
    let vlvl = read::var_levelsup(n.node()) as i32;
    let vatt = read::var_attno(n.node()) as i32;
    if vno == st.varno && vlvl == st.depth {
        if vatt <= 0 {
            st.all = true;
        } else {
            st.cols = unsafe { borrow_node(p_bms_add(st.cols.node(), vatt)?) };
        }
        return Ok(());
    }
    if (vlvl as usize) < st.qstack.len() {
        let vq = st.qstack[vlvl as usize];
        let rt = read::query_rtable(vq.node()).cast::<PgNode>();
        let rlen = p_list_len(rt);
        if vno >= 1 && (vno as usize) <= rlen {
            let rte = p_list_nth(rt, (vno - 1) as usize).cast::<PgNode>();
            if read::rte_kind(rte) == PG_RTE_JOIN {
                let javs = fd_ptr(rte, FD_RTE_JOINALIASVARS);
                let jlen = p_list_len(javs) as i32;
                if vatt < 0 || vatt > jlen {
                    st.all = true;
                    return Ok(());
                }
                let saved_depth = st.depth;
                let saved_stack = core::mem::take(&mut st.qstack);
                st.qstack = sift_host::StackVec::from_slice(&saved_stack[vlvl as usize..]);
                st.depth -= vlvl;
                let target = if vatt == 0 { javs } else { p_list_nth(javs, (vatt - 1) as usize).cast::<PgNode>() };
                let res = col_refs_walk(unsafe { borrow_node(target) }, st);
                st.qstack = saved_stack;
                st.depth = saved_depth;
                return res;
            }
        }
    }
    Ok(())
}

pub fn child_cols_read(
    q: NodeOpt<'_>,
    rti: u32,
    all: bool,
    used: NodeOpt<'_>,
    folded_cache: NodeOpt<'_>,
    guaranteed: bool,
) -> Result<(*mut PgNode, bool), SiftError> {
    let mut qstack = sift_host::StackVec::new();
    qstack.push(q);
    let mut st = ColRefsState { varno: rti, depth: 0, qstack, all: false, guaranteed, folded_cache, cols: None };
    for &te in p_list_slice(read::query_target_list(q.node()).cast()) {
        if cte_kept(unsafe { borrow_node(te) }, all, used) {
            let e = unsafe { borrow_node(read::tle_expr(te)) };
            if guaranteed {
                kept_col_refs_walk(e, &mut st)?;
            } else {
                col_refs_walk(e, &mut st)?;
            }
        }
    }
    let q_sz = (expressions::plan_sizes()? >> 32) & 0xffff;
    let rest = expressions::alloc_zero(q_sz)?;
    expressions::copy_bytes(rest, q.node(), q_sz)?;
    fd_set(rest, FD_Q_TLIST, 0);
    let kids = walk_children(rest, true, QTW_IGNORE_JOINALIASES)?;
    for c in kids {
        if guaranteed {
            kept_col_refs_walk(unsafe { borrow_node(c) }, &mut st)?;
        } else {
            col_refs_walk(unsafe { borrow_node(c) }, &mut st)?;
        }
    }
    pg::free(rest)?;
    Ok((st.cols.node(), st.all))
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
    let out = mutate_expr(expr.node(), &mut |n| {
        if !ok {
            return Ok(Some(ptr::null_mut()));
        }
        match subst(unsafe { borrow_node(n) })? {
            ExprSubst::Replace(node) => return Ok(Some(node.node())),
            ExprSubst::Keep if !matches!(node_tags(n).1, NK_PARAM | NK_SUBLINK | NK_QUERY) => {
                return Ok(None);
            }
            ExprSubst::Keep | ExprSubst::Refuse => ok = false,
        }
        Ok(Some(ptr::null_mut()))
    })?;
    Ok(ok.then_some(unsafe { borrow_node(out) }))
}

pub fn remap_reader_expr<'pg>(
    expr: NodeOpt<'pg>,
    body: NodeOpt<'pg>,
    rti: u32,
    depth: i32,
    plain_cols: bool,
) -> Result<Option<NodeOpt<'pg>>, SiftError> {
    let body_tlist = read::query_target_list(body.node()).cast::<PgNode>();
    let body_rt = read::query_rtable(body.node()).cast::<PgNode>();
    substitute_expr(expr, |n| {
        let (_, k, _) = node_tags(n.node());
        if k == NK_VAR {
            let vlvl = read::var_levelsup(n.node()) as i32;
            let vno = read::var_no(n.node()) as u32;
            let vatt = read::var_attno(n.node()) as i32;
            let te = if vlvl == depth && vno == rti && vatt > 0 {
                expressions::target_by_resno(unsafe { borrow_node(body_tlist) }, vatt as u64)?.node()
            } else {
                ptr::null_mut()
            };
            if te.is_null() || read::tle_resjunk(te) != 0 {
                return Ok(ExprSubst::Refuse);
            }
            let e = read::tle_expr(te);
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
            return Ok(ExprSubst::Replace(expressions::copy_node(unsafe { borrow_node(e) })?));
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
    let strip = |node: *mut PgNode, raises: &mut bool| -> Result<*mut PgNode, SiftError> {
        mutate_expr(node, &mut |n| {
            if *raises {
                return Ok(Some(ptr::null_mut()));
            }
            if node_tags(n).1 == NK_AGGREF && fd_get(n, FD_AGG_LVLSUP) == 0 {
                let mut host = PgCteHost::default();
                let fok = float_fold && run_float_agg_ok(&mut host, unsafe { borrow_node(n) }, chk, false)?;
                if !fok {
                    let ar = !rest_only && checks::agg_raises(crate::plan::join::pg::u64_p(n))? != 0;
                    let l3 = p_list_of(&[
                        unsafe { borrow_node(fd_ptr(n, FD_AGG_DIRECTARGS)) },
                        unsafe { borrow_node(read::agg_args(n)) },
                        unsafe { borrow_node(fd_ptr(n, FD_AGG_FILTER)) },
                    ])?;
                    let er = checks::query_expr_raises(chk, unsafe { borrow_node(l3) })? != 0;
                    p_list_free(l3);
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
    let tl = if skip_tlist { ptr::null_mut() } else { strip(read::query_target_list(chk.node()).cast(), &mut raises)? };
    fd_set_ptr(chk.node(), FD_Q_TLIST, tl);
    let hv = strip(fd_ptr(chk.node(), FD_Q_HAVING), &mut raises)?;
    fd_set_ptr(chk.node(), FD_Q_HAVING, hv);
    if raises {
        return Ok(true);
    }
    let l2 = p_list_of(&[unsafe { borrow_node(tl) }, unsafe { borrow_node(hv) }])?;
    let mr = checks::query_expr_raises(chk, unsafe { borrow_node(l2) })? != 0;
    p_list_free(l2);
    Ok(mr)
}

pub fn body_may_raise(chk: NodeOpt<'_>) -> Result<bool, SiftError> {
    let clean = if checks::jsonb_srf(chk)? != 0 {
        let c = expressions::copy_node(chk)?.node();
        jsonb::strip_srfs(c, ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), ptr::null_mut())?;
        c
    } else {
        chk.node()
    };
    if checks::query_raises(unsafe { borrow_node(clean) })? == 0 {
        return Ok(false);
    }
    let jt = fd_ptr(clean, FD_Q_JOINTREE);
    if jt.is_null()
        || fd_ptr(jt, crate::plan::cte::leaf::FD_FROM_QUALS).is_null()
        || checks::sorts_raise(unsafe { borrow_node(clean) })? != 0
    {
        return Ok(true);
    }
    let q_sz = (expressions::plan_sizes()? >> 32) & 0xffff;
    let rest = expressions::alloc_zero(q_sz)?;
    expressions::copy_bytes(rest, clean, q_sz)?;
    for &f in &[FD_Q_TLIST, FD_Q_WCLAUSE, FD_Q_GCLAUSE, FD_Q_DCLAUSE, FD_Q_SCLAUSE, FD_Q_HAVING] {
        fd_set(rest, f, 0);
    }
    let rr = checks::query_raises(unsafe { borrow_node(rest) })? != 0;
    pg::free(rest)?;
    if rr {
        return Ok(true);
    }
    let l2 = p_list_of(&[unsafe { borrow_node(read::query_target_list(clean)) }, unsafe {
        borrow_node(fd_ptr(clean, FD_Q_HAVING))
    }])?;
    let mr = checks::query_expr_raises(unsafe { borrow_node(clean) }, unsafe { borrow_node(l2) })? != 0;
    p_list_free(l2);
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
    let rlen = p_list_len(row.node()) as i32;
    substitute_expr(expr, |n| {
        if fn_ptr.is_some() && n == fn_ptr {
            if fn_val.is_some() {
                return Ok(ExprSubst::Replace(expressions::copy_node(fn_val)?));
            }
            return Ok(ExprSubst::Refuse);
        }
        let (_, k, _) = node_tags(n.node());
        if k == NK_VAR {
            let vlvl = read::var_levelsup(n.node()) as i32;
            let vno = read::var_no(n.node()) as u32;
            let vatt = read::var_attno(n.node()) as i32;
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
            return Ok(ExprSubst::Replace(expressions::copy_node(unsafe {
                borrow_node(p_list_nth(row.node(), (vatt - 1) as usize))
            })?));
        }
        Ok(ExprSubst::Keep)
    })
}

pub fn fold_values_expr<'pg>(n: NodeOpt<'pg>) -> Result<Option<NodeOpt<'pg>>, SiftError> {
    let Some(mut folded) = PgCteHost::default().fold_spine_expr(n)? else { return Ok(None) };
    if folded.is_some() && client::node_tags(folded.node(), false).1 != NK_CONST {
        let bad = walk_expr(folded.node(), true, &mut |x| {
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
                    read::func_id(x) as u32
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
            let ev = pg::evaluate_node(1, folded.node())?;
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
    expressions::null_const(ti[0], ti[1], ti[2]).map(|p: NodeOpt<'_>| p.node())
}

pub use crate::plan::bridge::pg::make_var;

pub fn make_tle(expr: NodeOpt<'_>, resno: i16, name: Option<&str>, resjunk: bool) -> Result<*mut PgNode, SiftError> {
    if let Some(s) = name {
        with_cstr(s, |sp| {
            expressions::target_entry(expr, resno as i64 as u64, unsafe { borrow_node(sp) }, u64::from(resjunk))
                .map(|p| p.node())
        })
    } else {
        expressions::target_entry(expr, resno as i64 as u64, Default::default(), u64::from(resjunk)).map(|p| p.node())
    }
}

pub fn collect_and_clauses<'pg>(quals: NodeOpt<'pg>, out: &mut Vec<NodeOpt<'pg>>) -> Result<(), SiftError> {
    if quals.is_none() {
        return Ok(());
    }
    let (_, k, _) = node_tags(quals.node());
    if k == crate::plan::cte::leaf::NK_BOOL
        && fd_get(quals.node(), crate::plan::cte::leaf::FD_BOOL_OP) == crate::plan::cte::leaf::PG_BOOL_AND
    {
        for &arg in p_list_slice(fd_ptr(quals.node(), crate::plan::cte::leaf::FD_BOOL_ARGS)) {
            collect_and_clauses(unsafe { borrow_node(arg) }, out)?;
        }
    } else {
        out.push(quals);
    }
    Ok(())
}

pub fn unwrap_relabel(mut n: *mut PgNode) -> *mut PgNode {
    while !n.is_null() && node_tags(n).1 == crate::plan::cte::leaf::NK_RELABEL {
        n = fd_ptr(n, crate::plan::cte::leaf::FD_RELABEL_ARG);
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
    expressions::make_const(u64::from(typid), u64::from(is_i32), val as u64).map(|p: NodeOpt<'_>| p.node())
}
pub fn make_bool_const(v: bool) -> Result<*mut PgNode, SiftError> {
    expressions::bool_const(u64::from(v)).map(|p: NodeOpt<'_>| p.node())
}
pub fn planner_replaces(n: *mut PgNode) -> Result<bool, SiftError> {
    deep_walk_with(n, None, 0, true, PlannerReplacesVisitor)
}
pub fn strip_sublinks(node: NodeOpt<'_>, strip_sl: bool) -> Result<(), SiftError> {
    strip_sublinks_rec(node, strip_sl, -1)
}
pub fn cte_kept(te: NodeOpt<'_>, all: bool, used: NodeOpt<'_>) -> bool {
    all || fd_get(te.node(), FD_TE_SGREF) != 0 || p_bms_member(used.node(), read::tle_resno(te.node()) as i32)
}
fn col_refs_walk<'pg>(n: NodeOpt<'pg>, st: &mut ColRefsState<'pg>) -> Result<(), SiftError> {
    deep_walk_with(n.node(), None, 10, true, ColRefsVisitor { st })?;
    Ok(())
}
