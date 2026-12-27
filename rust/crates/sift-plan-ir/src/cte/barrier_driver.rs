//! Safe Rust driver for materialized-CTE unconditional barrier analysis
//! (`src/agg/plan/cte_read_barrier.c`).

use std::collections::BTreeSet;

use crate::pg_ast::{
    EC_ALLOW_IS_NULL, EC_ALLOW_NON_HASH_OP, PG_CTE_MAT_ALWAYS, PG_CTE_MAT_DEFAULT, PG_JOIN_FULL,
    PG_JOIN_INNER, PG_JOIN_LEFT, PG_JOIN_RIGHT, PG_NODE_FROM_EXPR, PG_NODE_JOIN_EXPR,
    PG_NODE_NULL_TEST, PG_NODE_OPER_EXPR, PG_NODE_QUERY, PG_NODE_RANGE_TBL_REF, PG_NODE_SAOP,
    PG_NODE_VAR, PG_Q_HAS_AGGS, PG_Q_HAS_DISTINCT, PG_Q_HAS_GROUP_CLAUSE, PG_Q_HAS_GSETS,
    PG_Q_HAS_HAVING, PG_Q_HAS_LIMIT, PG_Q_HAS_OFFSET, PG_Q_HAS_ROWMARKS, PG_Q_HAS_SETOPS,
    PG_Q_HAS_SRFS, PG_Q_HAS_SUBLINKS, PG_Q_HAS_WINDOW, PG_Q_SELECT, PG_RTE_CTE, PG_RTE_LATERAL,
    PG_RTE_SEC_QUALS, PG_RTE_SELF_REF, PG_RTE_SUBQUERY, PgAstRead, PgPtr, RT_LOCAL_UNCOND_W,
    RT_UNCOND, RT_UNCOND_W, RT_WHOLE, find_cte_by_name, list_ptrs, rte_at,
};

/// Expression safety bitflags returned by `CteBarrierHost::expr_flags`.
pub(crate) const BAR_F_VOLATILE: u32 = 1 << 0;
pub(crate) const BAR_F_SUBPLANS: u32 = 1 << 1;
pub(crate) const BAR_F_OUTER_REF: u32 = 1 << 2;
pub(crate) const BAR_F_PARAM: u32 = 1 << 3;
pub(crate) const BAR_F_PLANNER_REPL: u32 = 1 << 4;
pub(crate) const BAR_F_MAY_RAISE: u32 = 1 << 5;
pub(crate) const BAR_F_HAS_CONST: u32 = 1 << 6;
pub(crate) const BAR_F_HAS_AGG: u32 = 1 << 7;

/// Decoded `OpExpr` / `ScalarArrayOpExpr` metadata for barrier checks.
#[derive(Copy, Clone, Debug, Default)]
pub struct BarrierOpInfo {
    pub has_two_args: bool,
    pub builtin_immutable: bool,
    pub hashjoinable: bool,
    pub mergejoinable: bool,
    pub use_or: bool,
    pub same_arg_types: bool,
    pub same_elem_type: bool,
    pub rhs_elem_valid: bool,
    pub rhs_array_nonempty: bool,
    pub a0_relabel_const: bool,
    pub a1_relabel_const: bool,
    pub u0_is_const: bool,
    pub u1_is_const: bool,
    pub u0_const_isnull: bool,
    pub u1_const_isnull: bool,
    pub u0: PgPtr,
    pub u1: PgPtr,
    pub raw0: PgPtr,
    pub raw1: PgPtr,
}

/// Host callbacks required by `cte_barrier_driver`.
pub trait CteBarrierHost: PgAstRead {
    fn and_clauses(&mut self, quals: PgPtr) -> Result<Vec<PgPtr>, Self::Error>;
    fn op_info(&mut self, expr: PgPtr) -> Result<BarrierOpInfo, Self::Error>;
    fn expr_flags(&mut self, expr: PgPtr) -> Result<u32, Self::Error>;
    fn pull_vars(&mut self, expr: PgPtr) -> Result<Vec<PgPtr>, Self::Error>;
    fn quals_ec_safe_seen(
        &mut self,
        clause: PgPtr,
        flags: u8,
        seen: &mut Vec<PgPtr>,
    ) -> Result<bool, Self::Error>;
    fn quals_ec_safe(&mut self, quals: PgPtr, flags: u8) -> Result<bool, Self::Error>;
    fn nulltest_info(&self, nt: PgPtr) -> (bool, PgPtr);
    fn unwrap_relabel(&self, n: PgPtr) -> PgPtr;
    fn cte_inlined(&mut self, cte: PgPtr) -> Result<bool, Self::Error>;
    fn fold_consts(&mut self, n: PgPtr) -> Result<Option<PgPtr>, Self::Error>;
    fn relids_in_jointree(
        &mut self,
        n: PgPtr,
        include_joins: bool,
    ) -> Result<BTreeSet<u32>, Self::Error>;
    fn remap_reader_expr(
        &mut self,
        clause: PgPtr,
        q: PgPtr,
        rti: u32,
    ) -> Result<Option<PgPtr>, Self::Error>;
    fn predicate_refuted(&mut self, mapped: PgPtr, filters: &[PgPtr]) -> Result<bool, Self::Error>;
    fn pull_varnos(&mut self, quals: PgPtr) -> Result<BTreeSet<u32>, Self::Error>;
}

