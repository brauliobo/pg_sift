//! Generic PostgreSQL AST tree walker, mutator, `PlannedStmt` walker, and shared
//! CTE tree helpers built on `pl_cte_leaf` (`sift_pg_pl_cte_leaf`).

#![cfg(feature = "host-pg")]

use crate::plan::host::cte_leaf;
use crate::plan::host::pg_leaf;
use core::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};

use sift_abi::pg::{BOOLOID, INT4OID, INT8OID};
use sift_host::SiftError;
use sift_plan_ir::cte_fold_driver::run_fold_consts;
use sift_plan_ir::cte_read_eval_driver::run_float_agg_ok;
use sift_plan_ir::pg_ast::PgPtr;

use crate::plan::bridge::pg_ast_host::PgCteHost;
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
    FD_SUBQ_SUBPLAN, FD_TE_SGREF, NK_AGGREF, NK_CASE, NK_CASETEST, NK_CONST, NK_DISTINCT, NK_FROM,
    NK_FUNC, NK_JOIN, NK_LIST, NK_NULLIF, NK_OP, NK_PARAM, NK_QUERY, NK_SAOP, NK_SQLVAL,
    NK_SUBLINK, NK_TE, NK_VAR, PG_CMD_SELECT, PG_RTE_CTE, PG_RTE_JOIN, PG_RTE_RELATION,
    PG_RTE_SUBQUERY, PG_RTE_VALUES, PG_SL_ARRAY, PG_SL_EXPR, QTW_IGNORE_CTE_SUBQUERIES,
    QTW_IGNORE_JOINALIASES, arr_set, fd_get, fd_set, node_tags, p_bms_add, p_bms_member, p_lappend,
    p_list_free, p_list_len, p_list_make2, p_list_make3, p_list_nth, p_list_vec, pred, pred_full,
    with_cstr,
};
use crate::plan::host::client::read;

#[derive(Debug)]
pub struct TreeChildren {
    local: [u64; 8],
    wide: Vec<u64>,
    count: usize,
    index: usize,
}

impl TreeChildren {
    pub fn remaining(&mut self) -> &mut [u64] {
        let items = if self.wide.is_empty() {
            &mut self.local[..]
        } else {
            &mut self.wide
        };
        &mut items[self.index..self.count]
    }
}

impl Iterator for TreeChildren {
    type Item = u64;

    fn next(&mut self) -> Option<u64> {
        let item = *self.remaining().first()?;
        self.index += 1;
        Some(item)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let len = self.count - self.index;
        (len, Some(len))
    }
}

impl ExactSizeIterator for TreeChildren {}

pub(crate) fn tree_children(
    node: u64,
    query: bool,
    mutate: bool,
    flags: u64,
) -> Result<TreeChildren, SiftError> {
    let mut local = [0; 8];
    let mut wide = Vec::new();
    if !query {
        if let Some(count) =
            crate::plan::host::client::try_expr_children_fast(node, mutate, &mut local, &mut wide)
        {
            return Ok(TreeChildren {
                local,
                wide,
                count,
                index: 0,
            });
        }
    }
    let collect = |buf: &mut [u64]| {
        if !mutate {
            return sift_pg_core::sys::crt::host_cb::pg_children_into(
                node,
                i32::from(query),
                flags as i32,
                false,
                buf,
            );
        }
        let n = node as *mut _;
        let ptr = buf.as_mut_ptr().cast();
        let cap = buf.len();
        if query {
            pg_leaf::mutate_query_buffer(n, ptr, cap, false, flags as i32)
        } else {
            pg_leaf::mutate_expr_buffer(n, ptr, cap, false)
        }
        .map(|n| n as usize)
    };
    let count = if node == 0 { 0 } else { collect(&mut local)? };
    if count > local.len() {
        wide.resize(count, 0);
        collect(&mut wide)?;
    }
    Ok(TreeChildren {
        local,
        wide,
        count,
        index: 0,
    })
}

