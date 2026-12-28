//! Generic PostgreSQL AST tree walker, mutator, `PlannedStmt` walker, and shared
//! CTE tree helpers built on `pl_cte_leaf` (`sift_pg_pl_cte_leaf`).

#![cfg(feature = "host-pg")]

use crate::ile::jsonb;
use crate::plan::bridge::ir::pg_ptr;
use crate::plan::cte::fold;
use crate::plan::cte::leaf::fd_ptr;
use crate::plan::cte::leaf::fd_set_ptr;
pub use crate::plan::cte::tree_walk::WalkCtrl;
use crate::plan::cte::tree_walk::{WalkVisitor, deep_mutate, deep_walk, deep_walk_with};
use crate::plan::host::client;
use crate::plan::host::cte;
use crate::plan::host::cte::expressions;
use crate::plan::host::pg;
use crate::plan::host::scope::shape::checks;
use core::ffi::c_void;
use sift_abi::PgNode;
use sift_pg_core::sys::crt::host_cb;
use sift_plan_ir::pg_ast::PgPtr;

use sift_host::SiftError;
use sift_plan_ir::cte::fold_driver::run_fold_consts;
use sift_plan_ir::cte::read_eval_driver::run_float_agg_ok;

use crate::plan::bridge::pg_ast::PgCteHost;
use crate::plan::consts::{
    F_INTERVAL_PL_TIMESTAMPTZ, F_TIMESTAMPTZ_MI_INTERVAL, F_TIMESTAMPTZ_PL_INTERVAL,
};
use crate::plan::cte::leaf::{
    F_DATE_TIMESTAMPTZ, F_DATE_TRUNC_TEXT_TIMESTAMPTZ, F_TIMESTAMP_TIMESTAMPTZ, F_TIMESTAMPTZ_DATE,
    F_TIMESTAMPTZ_TIMESTAMP, FD_AGG_COLLID, FD_AGG_DIRECTARGS, FD_AGG_FILTER, FD_AGG_LVLSUP,
    FD_AGG_TYPE, FD_PLAN_LEFT, FD_PLAN_RIGHT, FD_PSTMT_SUBPLANS, FD_PSTMT_TREE, FD_Q_CMD_TYPE,
    FD_Q_DCLAUSE, FD_Q_GCLAUSE, FD_Q_HAS_AGGS, FD_Q_HAVING, FD_Q_JOINTREE, FD_Q_SCLAUSE,
    FD_Q_TLIST, FD_Q_WCLAUSE, FD_RTE_CTE_LVL, FD_RTE_EREF, FD_RTE_JOINALIASVARS, FD_RTE_KIND,
    FD_RTE_SEC_QUALS, FD_RTE_SELF_REF, FD_SL_SUBSELECT, FD_SL_TESTEXPR, FD_SL_TYPE,
    FD_SUBQ_SUBPLAN, FD_TE_SGREF, NK_AGGREF, NK_CASETEST, NK_CONST, NK_DISTINCT, NK_FROM, NK_FUNC,
    NK_JOIN, NK_LIST, NK_NULLIF, NK_OP, NK_PARAM, NK_QUERY, NK_SAOP, NK_SQLVAL, NK_SUBLINK, NK_TE,
    NK_VAR, PG_CMD_SELECT, PG_RTE_CTE, PG_RTE_JOIN, PG_RTE_RELATION, PG_RTE_SUBQUERY,
    PG_RTE_VALUES, PG_SL_ARRAY, PG_SL_EXPR, QTW_IGNORE_CTE_SUBQUERIES, QTW_IGNORE_JOINALIASES,
    arr_set, fd_get, fd_set, node_tags, p_bms_add, p_bms_member, p_lappend, p_list_free,
    p_list_len, p_list_make2, p_list_make3, p_list_nth, p_list_slice, with_cstr,
};
use crate::plan::host::client::read;

#[derive(Debug)]
pub struct TreeChildren {
    items: sift_host::StackVec<u64, 16>,
    index: usize,
}

impl TreeChildren {
    pub fn remaining(&mut self) -> &mut [u64] {
        &mut self.items[self.index..]
    }
}

impl Iterator for TreeChildren {
    type Item = u64;