/// Output of `run_mat_barrier_props`.
#[derive(Clone, Debug, Default)]
pub struct BarrierPropsResult {
    pub rt_marks: Vec<(u32, u8)>,
    pub barriers: Vec<PgPtr>,
}

fn op_args_ok(info: &BarrierOpInfo, same_type: bool, is_saop: bool) -> bool {
    let type_ok = if !same_type {
        true
    } else if is_saop {
        info.same_elem_type
    } else {
        info.same_arg_types
    };
    info.builtin_immutable && type_ok && !info.a0_relabel_const && !info.a1_relabel_const
}

fn barrier_expr_vars_ok<H: CteBarrierHost>(h: &mut H, n: PgPtr) -> Result<bool, H::Error> {
    if n.is_null() {
        return Ok(false);
    }
    const BAD: u32 =
        BAR_F_VOLATILE | BAR_F_SUBPLANS | BAR_F_OUTER_REF | BAR_F_PARAM | BAR_F_PLANNER_REPL;
    if (h.expr_flags(n)? & BAD) != 0 {
        return Ok(false);
    }
    let vars = h.pull_vars(n)?;
    if vars.is_empty() {
        return Ok(false);
    }
    for vp in vars {
        let v = h.var_info(vp);
        if v.levelsup != 0 || v.varattno <= 0 {
            return Ok(false);
        }
    }
    Ok(true)
}