pub fn walk_children(
    node: u64,
    query: bool,
    flags: u64,
) -> Result<impl ExactSizeIterator<Item = u64>, SiftError> {
    tree_children(node, query, false, flags)
}

/// Walks a node tree tracking Query sublevel depth, passing `(node, depth)` to `f`.
pub fn walk_with_depth<F>(
    node: u64,
    depth: i32,
    qtw_flags: u64,
    f: &mut F,
) -> Result<bool, SiftError>
where
    F: FnMut(u64, i32) -> Result<WalkCtrl, SiftError>,
{
    if node == 0 {
        return Ok(false);
    }
    if !crate::plan::host::pg_leaf::stack_ok() {
        pg_leaf::ast_check_stack()?;
    }
    if pred(44, node, 0, 0)? != 0 {
        return Ok(false);
    }
    match f(node, depth)? {
        WalkCtrl::Stop => return Ok(true),
        WalkCtrl::Skip => return Ok(false),
        WalkCtrl::Recurse => {}
    }
    let is_q = node_tags(node).1 == NK_QUERY;
    let nd = if is_q { depth + 1 } else { depth };
    let flags = if is_q { qtw_flags } else { 0 };
    for c in walk_children(node, is_q, flags)? {
        if walk_with_depth(c, nd, qtw_flags, f)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Rebuilds `node` via PG's `expression_tree_mutator`/`query_tree_mutator` with `repls`.
pub fn mut_apply(
    node: u64,
    is_query: bool,
    qtw_flags: u64,
    repls: &[u64],
) -> Result<u64, SiftError> {
    if node == 0 {
        return Ok(0);
    }
    let buffer = repls.as_ptr().cast_mut().cast();
    if is_query {
        pg_leaf::mutate_query_buffer(node as *mut _, buffer, repls.len(), true, qtw_flags as i32)
    } else {
        pg_leaf::mutate_expr_buffer(node as *mut _, buffer, repls.len(), true)
    }
}

/// What a `walk_expr` visitor answers per node (`AP_WALK_*` in `agg_plan_pg_ast.c`).
#[repr(u32)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum WalkCtrl {
    Recurse,
    Skip,
    Stop,
}

struct Visitor<'a, F> {
    f: &'a mut F,
    failed: Option<std::thread::Result<SiftError>>,
}