    #[inline]
    fn next(&mut self) -> Option<u64> {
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
    node: *mut sift_abi::PgNode,
    query: bool,
    mutate: bool,
    flags: u64,
) -> Result<TreeChildren, SiftError> {
    if node.is_null() {
        return Ok(TreeChildren {
            items: sift_host::StackVec::new(),
            index: 0,
        });
    }
    let mut items = sift_host::StackVec::<u64, 16>::new();
    if !query && crate::plan::host::client::try_expr_children_fast(node, mutate, &mut items) {
        return Ok(TreeChildren { items, index: 0 });
    }
    let collect = |buf: &mut [u64]| {
        if !mutate {
            return host_cb::pg_children_into(
                node as usize as u64,
                i32::from(query),
                flags as i32,
                false,
                buf,
            );
        }
        let (n, ptr, cap) = (node, buf.as_mut_ptr().cast(), buf.len());
        if query {
            pg::mutate_query_buffer(n, ptr, cap, false, flags as i32)
        } else {
            pg::mutate_expr_buffer(n, ptr, cap, false)
        }
        .map(|n| n as usize)
    };
    let mut local = [0u64; 16];
    let count = collect(&mut local)?;
    if count <= local.len() {
        items.extend_from_slice(&local[..count]);
    } else {
        items.resize(count, 0);
        collect(items.as_mut_slice())?;
    }
    Ok(TreeChildren { items, index: 0 })
}

pub fn walk_children(
    node: *mut sift_abi::PgNode,
    query: bool,
    flags: u64,
) -> Result<impl ExactSizeIterator<Item = u64>, SiftError> {
    tree_children(node, query, false, flags)
}

/// Walks a node tree tracking Query sublevel depth, passing `(node, depth)` to `f`.
pub fn walk_with_depth<F>(
    node: *mut PgNode,
    depth: i32,
    qtw_flags: u64,
    f: &mut F,
) -> Result<bool, SiftError>
where
    F: FnMut(*mut PgNode, i32) -> Result<WalkCtrl, SiftError>,
{
    if node.is_null() {
        return Ok(false);
    }
    if !crate::plan::host::pg::stack_ok() {
        pg::ast_check_stack()?;
    }
    if expressions::const_list(PgPtr::new(node))? != 0 {
        return Ok(false);
    }
    match f(node, depth)? {
        WalkCtrl::Stop => return Ok(true),
        WalkCtrl::Skip => return Ok(false),
        WalkCtrl::Recurse => {}
    }
    let is_q = node_tags(node.cast()).1 == NK_QUERY;
    let nd = if is_q { depth + 1 } else { depth };
    if !is_q {
        if let Some(hit) =
            client::try_visit_expr_children(node.cast::<sift_abi::PgNode>(), false, |c| {
                walk_with_depth(c as usize as *mut PgNode, nd, qtw_flags, f)
            })?
        {
            return Ok(hit);
        }
    }
    let flags = if is_q { qtw_flags } else { 0 };
    for c in walk_children(node.cast(), is_q, flags)? {
        if walk_with_depth(c as usize as *mut PgNode, nd, qtw_flags, f)? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn walk_expr<F>(node: u64, skip_const_list: bool, f: &mut F) -> Result<bool, SiftError>
where
    F: FnMut(u64) -> Result<WalkCtrl, SiftError>,
{
    deep_walk(
        node as usize as *mut sift_abi::PgNode,
        None,
        0,
        skip_const_list,
        f,
    )
}

pub fn walk_query<F>(
    q: *mut sift_abi::PgNode,
    qtw_flags: u64,
    skip_const_list: bool,
    f: &mut F,
) -> Result<bool, SiftError>
where
    F: FnMut(u64) -> Result<WalkCtrl, SiftError>,
{
    deep_walk(q, Some(qtw_flags as i32), 0, skip_const_list, f)
}

/// Mutates an expression tree using `f(node) -> Result<Option<u64>, SiftError>`.
/// Returning `Some(replacement)` substitutes the node; `None` recurses via PG's mutator.
pub fn mutate_expr<F>(node: *mut sift_abi::PgNode, f: &mut F) -> Result<u64, SiftError>
where
    F: FnMut(u64) -> Result<Option<u64>, SiftError>,
{
    deep_mutate(node, false, 0, f)
}

pub fn mutate_query<F>(
    q: *mut sift_abi::PgNode,
    qtw_flags: u64,
    f: &mut F,
) -> Result<u64, SiftError>
where
    F: FnMut(u64) -> Result<Option<u64>, SiftError>,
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

fn plan_walk_rec<F>(
    p: *mut sift_abi::PgNode,
    in_nl_inner: bool,
    visit: &mut F,
) -> Result<bool, SiftError>
where
    F: FnMut(*mut sift_abi::PgNode, bool) -> Result<PlanWalkAct, SiftError>,
{
    if p.is_null() {
        return Ok(false);
    }
    if !crate::plan::host::pg::stack_ok() {
        pg::ast_check_stack()?;
    }
    match visit(p, in_nl_inner)? {
        PlanWalkAct::Stop => return Ok(true),
        PlanWalkAct::Skip => return Ok(false),
        PlanWalkAct::Continue => {}
    }
    let (_, _, pk) = node_tags(p);
    let children = match pk {
        20 => fd_get(p, crate::plan::cte::leaf::FD_CSCAN_PLANS),
        21 => fd_get(p, crate::plan::cte::leaf::FD_APP_PLANS),
        22 => fd_get(p, crate::plan::cte::leaf::FD_MAPP_PLANS),
        _ => 0,
    };
    for &c in p_list_slice(children as usize as *mut sift_abi::PgNode) {
        if plan_walk_rec(c as usize as *mut sift_abi::PgNode, in_nl_inner, visit)? {
            return Ok(true);
        }
    }
    if pk == 7 {
        let sub = fd_ptr(p, FD_SUBQ_SUBPLAN);
        if plan_walk_rec(sub, in_nl_inner, visit)? {
            return Ok(true);
        }
    }
    if plan_walk_rec(fd_ptr(p, FD_PLAN_LEFT), in_nl_inner, visit)? {
        return Ok(true);
    }
    plan_walk_rec(fd_ptr(p, FD_PLAN_RIGHT), in_nl_inner || pk == 3, visit)
}

pub fn stmt_walk<F>(stmt: *mut sift_abi::PgNode, visit: &mut F) -> Result<bool, SiftError>
where
    F: FnMut(*mut sift_abi::PgNode, bool) -> Result<PlanWalkAct, SiftError>,
{
    if stmt.is_null() {
        return Ok(false);
    }
    if plan_walk_rec(fd_ptr(stmt, FD_PSTMT_TREE), false, visit)? {
        return Ok(true);
    }
    for &sp in p_list_slice(fd_ptr(stmt, FD_PSTMT_SUBPLANS)) {
        if plan_walk_rec(sp as usize as *mut sift_abi::PgNode, false, visit)? {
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
    fn visit(&mut self, x: u64) -> Result<WalkCtrl, SiftError> {
        let (_, k, _) = node_tags(x as usize as *mut sift_abi::PgNode);
        Ok(if k == NK_PARAM || k == NK_SUBLINK {
            WalkCtrl::Stop
        } else {
            WalkCtrl::Recurse
        })
    }
}

pub fn planner_replaces(n: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    deep_walk_with(n as usize as u64, None, 0, true, PlannerReplacesVisitor)
}

pub fn no_sql_func(n: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    let found = walk_expr((n) as usize as u64, true, &mut |x| {
        let (_, k, _) = node_tags(x as usize as *mut sift_abi::PgNode);
        if k == NK_QUERY {
            return Ok(WalkCtrl::Skip);
        }
        if k == NK_FUNC {
            let fid = read::func_id(x as usize as *mut sift_abi::PgNode);
            let fl = cte::procedure_flags(fid)?;
            if (fl & 4) != 0 {
                return Ok(WalkCtrl::Stop);
            }
        }
        Ok(WalkCtrl::Recurse)
    })?;
    Ok(!found)
}

pub fn dummy_cte_rte(sec_quals: u64) -> Result<u64, SiftError> {
    let rte = expressions::new_rte()?.raw.cast::<sift_abi::PgNode>();
    fd_set(rte, FD_RTE_KIND, PG_RTE_VALUES)?;
    let alias = with_cstr("cte", |s| {
        expressions::make_alias(PgPtr::new(s), Default::default())
            .map(|p: PgPtr| p.raw.cast::<sift_abi::PgNode>())
    })?;
    fd_set_ptr(rte, FD_RTE_EREF, alias)?;
    fd_set(rte, FD_RTE_SEC_QUALS, sec_quals)?;
    Ok((rte) as usize as u64)
}

fn strip_sublinks_rec(
    node: *mut sift_abi::PgNode,
    strip_sl: bool,
    depth: i32,
) -> Result<(), SiftError> {
    if node.is_null() {
        return Ok(());
    }
    if !crate::plan::host::pg::stack_ok() {
        pg::ast_check_stack()?;
    }
    let (_, k, _) = node_tags(node);
    if strip_sl && depth == 0 && k == NK_SUBLINK {
        let sub = fd_ptr(node, FD_SL_SUBSELECT).cast::<PgNode>();
        if !sub.is_null() && node_tags(sub.cast()).1 == NK_QUERY {
            let clean = expressions::new_query()?.raw.cast::<sift_abi::PgNode>();
            fd_set(clean, FD_Q_CMD_TYPE, PG_CMD_SELECT)?;
            fd_set(
                clean,
                FD_Q_HAS_AGGS,
                checks::query_one_row(PgPtr::new(sub))?,
            )?;
            let slt = fd_get(node, FD_SL_TYPE);
            let tlist = read::query_target_list(sub).cast::<sift_abi::PgNode>();
            if (slt == PG_SL_ARRAY || slt == PG_SL_EXPR) && !tlist.is_null() {
                let e = read::tle_expr(p_list_nth(tlist, 0));
                let ti = expressions::expression_info(PgPtr::new(e))?;
                let nc = expressions::null_const(ti[0], ti[1], ti[2])?.raw;
                let te = expressions::target_entry(PgPtr::new(nc), 1, Default::default(), 0)?
                    .raw
                    .cast::<sift_abi::PgNode>();
                fd_set(clean, FD_Q_TLIST, p_lappend(0, (te) as usize as u64)?)?;
            }
            fd_set_ptr(node, FD_SL_SUBSELECT, clean)?;
        }
        return strip_sublinks_rec(fd_ptr(node, FD_SL_TESTEXPR), strip_sl, depth);
    }
    if k == NK_QUERY {
        let nd = depth + 1;
        let rt = read::query_rtable(node).cast::<PgNode>();
        let n = p_list_len(rt.cast());
        for i in 0..n {
            let rte = p_list_nth(rt.cast(), i).cast::<sift_abi::PgNode>();
            let rk = read::rte_kind(rte);
            let is_sub = nd == 0 && rk == PG_RTE_SUBQUERY;
            let is_cte = rk == PG_RTE_CTE
                && fd_get(rte, FD_RTE_SELF_REF) == 0
                && (fd_get(rte, FD_RTE_CTE_LVL) as i32) >= nd;
            if is_sub || is_cte {
                let dummy = dummy_cte_rte(fd_get(rte, FD_RTE_SEC_QUALS))?;
                let slot = expressions::list_slot(PgPtr::new(rt), i as u64)?;
                arr_set(slot, 8, 0, dummy)?;
            }
        }
        let kids = walk_children(
            node,
            true,
            QTW_IGNORE_JOINALIASES | QTW_IGNORE_CTE_SUBQUERIES,
        )?;
        for c in kids {
            strip_sublinks_rec(c as usize as *mut sift_abi::PgNode, strip_sl, nd)?;
        }
        return Ok(());
    }
    for c in walk_children(node, false, 0)? {
        strip_sublinks_rec(c as usize as *mut sift_abi::PgNode, strip_sl, depth)?;
    }
    Ok(())
}

pub fn strip_sublinks(node: *mut sift_abi::PgNode, strip_sl: bool) -> Result<(), SiftError> {
    strip_sublinks_rec(node, strip_sl, -1)
}

pub fn cte_kept(te: *mut sift_abi::PgNode, all: bool, used: *mut sift_abi::PgNode) -> bool {
    all || fd_get(te, FD_TE_SGREF) != 0 || p_bms_member(used.cast(), read::tle_resno(te) as i32)
}

struct ColRefsState {
    varno: u32,
    depth: i32,
    qstack: sift_host::StackVec<*mut sift_abi::PgNode, 8>,
    all: bool,
    guaranteed: bool,
    folded_cache: *mut sift_abi::PgNode,
    cols: *mut sift_abi::PgNode,
}

fn kept_col_refs_walk(n: *mut PgNode, st: &mut ColRefsState) -> Result<(), SiftError> {
    if n.is_null() || expressions::const_list(PgPtr::new(n))? != 0 {
        return Ok(());
    }
    let (_, k, _) = node_tags(n.cast());
    if matches!(k, NK_LIST | NK_FROM | NK_JOIN | NK_TE) || k == crate::plan::cte::leaf::NK_CTE {
        for c in walk_children(n.cast(), false, 0)? {
            kept_col_refs_walk(c as usize as *mut PgNode, st)?;
        }
        return Ok(());
    }
    if k == NK_QUERY || !planner_replaces(n.cast())? {
        col_refs_walk(n.cast(), st)?;
    }
    Ok(())
}

struct ColRefsVisitor<'a> {
    st: &'a mut ColRefsState,
}

impl WalkVisitor for ColRefsVisitor<'_> {
    #[inline(always)]
    fn visit(&mut self, x: u64) -> Result<WalkCtrl, SiftError> {
        let p = crate::plan::join::pg::p_u64(x);
        col_refs_visit_tagged(p, node_tags(p).1, self.st)
    }

    #[inline(always)]
    fn visit_tagged(&mut self, x: u64, ast: u8) -> Result<WalkCtrl, SiftError> {
        col_refs_visit_tagged(crate::plan::join::pg::p_u64(x), ast, self.st)
    }
}

fn col_refs_walk(n: *mut sift_abi::PgNode, st: &mut ColRefsState) -> Result<(), SiftError> {
    deep_walk_with(
        crate::plan::join::pg::u64_p(n),
        None,
        10,
        true,
        ColRefsVisitor { st },
    )?;
    Ok(())
}

fn col_refs_visit_tagged(
    n: *mut sift_abi::PgNode,
    ast: u8,
    st: &mut ColRefsState,
) -> Result<WalkCtrl, SiftError> {
    match ast {
        NK_VAR => col_refs_var(n, st)?,
        NK_QUERY => {
            let q = if !st.folded_cache.is_null() {
                fold::folded_query_cached_rs(st.folded_cache.cast(), n.cast())?
            } else {
                n
            };
            if q.is_null() {
                return Ok(WalkCtrl::Skip);
            }
            st.depth += 1;
            st.qstack.insert(0, q);
            if st.guaranteed {
                for c in walk_children(q, true, QTW_IGNORE_JOINALIASES)? {
                    kept_col_refs_walk(c as usize as *mut PgNode, st)?;
                }
            } else {
                deep_walk_with(
                    crate::plan::join::pg::u64_p(q),
                    Some(QTW_IGNORE_JOINALIASES as i32),
                    10,
                    true,
                    ColRefsVisitor { st },
                )?;
            }
            st.qstack.remove(0);
            st.depth -= 1;
        }
        _ => return Ok(WalkCtrl::Recurse),
    }
    Ok(WalkCtrl::Skip)
}

fn col_refs_var(n: *mut sift_abi::PgNode, st: &mut ColRefsState) -> Result<(), SiftError> {
    let vno = read::var_no(n) as u32;
    let vlvl = read::var_levelsup(n) as i32;
    let vatt = read::var_attno(n) as i32;
    if vno == st.varno && vlvl == st.depth {
        if vatt <= 0 {
            st.all = true;
        } else {
            st.cols = p_bms_add(st.cols.cast(), vatt)? as usize as *mut sift_abi::PgNode;
        }
        return Ok(());
    }
    if (vlvl as usize) < st.qstack.len() {
        let vq = st.qstack[vlvl as usize];
        let rt = read::query_rtable(vq).cast::<sift_abi::PgNode>();
        let rlen = p_list_len(rt);
        if vno >= 1 && (vno as usize) <= rlen {
            let rte = p_list_nth(rt, (vno - 1) as usize).cast::<sift_abi::PgNode>();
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
                let target = if vatt == 0 {
                    javs
                } else {
                    p_list_nth(javs, (vatt - 1) as usize).cast::<sift_abi::PgNode>()
                };
                let res = col_refs_walk(target, st);
                st.qstack = saved_stack;
                st.depth = saved_depth;
                return res;
            }
        }
    }
    Ok(())
}

pub fn child_cols_read(
    q: *mut sift_abi::PgNode,
    rti: u32,
    all: bool,
    used: *mut sift_abi::PgNode,
    folded_cache: *mut sift_abi::PgNode,
    guaranteed: bool,
) -> Result<(*mut PgNode, bool), SiftError> {
    let mut qstack = sift_host::StackVec::new();
    qstack.push(q);
    let mut st = ColRefsState {
        varno: rti,
        depth: 0,
        qstack,
        all: false,
        guaranteed,
        folded_cache,
        cols: core::ptr::null_mut(),
    };
    for &te in p_list_slice(read::query_target_list(q).cast::<sift_abi::PgNode>()) {
        if cte_kept(te as usize as *mut sift_abi::PgNode, all, used) {
            let e = read::tle_expr(te as usize as *mut sift_abi::PgNode).cast::<sift_abi::PgNode>();
            if guaranteed {
                kept_col_refs_walk(e.cast(), &mut st)?;
            } else {
                col_refs_walk(e, &mut st)?;
            }
        }
    }
    let q_sz = (expressions::plan_sizes()? >> 32) & 0xffff;
    let rest = expressions::alloc_zero(q_sz)?;
    expressions::copy_bytes(rest, q, q_sz)?;
    fd_set(rest, FD_Q_TLIST, 0)?;
    let kids = walk_children(rest, true, QTW_IGNORE_JOINALIASES)?;
    for c in kids {
        if guaranteed {
            kept_col_refs_walk(c as usize as *mut PgNode, &mut st)?;
        } else {
            col_refs_walk(c as usize as *mut sift_abi::PgNode, &mut st)?;
        }
    }
    pg::free(rest)?;
    Ok((st.cols.cast::<PgNode>(), st.all))
}

pub fn remap_reader_expr(
    expr: *mut sift_abi::PgNode,
    body: *mut sift_abi::PgNode,
    rti: u32,
    depth: i32,
    plain_cols: bool,
) -> Result<Option<*mut PgNode>, SiftError> {
    let mut ok = true;
    let body_tlist = read::query_target_list(body).cast::<PgNode>();
    let body_rt = read::query_rtable(body).cast::<sift_abi::PgNode>();
    let out = mutate_expr(expr, &mut |n| {
        if !ok {
            return Ok(Some(0));
        }
        let (_, k, _) = node_tags(n as usize as *mut sift_abi::PgNode);
        if k == NK_VAR {
            let vlvl = read::var_levelsup(n as usize as *mut sift_abi::PgNode) as i32;
            let vno = read::var_no(n as usize as *mut sift_abi::PgNode) as u32;
            let vatt = read::var_attno(n as usize as *mut sift_abi::PgNode) as i32;
            let te = if vlvl == depth && vno == rti && vatt > 0 {
                expressions::target_by_resno(PgPtr::new(body_tlist), vatt as u64)?
                    .raw
                    .cast::<sift_abi::PgNode>()
            } else {
                core::ptr::null_mut::<c_void>().cast()
            };
            if te.is_null() || read::tle_resjunk(te) != 0 {
                ok = false;
                return Ok(Some(0));
            }
            let e = read::tle_expr(te);
            if plain_cols {
                let valid_bv = node_tags(e.cast()).1 == NK_VAR
                    && read::var_levelsup(e) == 0
                    && (read::var_attno(e) as i32) > 0
                    && fd_get(
                        p_list_nth(body_rt, (read::var_no(e) as usize).saturating_sub(1)),
                        FD_RTE_KIND,
                    ) == PG_RTE_RELATION;
                if !valid_bv {
                    ok = false;
                    return Ok(Some(0));
                }
            }
            return Ok(Some(
                (expressions::copy_node(PgPtr::new(e))?.raw) as usize as u64,
            ));
        }
        if matches!(k, NK_PARAM | NK_SUBLINK | NK_QUERY) {
            ok = false;
            return Ok(Some(0));
        }
        Ok(None)
    })? as usize as *mut sift_abi::PgNode;
    Ok(ok.then_some(out.cast::<PgNode>()))
}

pub fn postagg_raises(
    chk: *mut PgNode,
    skip_tlist: bool,
    rest_only: bool,
    float_fold: bool,
) -> Result<bool, SiftError> {
    let mut raises = false;
    let strip = |node: *mut sift_abi::PgNode, raises: &mut bool| -> Result<u64, SiftError> {
        mutate_expr(node, &mut |n| {
            if *raises {
                return Ok(Some(0));
            }
            if node_tags(n as usize as *mut sift_abi::PgNode).1 == NK_AGGREF
                && fd_get(n as usize as *mut sift_abi::PgNode, FD_AGG_LVLSUP) == 0
            {
                let mut host = PgCteHost;
                let fok =
                    float_fold && run_float_agg_ok(&mut host, pg_ptr(n), PgPtr::new(chk), false)?;
                if !fok {
                    let ar = !rest_only && checks::agg_raises(n)? != 0;
                    let l3 = p_list_make3(
                        fd_ptr(n as usize as *mut sift_abi::PgNode, FD_AGG_DIRECTARGS),
                        read::agg_args(n as usize as *mut sift_abi::PgNode).cast(),
                        fd_ptr(n as usize as *mut sift_abi::PgNode, FD_AGG_FILTER),
                    )? as usize as *mut PgNode;
                    let er = checks::query_expr_raises(PgPtr::new(chk), PgPtr::new(l3))? != 0;
                    p_list_free(l3.cast());
                    if ar || er {
                        *raises = true;
                    }
                }
                let p = checks::external_param(
                    fd_get(n as usize as *mut sift_abi::PgNode, FD_AGG_TYPE),
                    (-1i32) as i64 as u64,
                    fd_get(n as usize as *mut sift_abi::PgNode, FD_AGG_COLLID),
                )?;
                return Ok(Some(p as usize as u64));
            }
            Ok(None)
        })
    };
    let tl = if skip_tlist {
        0
    } else {
        strip(
            read::query_target_list(chk).cast::<sift_abi::PgNode>(),
            &mut raises,
        )?
    };
    fd_set(chk, FD_Q_TLIST, tl)?;
    let hv = strip(fd_ptr(chk, FD_Q_HAVING), &mut raises)?;
    fd_set_ptr(chk, FD_Q_HAVING, hv as usize as *mut sift_abi::PgNode)?;
    if raises {
        return Ok(true);
    }
    let l2 = p_list_make2(tl as usize as *mut sift_abi::PgNode, hv)? as usize as *mut PgNode;
    let mr = checks::query_expr_raises(PgPtr::new(chk), PgPtr::new(l2))? != 0;
    p_list_free(l2.cast());
    Ok(mr)
}

pub fn body_may_raise(chk: *mut PgNode) -> Result<bool, SiftError> {
    let clean = if checks::jsonb_srf(chk.cast())? != 0 {
        let c = expressions::copy_node(PgPtr::new(chk))?
            .raw
            .cast::<sift_abi::PgNode>();
        jsonb::strip_srfs(
            c,
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        )?;
        c.cast::<PgNode>()
    } else {
        chk
    };
    if checks::query_raises(clean.cast())? == 0 {
        return Ok(false);
    }
    let jt = fd_ptr(clean, FD_Q_JOINTREE);
    if jt.is_null()
        || fd_ptr(jt, crate::plan::cte::leaf::FD_FROM_QUALS).is_null()
        || checks::sorts_raise(PgPtr::new(clean))? != 0
    {
        return Ok(true);
    }
    let q_sz = (expressions::plan_sizes()? >> 32) & 0xffff;
    let rest = expressions::alloc_zero(q_sz)?;
    expressions::copy_bytes(rest, clean.cast(), q_sz)?;
    for &f in &[
        FD_Q_TLIST,
        FD_Q_WCLAUSE,
        FD_Q_GCLAUSE,
        FD_Q_DCLAUSE,
        FD_Q_SCLAUSE,
        FD_Q_HAVING,
    ] {
        fd_set(rest, f, 0)?;
    }
    let rr = checks::query_raises(rest)? != 0;
    pg::free(rest)?;
    if rr {
        return Ok(true);
    }
    let l2 = p_list_make2(
        read::query_target_list(clean).cast(),
        fd_get(clean, FD_Q_HAVING),
    )? as usize as *mut PgNode;
    let mr = checks::query_expr_raises(PgPtr::new(clean), PgPtr::new(l2))? != 0;
    p_list_free(l2.cast());
    Ok(mr)
}

pub fn series_subst_mutator(
    expr: *mut sift_abi::PgNode,
    varno: u32,
    keep_varno: u32,
    fn_varno: u32,
    fn_ptr: *mut sift_abi::PgNode,
    fn_val: *mut PgNode,
    row: *mut sift_abi::PgNode,
) -> Result<Option<*mut sift_abi::PgNode>, SiftError> {
    let mut ok = true;
    let rlen = p_list_len(row) as i32;
    let out = mutate_expr(expr, &mut |n| {
        if !ok {
            return Ok(Some(0));
        }
        if !fn_ptr.is_null() && n as usize as *mut sift_abi::PgNode == fn_ptr {
            if !fn_val.is_null() {
                return Ok(Some(
                    (expressions::copy_node(PgPtr::new(fn_val))?.raw) as usize as u64,
                ));
            }
            ok = false;
            return Ok(Some(0));
        }
        let (_, k, _) = node_tags(n as usize as *mut sift_abi::PgNode);
        if k == NK_VAR {
            let vlvl = read::var_levelsup(n as usize as *mut sift_abi::PgNode) as i32;
            let vno = read::var_no(n as usize as *mut sift_abi::PgNode) as u32;
            let vatt = read::var_attno(n as usize as *mut sift_abi::PgNode) as i32;
            if vlvl == 0 && fn_varno != 0 && vno == fn_varno {
                if vatt != 1 || fn_val.is_null() {
                    ok = false;
                    return Ok(Some(0));
                }
                return Ok(Some(
                    (expressions::copy_node(PgPtr::new(fn_val))?.raw) as usize as u64,
                ));
            }
            if vlvl == 0 && keep_varno != 0 && vno == keep_varno {
                return Ok(Some(
                    (expressions::copy_node(pg_ptr(n))?.raw) as usize as u64,
                ));
            }
            if vlvl != 0 || vno != varno || vatt < 1 || vatt > rlen {
                ok = false;
                return Ok(Some(0));
            }
            return Ok(Some(
                (expressions::copy_node(PgPtr::new(p_list_nth(row, (vatt - 1) as usize)))?.raw)
                    as usize as u64,
            ));
        }
        if matches!(k, NK_PARAM | NK_SUBLINK | NK_QUERY) {
            ok = false;
            return Ok(Some(0));
        }
        Ok(None)
    })? as usize as *mut sift_abi::PgNode;
    Ok(ok.then_some(out))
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

pub fn fold_values_expr(n: *mut PgNode) -> Result<Option<*mut PgNode>, SiftError> {
    let mut host = PgCteHost;
    let (ok, mut folded) = run_fold_consts(&mut host, PgPtr::new(n), 2, 0)?;
    if !ok {
        return Ok(None);
    }
    if !folded.is_null() && client::node_tags(folded.raw.cast(), false).1 != NK_CONST {
        let bad = walk_expr((folded.raw) as usize as u64, true, &mut |x| {
            let (_, k, _) = node_tags(x as usize as *mut sift_abi::PgNode);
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
                    read::func_id(x as usize as *mut sift_abi::PgNode) as u32
                } else {
                    expressions::operator_function(read::op_no(
                        x as usize as *mut sift_abi::PgNode,
                    ))? as u32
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
            let ev = pg::evaluate_node(1, folded.raw.cast())?;
            if ev.ok == 0 {
                return Ok(None);
            }
            folded = PgPtr::new(ev.node.cast());
        }
    }
    Ok(Some(folded.raw))
}

pub fn make_null_const_like(expr: *mut PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    let ti = expressions::expression_info(PgPtr::new(expr))?;
    expressions::null_const(ti[0], ti[1], ti[2]).map(|p: PgPtr| p.raw.cast::<sift_abi::PgNode>())
}

pub fn make_int_const(typid: u32, is_i32: bool, val: i64) -> Result<*mut PgNode, SiftError> {
    expressions::make_const(u64::from(typid), u64::from(is_i32), val as u64)
        .map(|p: PgPtr| p.raw.cast::<PgNode>())
}

pub fn make_bool_const(v: bool) -> Result<*mut sift_abi::PgNode, SiftError> {
    expressions::bool_const(u64::from(v)).map(|p: PgPtr| p.raw.cast::<sift_abi::PgNode>())
}

pub use crate::plan::bridge::pg::make_var;

pub fn make_tle(
    expr: *mut PgNode,
    resno: i16,
    name: Option<&str>,
    resjunk: bool,
) -> Result<u64, SiftError> {
    if let Some(s) = name {
        with_cstr(s, |sp| {
            Ok((expressions::target_entry(
                PgPtr::new(expr),
                resno as i64 as u64,
                PgPtr::new(sp),
                u64::from(resjunk),
            )?
            .raw) as usize as u64)
        })
    } else {
        Ok((expressions::target_entry(
            PgPtr::new(expr),
            resno as i64 as u64,
            Default::default(),
            u64::from(resjunk),
        )?
        .raw) as usize as u64)
    }
}

pub fn collect_and_clauses(
    quals: *mut sift_abi::PgNode,
    out: &mut Vec<u64>,
) -> Result<(), SiftError> {
    if quals.is_null() {
        return Ok(());
    }
    let (_, k, _) = node_tags(quals);
    if k == crate::plan::cte::leaf::NK_BOOL
        && fd_get(quals, crate::plan::cte::leaf::FD_BOOL_OP) == crate::plan::cte::leaf::PG_BOOL_AND
    {
        for &arg in p_list_slice(fd_ptr(quals, crate::plan::cte::leaf::FD_BOOL_ARGS)) {
            collect_and_clauses(arg as usize as *mut sift_abi::PgNode, out)?;
        }
    } else {
        out.push((quals) as usize as u64);
    }
    Ok(())
}

pub fn unwrap_relabel(mut n: *mut sift_abi::PgNode) -> *mut PgNode {
    while !n.is_null() && node_tags(n).1 == crate::plan::cte::leaf::NK_RELABEL {
        n = fd_ptr(n, crate::plan::cte::leaf::FD_RELABEL_ARG);
    }
    n.cast::<PgNode>()
}