fn seen_contains_equal<H: CteBarrierHost>(
    h: &mut H,
    seen: &[PgPtr],
    target: PgPtr,
) -> Result<bool, H::Error> {
    for &prev in seen {
        if h.equal(target, prev)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn barrier_post_op_ok<H: CteBarrierHost>(
    h: &mut H,
    op: PgPtr,
    same_type: bool,
    seen: &mut Vec<PgPtr>,
) -> Result<bool, H::Error> {
    let info = h.op_info(op)?;
    if !info.has_two_args || !op_args_ok(&info, same_type && info.mergejoinable, false) {
        return Ok(false);
    }
    if info.u0_is_const || info.u1_is_const {
        let (k_null, lhs) = if info.u1_is_const {
            (info.u1_const_isnull, info.u0)
        } else {
            (info.u0_const_isnull, info.u1)
        };
        if k_null || !barrier_expr_vars_ok(h, lhs)? || seen_contains_equal(h, seen, lhs)? {
            return Ok(false);
        }
        seen.push(lhs);
        return Ok(true);
    }
    Ok(!info.mergejoinable
        && !h.equal(info.u0, info.u1)?
        && barrier_expr_vars_ok(h, info.u0)?
        && barrier_expr_vars_ok(h, info.u1)?)
}

fn barrier_quals_ok<H: CteBarrierHost>(
    h: &mut H,
    quals: PgPtr,
    same_type: bool,
    allow_post_barrier: bool,
) -> Result<bool, H::Error> {
    let mut seen = Vec::new();
    for c in h.and_clauses(quals)? {
        let kind = h.node_kind(c);
        if kind == PG_NODE_SAOP {
            let info = h.op_info(c)?;
            if !info.has_two_args
                || !info.use_or
                || !info.u1_is_const
                || info.u1_const_isnull
                || !info.rhs_elem_valid
                || !op_args_ok(&info, same_type, true)
                || (h.expr_flags(c)? & BAR_F_MAY_RAISE) != 0
                || h.node_kind(info.u0) != PG_NODE_VAR
                || !info.rhs_array_nonempty
            {
                return Ok(false);
            }
            let v = h.var_info(info.u0);
            if v.levelsup != 0 || v.varattno <= 0 || seen_contains_equal(h, &seen, info.u0)? {
                return Ok(false);
            }
            seen.push(info.u0);
        } else {
            let op_fail = if kind == PG_NODE_OPER_EXPR {
                let info = h.op_info(c)?;
                !info.has_two_args || !op_args_ok(&info, same_type, false)
            } else {
                false
            };
            if (op_fail
                || !h.quals_ec_safe_seen(c, EC_ALLOW_IS_NULL | EC_ALLOW_NON_HASH_OP, &mut seen)?)
                && (!allow_post_barrier
                    || kind != PG_NODE_OPER_EXPR
                    || !barrier_post_op_ok(h, c, same_type, &mut seen)?)
            {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

fn barrier_post_agg_qual_ok<H: CteBarrierHost>(
    h: &mut H,
    q: PgPtr,
    mapped: PgPtr,
    seen_post: &mut Vec<PgPtr>,
) -> Result<bool, H::Error> {
    let qi = h.query_info(q);
    if (qi.flags & PG_Q_HAS_AGGS) == 0
        || (qi.flags & (PG_Q_HAS_GSETS | PG_Q_HAS_DISTINCT | PG_Q_HAS_WINDOW)) != 0
    {
        return Ok(false);
    }
    const BAD: u32 =
        BAR_F_OUTER_REF | BAR_F_PARAM | BAR_F_PLANNER_REPL | BAR_F_VOLATILE | BAR_F_SUBPLANS;
    if (h.expr_flags(mapped)? & BAD) != 0 {
        return Ok(false);
    }
    let kind = h.node_kind(mapped);
    let raw_lhs = if kind == PG_NODE_NULL_TEST {
        let (is_row, arg) = h.nulltest_info(mapped);
        if is_row {
            return Ok(false);
        }
        arg
    } else if kind == PG_NODE_OPER_EXPR {
        let info = h.op_info(mapped)?;
        if !info.has_two_args || !op_args_ok(&info, info.mergejoinable, false) {
            return Ok(false);
        }
        if info.u1_is_const && !info.u1_const_isnull {
            info.u0
        } else if info.u0_is_const && !info.u0_const_isnull {
            info.u1
        } else {
            return Ok(false);
        }
    } else {
        return Ok(false);
    };
    let lhs = h.unwrap_relabel(raw_lhs);
    if lhs.is_null()
        || (h.expr_flags(lhs)? & BAR_F_HAS_AGG) == 0
        || seen_contains_equal(h, seen_post, lhs)?
    {
        return Ok(false);
    }
    seen_post.push(lhs);
    Ok(true)
}

fn from_is_mat_cte_ref<H: CteBarrierHost>(
    h: &mut H,
    q: PgPtr,
    stack: &[PgPtr],
    n: PgPtr,
) -> Result<bool, H::Error> {
    let ji = h.join_info(n);
    if ji.kind != PG_NODE_RANGE_TBL_REF || ji.rti <= 0 {
        return Ok(false);
    }
    let Some(rte) = rte_at(h, q, ji.rti as u32) else {
        return Ok(false);
    };
    let ri = h.rte_info(rte);
    if ri.kind != PG_RTE_CTE
        || (ri.flags & PG_RTE_SELF_REF) != 0
        || (ri.ctelevelsup as usize) >= stack.len()
    {
        return Ok(false);
    }
    if let Some((cte, _)) = find_cte_by_name(h, stack[ri.ctelevelsup as usize], &ri.ctename) {
        return Ok(!h.cte_inlined(cte)?);
    }
    Ok(false)
}

fn expr_const_free_in_rels<H: CteBarrierHost>(
    h: &mut H,
    n: PgPtr,
    rels: &BTreeSet<u32>,
    allow_raise: bool,
) -> Result<bool, H::Error> {
    if n.is_null() {
        return Ok(false);
    }
    let fl = h.expr_flags(n)?;
    const BASE_BAD: u32 = BAR_F_HAS_CONST
        | BAR_F_VOLATILE
        | BAR_F_OUTER_REF
        | BAR_F_PARAM
        | BAR_F_PLANNER_REPL
        | BAR_F_SUBPLANS;
    if (fl & BASE_BAD) != 0 || (!allow_raise && (fl & BAR_F_MAY_RAISE) != 0) {
        return Ok(false);
    }
    let vars = h.pull_vars(n)?;
    if vars.is_empty() {
        return Ok(false);
    }
    let mut saw = false;
    for vp in vars {
        let v = h.var_info(vp);
        if v.levelsup != 0 || v.varattno <= 0 || !rels.contains(&v.varno) {
            return Ok(false);
        }
        saw = true;
    }
    Ok(saw)
}

#[allow(clippy::too_many_arguments)]
fn join_on_pure_equijoin<H: CteBarrierHost>(
    h: &mut H,
    q: PgPtr,
    stack: &[PgPtr],
    rarg: PgPtr,
    quals: PgPtr,
    lrels: &BTreeSet<u32>,
    rrels: &BTreeSet<u32>,
    larg_unfiltered_mat_cte: bool,
    allow_raise: bool,
) -> Result<bool, H::Error> {
    if quals.is_null() {
        return Ok(true);
    }
    let Some(folded) = h.fold_consts(quals)? else {
        return Ok(false);
    };
    let clauses = h.and_clauses(folded)?;
    if clauses.len() == 1 {
        let c = clauses[0];
        if h.node_kind(c) != PG_NODE_OPER_EXPR {
            return Ok(false);
        }
        let info = h.op_info(c)?;
        if !info.has_two_args
            || (!allow_raise && (h.expr_flags(c)? & BAR_F_MAY_RAISE) != 0)
            || !op_args_ok(&info, true, false)
            || !info.hashjoinable
        {
            return Ok(false);
        }
        let lr = expr_const_free_in_rels(h, info.raw0, lrels, allow_raise)?
            && expr_const_free_in_rels(h, info.raw1, rrels, allow_raise)?;
        let rl = !lr
            && expr_const_free_in_rels(h, info.raw0, rrels, allow_raise)?
            && expr_const_free_in_rels(h, info.raw1, lrels, allow_raise)?;
        return Ok(lr || rl);
    }
    if !from_is_mat_cte_ref(h, q, stack, rarg)? && !larg_unfiltered_mat_cte {
        return Ok(false);
    }
    let mut seen_vars = Vec::new();
    for c in clauses {
        if h.node_kind(c) != PG_NODE_OPER_EXPR {
            return Ok(false);
        }
        let info = h.op_info(c)?;
        if !info.has_two_args
            || (h.expr_flags(c)? & BAR_F_MAY_RAISE) != 0
            || !op_args_ok(&info, true, false)
            || !info.hashjoinable
            || h.node_kind(info.u0) != PG_NODE_VAR
            || h.node_kind(info.u1) != PG_NODE_VAR
        {
            return Ok(false);
        }
        let lv = h.var_info(info.u0);
        let rv = h.var_info(info.u1);
        if lv.levelsup != 0 || lv.varattno <= 0 || rv.levelsup != 0 || rv.varattno <= 0 {
            return Ok(false);
        }
        let lr = lrels.contains(&lv.varno) && rrels.contains(&rv.varno);
        let rl = rrels.contains(&lv.varno) && lrels.contains(&rv.varno);
        if lr == rl
            || seen_contains_equal(h, &seen_vars, info.u0)?
            || seen_contains_equal(h, &seen_vars, info.u1)?
        {
            return Ok(false);
        }
        seen_vars.push(info.u0);
        seen_vars.push(info.u1);
    }
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
fn cte_uncond_mat_barrier<H: CteBarrierHost>(
    h: &mut H,
    cte: PgPtr,
    rti: u32,
    stack: &[PgPtr],
    rtelevelsup: usize,
    owner: PgPtr,
    name: &str,
    want: PgPtr,
    depth: i32,
    filters: &[PgPtr],
) -> Result<PgPtr, H::Error> {
    if cte.is_null() {
        return Ok(PgPtr::default());
    }
    let ci = h.cte_info(cte);
    if ci.recursive
        || (!stack.is_empty() && stack[rtelevelsup] == owner && ci.name == name)
        || h.node_kind(ci.ctequery) != PG_NODE_QUERY
    {
        return Ok(PgPtr::default());
    }
    if !h.cte_inlined(cte)? {
        if want.is_null() {
            return Ok(
                if ci.mat == PG_CTE_MAT_ALWAYS || (ci.mat == PG_CTE_MAT_DEFAULT && ci.refcount > 1)
                {
                    cte
                } else {
                    PgPtr::default()
                },
            );
        }
        if cte == want {
            return Ok(cte);
        }
    }
    let mut sub_stack = Vec::with_capacity(stack.len() - rtelevelsup + 1);
    sub_stack.push(ci.ctequery);
    sub_stack.extend_from_slice(&stack[rtelevelsup..]);
    find_uncond_mat_barrier(
        h,
        ci.ctequery,
        rti,
        &sub_stack,
        owner,
        name,
        want,
        depth + 1,
        filters,
    )
}

#[allow(clippy::too_many_arguments)]
fn from_uncond_mat_barrier<H: CteBarrierHost>(
    h: &mut H,
    q: PgPtr,
    stack: &[PgPtr],
    n: PgPtr,
    owner: PgPtr,
    name: &str,
    want: PgPtr,
    depth: i32,
    filters: &[PgPtr],
) -> Result<PgPtr, H::Error> {
    h.check_stack_and_int()?;
    if n.is_null() || depth > 8 {
        return Ok(PgPtr::default());
    }
    let ji = h.join_info(n);
    if ji.kind == PG_NODE_RANGE_TBL_REF && ji.rti > 0 {
        let rti = ji.rti as u32;
        let Some(rte) = rte_at(h, q, rti) else {
            return Ok(PgPtr::default());
        };
        let ri = h.rte_info(rte);
        if (ri.flags & (PG_RTE_SEC_QUALS | PG_RTE_LATERAL)) != 0 {
            return Ok(PgPtr::default());
        }
        if ri.kind == PG_RTE_SUBQUERY && !ri.subquery.is_null() {
            let mut sub_stack = Vec::with_capacity(stack.len() + 1);
            sub_stack.push(ri.subquery);
            sub_stack.extend_from_slice(stack);
            return find_uncond_mat_barrier(
                h,
                ri.subquery,
                rti,
                &sub_stack,
                owner,
                name,
                want,
                depth + 1,
                filters,
            );
        }
        if ri.kind == PG_RTE_CTE
            && (ri.flags & PG_RTE_SELF_REF) == 0
            && (ri.ctelevelsup as usize) < stack.len()
        {
            let lvl = ri.ctelevelsup as usize;
            if let Some((c, _)) = find_cte_by_name(h, stack[lvl], &ri.ctename) {
                return cte_uncond_mat_barrier(
                    h, c, rti, stack, lvl, owner, name, want, depth, filters,
                );
            }
        }
        return Ok(PgPtr::default());
    }
    if ji.kind == PG_NODE_FROM_EXPR && h.list_len(ji.a) == 1 {
        return from_uncond_mat_barrier(
            h,
            q,
            stack,
            h.list_nth(ji.a, 0),
            owner,
            name,
            want,
            depth,
            filters,
        );
    }
    if ji.kind != PG_NODE_JOIN_EXPR {
        return Ok(PgPtr::default());
    }
    if ji.jtype != PG_JOIN_LEFT && ji.jtype != PG_JOIN_INNER {
        return Ok(PgPtr::default());
    }
    if !ji.quals.is_null() {
        let qf = h.expr_flags(ji.quals)?;
        const BAD: u32 = BAR_F_OUTER_REF | BAR_F_PLANNER_REPL | BAR_F_VOLATILE | BAR_F_SUBPLANS;
        if (qf & BAD) != 0 || (ji.jtype == PG_JOIN_INNER && (qf & BAR_F_MAY_RAISE) != 0) {
            return Ok(PgPtr::default());
        }
    }
    if ji.jtype == PG_JOIN_INNER && !ji.quals.is_null() {
        let lrels = h.relids_in_jointree(ji.a, false)?;
        let rrels = h.relids_in_jointree(ji.b, false)?;
        if !join_on_pure_equijoin(h, q, stack, ji.b, ji.quals, &lrels, &rrels, false, false)? {
            return Ok(PgPtr::default());
        }
    }
    let (lfilters, rfilters) = if !filters.is_empty() {
        if ji.jtype != PG_JOIN_LEFT {
            return Ok(PgPtr::default());
        }
        let lrels = h.relids_in_jointree(ji.a, false)?;
        let rrels = h.relids_in_jointree(ji.b, false)?;
        let mut allrels = lrels.clone();
        allrels.extend(&rrels);
        let mut lf = Vec::new();
        let mut rf = Vec::new();
        let mut has_cross = false;
        for &c in filters {
            let vars = h.pull_vars(c)?;
            if vars.is_empty() {
                return Ok(PgPtr::default());
            }
            let mut cvars = BTreeSet::new();
            for vp in vars {
                let v = h.var_info(vp);
                if v.levelsup != 0 || v.varno == 0 {
                    return Ok(PgPtr::default());
                }
                cvars.insert(v.varno);
            }
            let in_l = cvars.is_subset(&lrels);
            let in_r = cvars.is_subset(&rrels);
            let cross = !in_l
                && !in_r
                && !cvars.is_disjoint(&lrels)
                && !cvars.is_disjoint(&rrels)
                && cvars.is_subset(&allrels);
            if (in_l && in_r) || (!in_l && !in_r && !cross) {
                return Ok(PgPtr::default());
            }
            if in_l {
                lf.push(c);
            } else if in_r {
                rf.push(c);
            } else {
                has_cross = true;
            }
        }
        if (!rf.is_empty() || has_cross)
            && (!lf.is_empty()
                || !from_is_mat_cte_ref(h, q, stack, ji.a)?
                || !join_on_pure_equijoin(h, q, stack, ji.b, ji.quals, &lrels, &rrels, true, true)?)
        {
            return Ok(PgPtr::default());
        }
        (lf, rf)
    } else {
        (Vec::new(), Vec::new())
    };
    let lcte = from_uncond_mat_barrier(h, q, stack, ji.a, owner, name, want, depth + 1, &lfilters)?;
    if lcte.is_null() {
        return Ok(PgPtr::default());
    }
    let rcte = from_uncond_mat_barrier(h, q, stack, ji.b, owner, name, lcte, depth + 1, &rfilters)?;
    Ok(if rcte == lcte { lcte } else { PgPtr::default() })
}

fn clauses_share_var<H: CteBarrierHost>(h: &mut H, a: PgPtr, b: PgPtr) -> Result<bool, H::Error> {
    let va = h.pull_vars(a)?;
    let vb = h.pull_vars(b)?;
    for &xa in &va {
        for &xb in &vb {
            if h.equal(xa, xb)? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

#[allow(clippy::too_many_arguments)]
fn find_uncond_mat_barrier<H: CteBarrierHost>(
    h: &mut H,
    q: PgPtr,
    rti: u32,
    stack: &[PgPtr],
    owner: PgPtr,
    name: &str,
    want: PgPtr,
    depth: i32,
    inherited: &[PgPtr],
) -> Result<PgPtr, H::Error> {
    if q.is_null() || depth > 8 {
        return Ok(PgPtr::default());
    }
    let qi = h.query_info(q);
    const BAD: u32 = PG_Q_HAS_LIMIT
        | PG_Q_HAS_OFFSET
        | PG_Q_HAS_HAVING
        | PG_Q_HAS_SETOPS
        | PG_Q_HAS_ROWMARKS
        | PG_Q_HAS_SRFS
        | PG_Q_HAS_SUBLINKS;
    if (qi.flags & PG_Q_SELECT) == 0
        || (qi.flags & BAD) != 0
        || h.contain_volatile(q)?
        || qi.jointree.is_null()
    {
        return Ok(PgPtr::default());
    }
    let fj = h.join_info(qi.jointree);
    if h.list_len(fj.a) != 1
        || ((qi.flags & PG_Q_HAS_WINDOW) != 0 && (h.expr_flags(qi.tlist)? & BAR_F_MAY_RAISE) != 0)
    {
        return Ok(PgPtr::default());
    }
    let mut quals = fj.quals;
    if !quals.is_null() {
        const QBAD: u32 =
            BAR_F_OUTER_REF | BAR_F_PARAM | BAR_F_PLANNER_REPL | BAR_F_VOLATILE | BAR_F_MAY_RAISE;
        if (h.expr_flags(quals)? & QBAD) != 0 {
            return Ok(PgPtr::default());
        }
        let Some(fq) = h.fold_consts(quals)? else {
            return Ok(PgPtr::default());
        };
        quals = fq;
        if !barrier_quals_ok(h, quals, false, false)? {
            return Ok(PgPtr::default());
        }
    }
    let mut filters = h.and_clauses(quals)?;
    let first_from = h.list_nth(fj.a, 0);
    if !inherited.is_empty() {
        let ffj = h.join_info(first_from);
        let from_ok = ffj.kind == PG_NODE_RANGE_TBL_REF
            || (ffj.kind == PG_NODE_JOIN_EXPR && ffj.jtype == PG_JOIN_LEFT);
        if !from_ok || (qi.flags & (PG_Q_HAS_WINDOW | PG_Q_HAS_GSETS | PG_Q_HAS_DISTINCT)) != 0 {
            return Ok(PgPtr::default());
        }
    }
    let mut seen_post = Vec::new();
    for &clause in inherited {
        let Some(mapped_raw) = h.remap_reader_expr(clause, q, rti)? else {
            return Ok(PgPtr::default());
        };
        let Some(mapped) = h.fold_consts(mapped_raw)? else {
            return Ok(PgPtr::default());
        };
        if (qi.flags & (PG_Q_HAS_AGGS | PG_Q_HAS_GROUP_CLAUSE)) != 0 {
            if !barrier_post_agg_qual_ok(h, q, mapped, &mut seen_post)? {
                return Ok(PgPtr::default());
            }
            continue;
        }
        let mut same_var = false;
        for &prev in &filters {
            if clauses_share_var(h, mapped, prev)? {
                same_var = true;
                if !barrier_quals_ok(h, prev, true, false)? {
                    return Ok(PgPtr::default());
                }
            }
        }
        if !barrier_quals_ok(h, mapped, same_var, !same_var)?
            || h.predicate_refuted(mapped, &filters)?
        {
            return Ok(PgPtr::default());
        }
        filters.push(mapped);
    }
    from_uncond_mat_barrier(h, q, stack, first_from, owner, name, want, depth, &filters)
}

fn mark_from_rtis<H: CteBarrierHost>(
    h: &H,
    n: PgPtr,
    keep_flags: u8,
    rt_flags: &mut [u8],
    marks: &mut Vec<(u32, u8)>,
) {
    if n.is_null() {
        return;
    }
    let ji = h.join_info(n);
    if ji.kind == PG_NODE_RANGE_TBL_REF && ji.rti >= 1 {
        let idx = ji.rti as usize;
        if idx < rt_flags.len() && rt_flags[idx] == 0 {
            rt_flags[idx] = keep_flags;
            marks.push((ji.rti as u32, keep_flags));
        }
    } else if ji.kind == PG_NODE_FROM_EXPR && h.list_len(ji.a) == 1 {
        mark_from_rtis(h, h.list_nth(ji.a, 0), keep_flags, rt_flags, marks);
    } else if ji.kind == PG_NODE_JOIN_EXPR {
        mark_from_rtis(h, ji.a, keep_flags, rt_flags, marks);
        if ji.jtype == PG_JOIN_INNER || ji.jtype == PG_JOIN_FULL {
            mark_from_rtis(h, ji.b, keep_flags, rt_flags, marks);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn mat_barrier_from_walk<H: CteBarrierHost>(
    h: &mut H,
    q: PgPtr,
    stack: &[PgPtr],
    n: PgPtr,
    owner: PgPtr,
    name: &str,
    qvars: &BTreeSet<u32>,
    ec_direct: bool,
    filters: &[PgPtr],
    keep_flags: u8,
    rt_flags: &mut [u8],
    out: &mut BarrierPropsResult,
) -> Result<(), H::Error> {
    if n.is_null() {
        return Ok(());
    }
    let ji = h.join_info(n);
    if ji.kind == PG_NODE_RANGE_TBL_REF && ji.rti >= 1 {
        let rti = ji.rti as u32;
        if (rti as usize) < rt_flags.len()
            && rt_flags[rti as usize] == 0
            && let Some(rte) = rte_at(h, q, rti)
            && (qvars.is_empty() || (qvars.len() == 1 && qvars.contains(&rti)))
        {
            let ri = h.rte_info(rte);
            let mut inlined_wrap = ri.kind == PG_RTE_SUBQUERY;
            if !inlined_wrap
                && ri.kind == PG_RTE_CTE
                && (ri.flags & PG_RTE_SELF_REF) == 0
                && (ri.ctelevelsup as usize) < stack.len()
                && let Some((c, _)) =
                    find_cte_by_name(h, stack[ri.ctelevelsup as usize], &ri.ctename)
            {
                inlined_wrap = h.cte_inlined(c)?;
            }
            if ec_direct || inlined_wrap {
                let cte = from_uncond_mat_barrier(
                    h,
                    q,
                    stack,
                    n,
                    owner,
                    name,
                    PgPtr::default(),
                    1,
                    filters,
                )?;
                if !cte.is_null() {
                    rt_flags[rti as usize] = keep_flags;
                    out.rt_marks.push((rti, keep_flags));
                    if !out.barriers.contains(&cte) {
                        out.barriers.push(cte);
                    }
                }
            }
        }
    } else if ji.kind == PG_NODE_FROM_EXPR && h.list_len(ji.a) == 1 {
        mat_barrier_from_walk(
            h,
            q,
            stack,
            h.list_nth(ji.a, 0),
            owner,
            name,
            qvars,
            ec_direct,
            filters,
            keep_flags,
            rt_flags,
            out,
        )?;
    } else if ji.kind == PG_NODE_JOIN_EXPR {
        let cte =
            from_uncond_mat_barrier(h, q, stack, n, owner, name, PgPtr::default(), 1, filters)?;
        if !cte.is_null() {
            mark_from_rtis(h, n, keep_flags, rt_flags, &mut out.rt_marks);
            if !out.barriers.contains(&cte) {
                out.barriers.push(cte);
            }
            return Ok(());
        }
        let sides = [
            if ji.jtype == PG_JOIN_LEFT || ji.jtype == PG_JOIN_FULL {
                ji.a
            } else {
                PgPtr::default()
            },
            if ji.jtype == PG_JOIN_RIGHT || ji.jtype == PG_JOIN_FULL {
                ji.b
            } else {
                PgPtr::default()
            },
        ];
        let other = [ji.b, ji.a];
        for i in 0..2 {
            if !sides[i].is_null() {
                let rels = h.relids_in_jointree(other[i], true)?;
                if qvars.is_disjoint(&rels) {
                    mat_barrier_from_walk(
                        h, q, stack, sides[i], owner, name, qvars, ec_direct, filters, keep_flags,
                        rt_flags, out,
                    )?;
                }
            }
        }
    }
    Ok(())
}

fn barrier_outer_quals_ok<H: CteBarrierHost>(
    h: &mut H,
    quals: PgPtr,
) -> Result<Option<PgPtr>, H::Error> {
    const BAD: u32 =
        BAR_F_OUTER_REF | BAR_F_PARAM | BAR_F_PLANNER_REPL | BAR_F_VOLATILE | BAR_F_SUBPLANS;
    if (h.expr_flags(quals)? & BAD) != 0 {
        return Ok(None);
    }
    let Some(folded) = h.fold_consts(quals)? else {
        return Ok(None);
    };
    if !barrier_quals_ok(h, folded, false, true)? {
        return Ok(None);
    }
    Ok(Some(folded))
}

/// Public entry for `sift_cte_mat_barrier_props`.
#[allow(clippy::too_many_arguments)]
pub fn run_mat_barrier_props<H: CteBarrierHost>(
    h: &mut H,
    q: PgPtr,
    f: PgPtr,
    stack_list: PgPtr,
    owner: PgPtr,
    name: &str,
    whole: bool,
    rt_flags_in: &[u8],
) -> Result<BarrierPropsResult, H::Error> {
    let qi = h.query_info(q);
    let fqi = h.query_info(f);
    const BAD: u32 = PG_Q_HAS_LIMIT
        | PG_Q_HAS_OFFSET
        | PG_Q_HAS_HAVING
        | PG_Q_HAS_SETOPS
        | PG_Q_HAS_ROWMARKS
        | PG_Q_HAS_SRFS;
    let raw_quals = if fqi.jointree.is_null() {
        PgPtr::default()
    } else {
        h.join_info(fqi.jointree).quals
    };
    if (qi.flags & PG_Q_SELECT) == 0
        || (qi.flags & BAD) != 0
        || !fqi.having.is_null()
        || raw_quals.is_null()
    {
        return Ok(BarrierPropsResult::default());
    }
    let Some(quals) = barrier_outer_quals_ok(h, raw_quals)? else {
        return Ok(BarrierPropsResult::default());
    };
    let ec_direct = (h.expr_flags(quals)? & BAR_F_MAY_RAISE) == 0
        && h.quals_ec_safe(quals, EC_ALLOW_IS_NULL)?;
    let filters = h.and_clauses(quals)?;
    let qvars = h.pull_varnos(quals)?;
    let keep_flags = RT_UNCOND
        | if whole { RT_WHOLE } else { 0 }
        | if (h.expr_flags(qi.tlist)? & BAR_F_PLANNER_REPL) == 0 {
            RT_UNCOND_W | RT_LOCAL_UNCOND_W
        } else {
            0
        };
    let stack = list_ptrs(h, stack_list);
    let mut rt_flags = rt_flags_in.to_vec();
    let mut out = BarrierPropsResult::default();
    mat_barrier_from_walk(
        h,
        q,
        &stack,
        fqi.jointree,
        owner,
        name,
        &qvars,
        ec_direct,
        &filters,
        keep_flags,
        &mut rt_flags,
        &mut out,
    )?;
    Ok(out)
}

/// Public entry for `sift_cte_query_mat_barrier`.
pub fn run_query_mat_barrier<H: CteBarrierHost>(
    h: &mut H,
    q: PgPtr,
    f: PgPtr,
    stack_list: PgPtr,
    owner: PgPtr,
    name: &str,
) -> Result<PgPtr, H::Error> {
    let qi = h.query_info(q);
    let fqi = h.query_info(f);
    const BAD: u32 = PG_Q_HAS_LIMIT
        | PG_Q_HAS_OFFSET
        | PG_Q_HAS_HAVING
        | PG_Q_HAS_SETOPS
        | PG_Q_HAS_ROWMARKS
        | PG_Q_HAS_SRFS
        | PG_Q_HAS_SUBLINKS;
    if (qi.flags & PG_Q_SELECT) == 0
        || (qi.flags & BAD) != 0
        || !fqi.having.is_null()
        || h.contain_volatile(q)?
        || fqi.jointree.is_null()
    {
        return Ok(PgPtr::default());
    }
    let raw_quals = h.join_info(fqi.jointree).quals;
    let filters = if !raw_quals.is_null() {
        let Some(quals) = barrier_outer_quals_ok(h, raw_quals)? else {
            return Ok(PgPtr::default());
        };
        h.and_clauses(quals)?
    } else {
        Vec::new()
    };
    let stack = list_ptrs(h, stack_list);
    from_uncond_mat_barrier(
        h,
        q,
        &stack,
        fqi.jointree,
        owner,
        name,
        PgPtr::default(),
        1,
        &filters,
    )
}