/// # Safety
/// `cx` must be the `Visitor<F>` that `deep_walk` handed to the C walker.
unsafe extern "C" fn visit<F>(node: *mut c_void, cx: *mut c_void) -> u32
where
    F: FnMut(u64) -> Result<WalkCtrl, SiftError>,
{
    // SAFETY: caller contract; the walker never re-enters the same `Visitor`.
    let cx = unsafe { &mut *cx.cast::<Visitor<'_, F>>() };
    let failed = match catch_unwind(AssertUnwindSafe(|| (cx.f)(node as usize as u64))) {
        Ok(Ok(ctrl)) => return ctrl as u32,
        Ok(Err(e)) => Ok(e),
        Err(panic) => Err(panic),
    };
    cx.failed = Some(failed);
    WalkCtrl::Stop as u32
}

/// Runs `f` over a tree in one `SIFT_HOST_TRY`, recursing in C; `true` when `f` answered `Stop`.
fn deep_walk<F>(
    node: u64,
    flags: Option<i32>,
    target: u64,
    skip_const_list: bool,
    f: &mut F,
) -> Result<bool, SiftError>
where
    F: FnMut(u64) -> Result<WalkCtrl, SiftError>,
{
    if node == 0 {
        return Ok(false);
    }
    let mut cx = Visitor { f, failed: None };
    let callback = visit::<F> as *mut c_void;
    let context = (&raw mut cx).cast();
    let hit = if let Some(flags) = flags {
        pg_leaf::deep_query(
            node as *mut _,
            callback,
            context,
            skip_const_list,
            target,
            flags,
        )?
    } else {
        pg_leaf::deep_expr(node as *mut _, callback, context, skip_const_list, target)?
    };
    match cx.failed {
        Some(Ok(e)) => Err(e),
        Some(Err(panic)) => resume_unwind(panic),
        None => Ok(hit != 0),
    }
}

pub(crate) fn walk_tag_and_scopes(
    node: u64,
    flags: Option<i32>,
    target: u64,
    f: &mut impl FnMut(u64) -> Result<WalkCtrl, SiftError>,
) -> Result<bool, SiftError> {
    deep_walk(node, flags, target, true, f)
}

pub fn walk_expr<F>(node: u64, skip_const_list: bool, f: &mut F) -> Result<bool, SiftError>
where
    F: FnMut(u64) -> Result<WalkCtrl, SiftError>,
{
    deep_walk(node, None, 0, skip_const_list, f)
}

pub fn walk_query<F>(
    q: u64,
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
pub fn mutate_expr<F>(node: u64, f: &mut F) -> Result<u64, SiftError>
where
    F: FnMut(u64) -> Result<Option<u64>, SiftError>,
{
    if node == 0 {
        return Ok(0);
    }
    if !crate::plan::host::pg_leaf::stack_ok() {
        pg_leaf::ast_check_stack()?;
    }
    if let Some(repl) = f(node)? {
        return Ok(repl);
    }
    let mut kids = tree_children(node, false, true, 0)?;
    for c in kids.remaining() {
        *c = mutate_expr(*c, f)?;
    }
    mut_apply(node, false, 0, kids.remaining())
}

pub fn mutate_query<F>(q: u64, qtw_flags: u64, f: &mut F) -> Result<u64, SiftError>
where
    F: FnMut(u64) -> Result<Option<u64>, SiftError>,
{
    if q == 0 {
        return Ok(0);
    }
    if !crate::plan::host::pg_leaf::stack_ok() {
        pg_leaf::ast_check_stack()?;
    }
    let mut kids = tree_children(q, true, true, qtw_flags)?;
    for c in kids.remaining() {
        *c = mutate_expr(*c, f)?;
    }
    mut_apply(q, true, qtw_flags, kids.remaining())
}

/// Walks a `PlannedStmt` in exact `sift_agg_stmt_walk` order.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum PlanWalkAct {
    Continue,
    Skip,
    Stop,
}

fn plan_walk_rec<F>(p: u64, in_nl_inner: bool, visit: &mut F) -> Result<bool, SiftError>
where
    F: FnMut(u64, bool) -> Result<PlanWalkAct, SiftError>,
{
    if p == 0 {
        return Ok(false);
    }
    if !crate::plan::host::pg_leaf::stack_ok() {
        pg_leaf::ast_check_stack()?;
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
    for c in p_list_vec(children) {
        if plan_walk_rec(c, in_nl_inner, visit)? {
            return Ok(true);
        }
    }
    if pk == 7 {
        let sub = fd_get(p, FD_SUBQ_SUBPLAN);
        if plan_walk_rec(sub, in_nl_inner, visit)? {
            return Ok(true);
        }
    }
    if plan_walk_rec(fd_get(p, FD_PLAN_LEFT), in_nl_inner, visit)? {
        return Ok(true);
    }
    plan_walk_rec(fd_get(p, FD_PLAN_RIGHT), in_nl_inner || pk == 3, visit)
}

pub fn stmt_walk<F>(stmt: u64, visit: &mut F) -> Result<bool, SiftError>
where
    F: FnMut(u64, bool) -> Result<PlanWalkAct, SiftError>,
{
    if stmt == 0 {
        return Ok(false);
    }
    if plan_walk_rec(fd_get(stmt, FD_PSTMT_TREE), false, visit)? {
        return Ok(true);
    }
    for sp in p_list_vec(fd_get(stmt, FD_PSTMT_SUBPLANS)) {
        if plan_walk_rec(sp, false, visit)? {
            return Ok(true);
        }
    }
    Ok(false)
}

// =========================================================================
// Shared CTE AST walkers & mutators (replaces C helpers across 14 files)
// =========================================================================

pub fn planner_replaces(n: u64) -> Result<bool, SiftError> {
    walk_expr(n, true, &mut |x| {
        let (_, k, _) = node_tags(x);
        Ok(if k == NK_PARAM || k == NK_SUBLINK {
            WalkCtrl::Stop
        } else {
            WalkCtrl::Recurse
        })
    })
}

pub fn no_sql_func(n: u64) -> Result<bool, SiftError> {
    let found = walk_expr(n, true, &mut |x| {
        let (_, k, _) = node_tags(x);
        if k == NK_QUERY {
            return Ok(WalkCtrl::Skip);
        }
        if k == NK_FUNC {
            let fid = read::func_id(x);
            let fl = cte_leaf::procedure_flags(fid)?;
            if (fl & 4) != 0 {
                return Ok(WalkCtrl::Stop);
            }
        }
        Ok(WalkCtrl::Recurse)
    })?;
    Ok(!found)
}

pub fn dummy_cte_rte(sec_quals: u64) -> Result<u64, SiftError> {
    let rte = pred(120, 0, 0, 0)?;
    fd_set(rte, FD_RTE_KIND, PG_RTE_VALUES)?;
    let alias = with_cstr("cte", |s| pred(134, s, 0, 0))?;
    fd_set(rte, FD_RTE_EREF, alias)?;
    fd_set(rte, FD_RTE_SEC_QUALS, sec_quals)?;
    Ok(rte)
}

fn strip_sublinks_rec(node: u64, strip_sl: bool, depth: i32) -> Result<(), SiftError> {
    if node == 0 {
        return Ok(());
    }
    if !crate::plan::host::pg_leaf::stack_ok() {
        pg_leaf::ast_check_stack()?;
    }
    let (_, k, _) = node_tags(node);
    if strip_sl && depth == 0 && k == NK_SUBLINK {
        let sub = fd_get(node, FD_SL_SUBSELECT);
        if sub != 0 && node_tags(sub).1 == NK_QUERY {
            let clean = pred(119, 0, 0, 0)?;
            fd_set(clean, FD_Q_CMD_TYPE, PG_CMD_SELECT)?;
            fd_set(clean, FD_Q_HAS_AGGS, pred(13, sub, 0, 0)?)?;
            let slt = fd_get(node, FD_SL_TYPE);
            let tlist = read::query_target_list(sub);
            if (slt == PG_SL_ARRAY || slt == PG_SL_EXPR) && tlist != 0 {
                let e = read::tle_expr(p_list_nth(tlist, 0));
                let ti = pred_full(71, &[e])?;
                let nc = pred(128, ti[0], ti[1], ti[2])?;
                let te = pred_full(130, &[nc, 1, 0, 0])?[0];
                fd_set(clean, FD_Q_TLIST, p_lappend(0, te)?)?;
            }
            fd_set(node, FD_SL_SUBSELECT, clean)?;
        }
        return strip_sublinks_rec(fd_get(node, FD_SL_TESTEXPR), strip_sl, depth);
    }
    if k == NK_QUERY {
        let nd = depth + 1;
        let rt = read::query_rtable(node);
        let n = p_list_len(rt);
        for i in 0..n {
            let rte = p_list_nth(rt, i);
            let rk = read::rte_kind(rte);
            let is_sub = nd == 0 && rk == PG_RTE_SUBQUERY;
            let is_cte = rk == PG_RTE_CTE
                && fd_get(rte, FD_RTE_SELF_REF) == 0
                && (fd_get(rte, FD_RTE_CTE_LVL) as i32) >= nd;
            if is_sub || is_cte {
                let dummy = dummy_cte_rte(fd_get(rte, FD_RTE_SEC_QUALS))?;
                let slot = pred(118, rt, i as u64, 0)?;
                arr_set(slot, 8, 0, dummy)?;
            }
        }
        let kids = walk_children(
            node,
            true,
            QTW_IGNORE_JOINALIASES | QTW_IGNORE_CTE_SUBQUERIES,
        )?;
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

pub fn strip_sublinks(node: u64, strip_sl: bool) -> Result<(), SiftError> {
    strip_sublinks_rec(node, strip_sl, -1)
}

pub fn cte_kept(te: u64, all: bool, used: u64) -> bool {
    all || fd_get(te, FD_TE_SGREF) != 0 || p_bms_member(used, read::tle_resno(te) as i32)
}

struct ColRefsState {
    varno: u32,
    depth: i32,
    qstack: Vec<u64>,
    all: bool,
    guaranteed: bool,
    folded_cache: u64,
    cols: u64,
}

fn kept_col_refs_walk(n: u64, st: &mut ColRefsState) -> Result<(), SiftError> {
    if n == 0 || pred(44, n, 0, 0)? != 0 {
        return Ok(());
    }
    let (_, k, _) = node_tags(n);
    if matches!(k, NK_LIST | NK_FROM | NK_JOIN | NK_TE) || k == crate::plan::cte::leaf::NK_CTE {
        for c in walk_children(n, false, 0)? {
            kept_col_refs_walk(c, st)?;
        }
        return Ok(());
    }
    if k == NK_QUERY || !planner_replaces(n)? {
        col_refs_walk(n, st)?;
    }
    Ok(())
}

fn col_refs_walk(n: u64, st: &mut ColRefsState) -> Result<(), SiftError> {
    walk_expr(n, true, &mut |x| col_refs_visit(x, st))?;
    Ok(())
}

fn col_refs_visit(n: u64, st: &mut ColRefsState) -> Result<WalkCtrl, SiftError> {
    match node_tags(n).1 {
        NK_VAR => col_refs_var(n, st)?,
        NK_QUERY => {
            let q = if st.folded_cache != 0 {
                crate::plan::cte::fold::folded_query_cached_rs(st.folded_cache, n)?
            } else {
                n
            };
            if q == 0 {
                return Ok(WalkCtrl::Skip);
            }
            st.depth += 1;
            st.qstack.insert(0, q);
            if st.guaranteed {
                for c in walk_children(q, true, QTW_IGNORE_JOINALIASES)? {
                    kept_col_refs_walk(c, st)?;
                }
            } else {
                walk_query(q, QTW_IGNORE_JOINALIASES, true, &mut |x| {
                    col_refs_visit(x, st)
                })?;
            }
            st.qstack.remove(0);
            st.depth -= 1;
        }
        _ => return Ok(WalkCtrl::Recurse),
    }
    Ok(WalkCtrl::Skip)
}

fn col_refs_var(n: u64, st: &mut ColRefsState) -> Result<(), SiftError> {
    let vno = read::var_no(n) as u32;
    let vlvl = read::var_levelsup(n) as i32;
    let vatt = read::var_attno(n) as i32;
    if vno == st.varno && vlvl == st.depth {
        if vatt <= 0 {
            st.all = true;
        } else {
            st.cols = p_bms_add(st.cols, vatt)?;
        }
        return Ok(());
    }
    if (vlvl as usize) < st.qstack.len() {
        let vq = st.qstack[vlvl as usize];
        let rt = read::query_rtable(vq);
        let rlen = p_list_len(rt);
        if vno >= 1 && (vno as usize) <= rlen {
            let rte = p_list_nth(rt, (vno - 1) as usize);
            if read::rte_kind(rte) == PG_RTE_JOIN {
                let javs = fd_get(rte, FD_RTE_JOINALIASVARS);
                let jlen = p_list_len(javs) as i32;
                if vatt < 0 || vatt > jlen {
                    st.all = true;
                    return Ok(());
                }
                let saved_depth = st.depth;
                let saved_stack = core::mem::take(&mut st.qstack);
                st.qstack = saved_stack[vlvl as usize..].to_vec();
                st.depth -= vlvl;
                let target = if vatt == 0 {
                    javs
                } else {
                    p_list_nth(javs, (vatt - 1) as usize)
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
    q: u64,
    rti: u32,
    all: bool,
    used: u64,
    folded_cache: u64,
    guaranteed: bool,
) -> Result<(u64, bool), SiftError> {
    let mut st = ColRefsState {
        varno: rti,
        depth: 0,
        qstack: vec![q],
        all: false,
        guaranteed,
        folded_cache,
        cols: 0,
    };
    for te in p_list_vec(read::query_target_list(q)) {
        if cte_kept(te, all, used) {
            let e = read::tle_expr(te);
            if guaranteed {
                kept_col_refs_walk(e, &mut st)?;
            } else {
                col_refs_walk(e, &mut st)?;
            }
        }
    }
    let q_sz = (pred(151, 0, 0, 0)? >> 32) & 0xffff;
    let rest = pred(64, q_sz, 0, 0)?;
    pred(150, rest, q, q_sz)?;
    fd_set(rest, FD_Q_TLIST, 0)?;
    let kids = walk_children(rest, true, QTW_IGNORE_JOINALIASES)?;
    for c in kids {
        if guaranteed {
            kept_col_refs_walk(c, &mut st)?;
        } else {
            col_refs_walk(c, &mut st)?;
        }
    }
    pg_leaf::free(rest as *mut _)?;
    Ok((st.cols, st.all))
}

pub fn remap_reader_expr(
    expr: u64,
    body: u64,
    rti: u32,
    depth: i32,
    plain_cols: bool,
) -> Result<Option<u64>, SiftError> {
    let mut ok = true;
    let body_tlist = read::query_target_list(body);
    let body_rt = read::query_rtable(body);
    let out = mutate_expr(expr, &mut |n| {
        if !ok {
            return Ok(Some(0));
        }
        let (_, k, _) = node_tags(n);
        if k == NK_VAR {
            let vlvl = read::var_levelsup(n) as i32;
            let vno = read::var_no(n) as u32;
            let vatt = read::var_attno(n) as i32;
            let te = if vlvl == depth && vno == rti && vatt > 0 {
                pred(105, body_tlist, vatt as u64, 0)?
            } else {
                0
            };
            if te == 0 || read::tle_resjunk(te) != 0 {
                ok = false;
                return Ok(Some(0));
            }
            let e = read::tle_expr(te);
            if plain_cols {
                let valid_bv = node_tags(e).1 == NK_VAR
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
            return Ok(Some(pred(63, e, 0, 0)?));
        }
        if matches!(k, NK_PARAM | NK_SUBLINK | NK_QUERY) {
            ok = false;
            return Ok(Some(0));
        }
        Ok(None)
    })?;
    Ok(ok.then_some(out))
}

pub fn postagg_raises(
    chk: u64,
    skip_tlist: bool,
    rest_only: bool,
    float_fold: bool,
) -> Result<bool, SiftError> {
    let mut raises = false;
    let strip = |node: u64, raises: &mut bool| -> Result<u64, SiftError> {
        mutate_expr(node, &mut |n| {
            if *raises {
                return Ok(Some(0));
            }
            if node_tags(n).1 == NK_AGGREF && fd_get(n, FD_AGG_LVLSUP) == 0 {
                let mut host = PgCteHost;
                let fok = float_fold && run_float_agg_ok(&mut host, PgPtr(n), PgPtr(chk), false)?;
                if !fok {
                    let ar = !rest_only && pred(18, n, 0, 0)? != 0;
                    let l3 = p_list_make3(
                        fd_get(n, FD_AGG_DIRECTARGS),
                        read::agg_args(n),
                        fd_get(n, FD_AGG_FILTER),
                    )?;
                    let er = pred(5, chk, l3, 0)? != 0;
                    p_list_free(l3);
                    if ar || er {
                        *raises = true;
                    }
                }
                let p = pred(
                    133,
                    fd_get(n, FD_AGG_TYPE),
                    (-1i32) as i64 as u64,
                    fd_get(n, FD_AGG_COLLID),
                )?;
                return Ok(Some(p));
            }
            Ok(None)
        })
    };
    let tl = if skip_tlist {
        0
    } else {
        strip(read::query_target_list(chk), &mut raises)?
    };
    fd_set(chk, FD_Q_TLIST, tl)?;
    let hv = strip(fd_get(chk, FD_Q_HAVING), &mut raises)?;
    fd_set(chk, FD_Q_HAVING, hv)?;
    if raises {
        return Ok(true);
    }
    let l2 = p_list_make2(tl, hv)?;
    let mr = pred(5, chk, l2, 0)? != 0;
    p_list_free(l2);
    Ok(mr)
}

pub fn body_may_raise(chk: u64) -> Result<bool, SiftError> {
    let clean = if pred(33, chk, 0, 0)? != 0 {
        let c = pred(63, chk, 0, 0)?;
        crate::ile::jsonb::strip_srfs(c, 0, 0, 0, 0)?;
        c
    } else {
        chk
    };
    if pred(15, clean, 0, 0)? == 0 {
        return Ok(false);
    }
    let jt = fd_get(clean, FD_Q_JOINTREE);
    if jt == 0
        || fd_get(jt, crate::plan::cte::leaf::FD_FROM_QUALS) == 0
        || pred(7, clean, 0, 0)? != 0
    {
        return Ok(true);
    }
    let q_sz = (pred(151, 0, 0, 0)? >> 32) & 0xffff;
    let rest = pred(64, q_sz, 0, 0)?;
    pred(150, rest, clean, q_sz)?;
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
    let rr = pred(15, rest, 0, 0)? != 0;
    pg_leaf::free(rest as *mut _)?;
    if rr {
        return Ok(true);
    }
    let l2 = p_list_make2(read::query_target_list(clean), fd_get(clean, FD_Q_HAVING))?;
    let mr = pred(5, clean, l2, 0)? != 0;
    p_list_free(l2);
    Ok(mr)
}

pub fn series_subst_mutator(
    expr: u64,
    varno: u32,
    keep_varno: u32,
    fn_varno: u32,
    fn_ptr: u64,
    fn_val: u64,
    row: u64,
) -> Result<Option<u64>, SiftError> {
    let mut ok = true;
    let rlen = p_list_len(row) as i32;
    let out = mutate_expr(expr, &mut |n| {
        if !ok {
            return Ok(Some(0));
        }
        if fn_ptr != 0 && n == fn_ptr {
            if fn_val != 0 {
                return Ok(Some(pred(63, fn_val, 0, 0)?));
            }
            ok = false;
            return Ok(Some(0));
        }
        let (_, k, _) = node_tags(n);
        if k == NK_VAR {
            let vlvl = read::var_levelsup(n) as i32;
            let vno = read::var_no(n) as u32;
            let vatt = read::var_attno(n) as i32;
            if vlvl == 0 && fn_varno != 0 && vno == fn_varno {
                if vatt != 1 || fn_val == 0 {
                    ok = false;
                    return Ok(Some(0));
                }
                return Ok(Some(pred(63, fn_val, 0, 0)?));
            }
            if vlvl == 0 && keep_varno != 0 && vno == keep_varno {
                return Ok(Some(pred(63, n, 0, 0)?));
            }
            if vlvl != 0 || vno != varno || vatt < 1 || vatt > rlen {
                ok = false;
                return Ok(Some(0));
            }
            return Ok(Some(pred(63, p_list_nth(row, (vatt - 1) as usize), 0, 0)?));
        }
        if matches!(k, NK_PARAM | NK_SUBLINK | NK_QUERY) {
            ok = false;
            return Ok(Some(0));
        }
        Ok(None)
    })?;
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

pub fn fold_values_expr(n: u64) -> Result<Option<u64>, SiftError> {
    let mut host = PgCteHost;
    let (ok, mut folded) = run_fold_consts(&mut host, PgPtr(n), 2, 0)?;
    if !ok {
        return Ok(None);
    }
    if folded.0 != 0 && node_tags(folded.0).1 != NK_CONST {
        let bad = walk_expr(folded.0, true, &mut |x| {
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
                    pred(62, read::op_no(x), 0, 0)? as u32
                };
                if fid == 0 {
                    return Ok(WalkCtrl::Stop);
                }
                let fl = cte_leaf::procedure_flags(u64::from(fid))?;
                if (fl & 2) == 0 && !is_tz_calendar_fn(fid) {
                    return Ok(WalkCtrl::Stop);
                }
            }
            Ok(WalkCtrl::Recurse)
        })?;
        if !bad {
            let ev = pg_leaf::evaluate_node(1, folded.0 as *mut _)?;
            if ev.ok == 0 {
                return Ok(None);
            }
            folded = PgPtr(ev.node as u64);
        }
    }
    Ok(Some(folded.0))
}

pub fn make_null_const_like(expr: u64) -> Result<u64, SiftError> {
    let ti = pred_full(71, &[expr])?;
    pred(128, ti[0], ti[1], ti[2])
}

pub fn make_int_const(typid: u32, is_i32: bool, val: i64) -> Result<u64, SiftError> {
    pred(127, u64::from(typid), u64::from(is_i32), val as u64)
}

pub fn make_bool_const(v: bool) -> Result<u64, SiftError> {
    pred(129, u64::from(v), 0, 0)
}

pub fn make_var(
    varno: u32,
    attno: i16,
    typid: u32,
    typmod: i32,
    collid: u32,
    levelsup: u32,
) -> Result<u64, SiftError> {
    Ok(pred_full(
        126,
        &crate::plan::bridge::pg_ops::var_args(varno, attno, typid, typmod, collid, levelsup),
    )?[0])
}

pub fn make_tle(
    expr: u64,
    resno: i16,
    name: Option<&str>,
    resjunk: bool,
) -> Result<u64, SiftError> {
    if let Some(s) = name {
        with_cstr(s, |sp| {
            Ok(pred_full(130, &[expr, resno as i64 as u64, sp, u64::from(resjunk)])?[0])
        })
    } else {
        Ok(pred_full(130, &[expr, resno as i64 as u64, 0, u64::from(resjunk)])?[0])
    }
}

pub fn const_int4_1() -> Result<u64, SiftError> {
    make_int_const(INT4OID, true, 1)
}

pub fn const_int8(v: i64) -> Result<u64, SiftError> {
    make_int_const(INT8OID, false, v)
}

pub fn const_bool_typid() -> u32 {
    BOOLOID
}

pub fn collect_and_clauses(quals: u64, out: &mut Vec<u64>) -> Result<(), SiftError> {
    if quals == 0 {
        return Ok(());
    }
    let (_, k, _) = node_tags(quals);
    if k == crate::plan::cte::leaf::NK_BOOL
        && fd_get(quals, crate::plan::cte::leaf::FD_BOOL_OP) == crate::plan::cte::leaf::PG_BOOL_AND
    {
        for arg in p_list_vec(fd_get(quals, crate::plan::cte::leaf::FD_BOOL_ARGS)) {
            collect_and_clauses(arg, out)?;
        }
    } else {
        out.push(quals);
    }
    Ok(())
}

pub fn unwrap_relabel(mut n: u64) -> u64 {
    while n != 0 && node_tags(n).1 == crate::plan::cte::leaf::NK_RELABEL {
        n = fd_get(n, crate::plan::cte::leaf::FD_RELABEL_ARG);
    }
    n
}

pub fn unused_case_tag_guard() -> u8 {
    NK_CASE
}
