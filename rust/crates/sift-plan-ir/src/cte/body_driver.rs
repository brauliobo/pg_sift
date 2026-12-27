//! Safe Rust driver for CTE body safety, column reachability, reader coverage,
//! calendar endpoint bounds, and FROM/setop property helpers (`src/agg/plan/cte_read_body.c`).

use std::collections::BTreeSet;

pub use crate::cte::body::run_calendar_endpoint;
pub use crate::cte::body::run_from_covers_uncond;
pub use crate::cte::body::run_lhs_rels;
pub use crate::cte::body::run_ref_in_reading;
pub use crate::cte::body::run_setop_props;
pub use crate::cte::body::run_sub_quals_ok;

use crate::pg_ast::{
    PG_NODE_AGGREF, PG_NODE_CONST, PG_NODE_QUERY, PG_NODE_RANGE_TBL_REF, PG_NODE_SETOP,
    PG_Q_HAS_AGGS, PG_Q_HAS_DISTINCT, PG_Q_HAS_GROUP_CLAUSE, PG_Q_HAS_GSETS, PG_Q_HAS_HAVING,
    PG_Q_HAS_LIMIT, PG_Q_HAS_OFFSET, PG_Q_HAS_ROWMARKS, PG_Q_HAS_SETOPS, PG_Q_HAS_SRFS,
    PG_Q_HAS_WINDOW, PG_Q_SELECT, PG_RTE_CTE, PG_RTE_JOIN, PG_RTE_LATERAL, PG_RTE_RELATION,
    PG_RTE_SEC_QUALS, PG_RTE_SELF_REF, PG_RTE_SUBQUERY, PgAstRead, PgPtr, find_cte_by_name,
    list_ptrs, rte_at,
};

/// Microseconds per day (`USECS_PER_DAY` in PostgreSQL).
pub const CAL_USECS_PER_DAY: i64 = 86_400_000_000;
/// `DATETIME_MIN_JULIAN - POSTGRES_EPOCH_JDATE`.
pub const CAL_MIN_DAY: i64 = -2_451_545;
/// `TIMESTAMP_END_JULIAN - POSTGRES_EPOCH_JDATE`.
pub const CAL_END_DAY: i64 = 106_751_983;

/// Result of `run_check_body`.
#[derive(Clone, Debug, Default)]
pub struct CheckBodyResult {
    pub ok: bool,
    pub raising: Vec<i32>,
    pub folded: Vec<i32>,
    pub rest: bool,
    pub where_raises: bool,
    pub only_hoist_where: bool,
    pub exact_where: bool,
}

/// Step returned by `CteBodyHost::eval_col_step`.
#[derive(Copy, Clone, Debug, Default)]
pub struct EvalColStep {
    /// 0=stop/false, 1=match(var), 2=recurse_child, 3=recurse_list, 4=agg_child(need_agg=false)
    pub action: u8,
    pub next: PgPtr,
}

/// Calendar endpoint AST step returned by `CteBodyHost::cal_endpoint_step`.
#[derive(Copy, Clone, Debug, Default)]
pub struct CalEndpointStep {
    /// 0=unsupported, 1=finite_date(val), 2=finite_ts(val), 3=date_pl_interval(arg, dlo, dhi),
    /// 4=date_trunc(arg, tz_margin_days), 5=date_ts_cast(arg, tz_margin_days)
    pub kind: u8,
    pub val: i64,
    pub val2: i64,
    pub child: PgPtr,
}

/// Parameters for `run_col_reaches_rel`.
#[derive(Clone, Debug)]
pub struct ColReachParams {
    pub parents_top_first: PgPtr,
    pub owner: PgPtr,
    pub body: PgPtr,
    pub name: String,
    pub safe_queries: PgPtr,
    pub reader_varno: u32,
    pub fn_rte: PgPtr,
    pub depth: i32,
    pub where_raises: bool,
    pub require_body: bool,
}

/// Host callbacks required by `cte_body_driver`.
pub trait CteBodyHost: PgAstRead {
    fn prepare_check_body(
        &mut self,
        owner: PgPtr,
        cte: PgPtr,
        ancestors: PgPtr,
    ) -> Result<(PgPtr, PgPtr), Self::Error>;
    fn cte_union_all(&mut self, setops: PgPtr) -> Result<bool, Self::Error>;
    fn body_expr_may_raise_stack(
        &mut self,
        parents: PgPtr,
        extra_parent: PgPtr,
        q: PgPtr,
        expr: PgPtr,
        safe_queries: PgPtr,
        skip_aggs: bool,
    ) -> Result<bool, Self::Error>;
    fn clear_arm_quals(&mut self, arm: PgPtr) -> Result<(), Self::Error>;
    fn query_sorts_raise(&mut self, q: PgPtr) -> Result<bool, Self::Error>;
    fn projects_after_join(
        &mut self,
        top: PgPtr,
        owner: PgPtr,
        cte: PgPtr,
        resno: i16,
    ) -> Result<bool, Self::Error>;
    fn folds_safe_inputs(&mut self, body: PgPtr, expr: PgPtr) -> Result<bool, Self::Error>;
    fn body_exact_bounded(
        &mut self,
        top: PgPtr,
        parents: PgPtr,
        cte: PgPtr,
    ) -> Result<bool, Self::Error>;
    fn body_only_hoist_where_raises(
        &mut self,
        parents: PgPtr,
        ancestors: PgPtr,
        cte: PgPtr,
        safe_queries: PgPtr,
    ) -> Result<bool, Self::Error>;
    fn tle_info(&self, te: PgPtr) -> (i16, bool, u32, PgPtr);
    fn tle_by_resno(&self, tlist: PgPtr, resno: i16) -> (bool, bool, PgPtr);
    fn contain_var_clause(&mut self, expr: PgPtr) -> Result<bool, Self::Error>;
    fn pull_vars(&mut self, expr: PgPtr) -> Result<Vec<PgPtr>, Self::Error>;
    fn pull_varnos(&mut self, expr: PgPtr) -> Result<BTreeSet<u32>, Self::Error>;
    fn and_clauses(&mut self, quals: PgPtr) -> Result<Vec<PgPtr>, Self::Error>;
    #[allow(clippy::too_many_arguments)]
    fn exists_same_srf(
        &mut self,
        parents: PgPtr,
        body: PgPtr,
        clause: PgPtr,
        reader_varno: u32,
        fn_rte: PgPtr,
        depth: i32,
        tvars: &[u32],
        safe_queries: PgPtr,
    ) -> Result<bool, Self::Error>;
    fn cte_inlined(&mut self, cte: PgPtr) -> Result<bool, Self::Error>;
    fn fold_spine_expr(&mut self, expr: PgPtr) -> Result<Option<PgPtr>, Self::Error>;
    fn query_limits(&self, q: PgPtr) -> (PgPtr, PgPtr);
    fn limit_raises(&mut self, expr: PgPtr) -> Result<bool, Self::Error>;
    fn const_int8_info(&self, n: PgPtr) -> (bool, bool, i64);
    fn reader_conds(&mut self, q: PgPtr) -> Result<PgPtr, Self::Error>;
    fn cols_read(
        &mut self,
        q: PgPtr,
        rti: u32,
        all: bool,
        used: PgPtr,
    ) -> Result<(bool, BTreeSet<i32>), Self::Error>;
    fn planner_replaces(&mut self, n: PgPtr) -> Result<bool, Self::Error>;
    fn conds_on_folded(
        &mut self,
        conds: PgPtr,
        rti: u32,
        folded: PgPtr,
    ) -> Result<bool, Self::Error>;
    fn col_evaluated(
        &mut self,
        q: PgPtr,
        rti: u32,
        col: i16,
        all: bool,
        used: PgPtr,
    ) -> Result<bool, Self::Error>;
    fn sgc_expr(&mut self, sgc: PgPtr, tlist: PgPtr) -> Result<PgPtr, Self::Error>;
    fn eval_col_step(&self, n: PgPtr, need_agg: bool, rti: u32, col: i16) -> EvalColStep;
    fn cal_endpoint_step(&mut self, n: PgPtr) -> Result<CalEndpointStep, Self::Error>;
    fn sub_qual_clause_info(&self, clause: PgPtr) -> (bool, bool, PgPtr);
    fn groups_raise_lists(
        &mut self,
        chk: PgPtr,
        no_quals: PgPtr,
    ) -> Result<(bool, Vec<PgPtr>), Self::Error>;
    fn group_expr_quiet_after_body(
        &mut self,
        q: PgPtr,
        key: PgPtr,
        body: PgPtr,
        rti: u32,
    ) -> Result<bool, Self::Error>;
    fn strip_pg17_quiet_groups(&mut self, chk: PgPtr, groups: PgPtr) -> Result<(), Self::Error>;
}

fn union_all_strip_arm_where<H: CteBodyHost>(
    h: &mut H,
    parents: PgPtr,
    rest_q: PgPtr,
    safe_queries: PgPtr,
    arm_where_raises: &mut bool,
) -> Result<bool, H::Error> {
    let rqi = h.query_info(rest_q);
    const BAD: u32 = PG_Q_HAS_AGGS
        | PG_Q_HAS_GROUP_CLAUSE
        | PG_Q_HAS_GSETS
        | PG_Q_HAS_HAVING
        | PG_Q_HAS_LIMIT
        | PG_Q_HAS_OFFSET
        | PG_Q_HAS_WINDOW
        | PG_Q_HAS_DISTINCT;
    if rqi.setops.is_null() || !h.cte_union_all(rqi.setops)? || (rqi.flags & BAD) != 0 {
        return Ok(false);
    }
    for rte in list_ptrs(h, rqi.rtable) {
        let ri = h.rte_info(rte);
        if ri.kind != PG_RTE_SUBQUERY || ri.subquery.is_null() {
            return Ok(false);
        }
        let arm = ri.subquery;
        let aqi = h.query_info(arm);
        if (aqi.flags & (BAD | PG_Q_HAS_SETOPS)) != 0 {
            return Ok(false);
        }
        if !aqi.jointree.is_null() {
            let aj = h.join_info(aqi.jointree);
            if !aj.quals.is_null() {
                if h.body_expr_may_raise_stack(parents, rest_q, arm, aj.quals, safe_queries, false)?
                {
                    *arm_where_raises = true;
                }
                h.clear_arm_quals(arm)?;
            }
        }
    }
    Ok(true)
}

/// Public entry for `sift_cte_check_body`.
#[allow(clippy::too_many_arguments)]
pub fn run_check_body<H: CteBodyHost>(
    h: &mut H,
    top: PgPtr,
    owner: PgPtr,
    cte: PgPtr,
    ancestors: PgPtr,
    parents_top_first: PgPtr,
    safe_queries: PgPtr,
    force_where_raises: bool,
) -> Result<CheckBodyResult, H::Error> {
    let (chk_body, rest) = h.prepare_check_body(owner, cte, ancestors)?;
    let mut union_all_where = false;
    let union_all_body = union_all_strip_arm_where(
        h,
        parents_top_first,
        rest,
        safe_queries,
        &mut union_all_where,
    )?;
    let bqi = h.query_info(chk_body);
    let rest_raises = h.query_sorts_raise(chk_body)?
        || h.body_expr_may_raise_stack(
            parents_top_first,
            PgPtr::default(),
            chk_body,
            rest,
            safe_queries,
            false,
        )?
        || h.body_expr_may_raise_stack(
            parents_top_first,
            PgPtr::default(),
            chk_body,
            bqi.having,
            safe_queries,
            true,
        )?;
    let mut out = CheckBodyResult {
        rest: rest_raises,
        ..CheckBodyResult::default()
    };
    let jt_quals = if bqi.jointree.is_null() {
        PgPtr::default()
    } else {
        h.join_info(bqi.jointree).quals
    };
    out.where_raises = force_where_raises
        || union_all_where
        || (!jt_quals.is_null()
            && h.body_expr_may_raise_stack(
                parents_top_first,
                PgPtr::default(),
                chk_body,
                jt_quals,
                safe_queries,
                false,
            )?);
    const WHERE_BAD: u32 = PG_Q_HAS_AGGS
        | PG_Q_HAS_GROUP_CLAUSE
        | PG_Q_HAS_GSETS
        | PG_Q_HAS_HAVING
        | PG_Q_HAS_LIMIT
        | PG_Q_HAS_OFFSET
        | PG_Q_HAS_WINDOW
        | PG_Q_HAS_DISTINCT;
    if out.where_raises
        && ((bqi.flags & WHERE_BAD) != 0 || (!bqi.setops.is_null() && !union_all_body))
    {
        return Ok(out);
    }
    let projection_quals = !out.where_raises && !out.rest;
    for te in list_ptrs(h, bqi.tlist) {
        let (resno, resjunk, _, expr) = h.tle_info(te);
        let is_agg = h.node_kind(expr) == PG_NODE_AGGREF;
        if !h.body_expr_may_raise_stack(
            parents_top_first,
            PgPtr::default(),
            chk_body,
            expr,
            safe_queries,
            is_agg,
        )? {
            continue;
        }
        if projection_quals
            && !h.body_expr_may_raise_stack(
                parents_top_first,
                PgPtr::default(),
                chk_body,
                expr,
                safe_queries,
                true,
            )?
            && h.projects_after_join(top, owner, cte, resno)?
        {
            continue;
        }
        if resjunk {
            return Ok(out);
        }
        out.raising.push(i32::from(resno));
        if h.folds_safe_inputs(chk_body, expr)? {
            out.folded.push(i32::from(resno));
        }
    }
    if out.raising.is_empty()
        && !out.where_raises
        && out.rest
        && !h.query_sorts_raise(chk_body)?
        && h.body_exact_bounded(top, parents_top_first, cte)?
    {
        out.rest = false;
    }
    if out.raising.is_empty() && out.where_raises && !out.rest {
        out.only_hoist_where =
            h.body_only_hoist_where_raises(parents_top_first, ancestors, cte, safe_queries)?;
        out.exact_where = h.body_exact_bounded(top, parents_top_first, cte)?;
    }
    out.ok = true;
    Ok(out)
}

fn body_where_allows_col<H: CteBodyHost>(
    h: &mut H,
    cx: &ColReachParams,
    folded: PgPtr,
    hop: i32,
) -> Result<bool, H::Error> {
    if !h.contain_var_clause(folded)? {
        return Ok(false);
    }
    let tvars = h.pull_varnos(folded)?;
    let tvars_vec: Vec<u32> = tvars.iter().copied().collect();
    let bjt = h.query_info(cx.body).jointree;
    let bquals = if bjt.is_null() {
        PgPtr::default()
    } else {
        h.join_info(bjt).quals
    };
    for c in h.and_clauses(bquals)? {
        if h.body_expr_may_raise_stack(
            cx.parents_top_first,
            PgPtr::default(),
            cx.body,
            c,
            cx.safe_queries,
            false,
        )? {
            let cvars = h.pull_varnos(c)?;
            if !cvars.is_subset(&tvars)
                && !(hop == 0
                    && !cx.fn_rte.is_null()
                    && h.exists_same_srf(
                        cx.parents_top_first,
                        cx.body,
                        c,
                        cx.reader_varno,
                        cx.fn_rte,
                        cx.depth,
                        &tvars_vec,
                        cx.safe_queries,
                    )?)
            {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
fn expr_reaches_rel_walk<H: CteBodyHost>(
    h: &mut H,
    q: PgPtr,
    stack: &[PgPtr],
    expr: PgPtr,
    cx: &ColReachParams,
    in_body: bool,
    below_body: bool,
    hop: i32,
) -> Result<bool, H::Error> {
    if hop > 16 || expr.is_null() || !h.contain_var_clause(expr)? {
        return Ok(false);
    }
    let vars = h.pull_vars(expr)?;
    if vars.is_empty() {
        return Ok(false);
    }
    for vp in vars {
        let v = h.var_info(vp);
        if v.levelsup != 0
            || !col_reaches_rel_walk(
                h,
                q,
                stack,
                v.varno,
                v.varattno,
                cx,
                in_body,
                below_body,
                hop + 1,
            )?
        {
            return Ok(false);
        }
    }
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
fn union_col_reaches_rel<H: CteBodyHost>(
    h: &mut H,
    q: PgPtr,
    stack: &[PgPtr],
    n: PgPtr,
    attno: i16,
    cx: &ColReachParams,
    in_body: bool,
    below_body: bool,
    hop: i32,
) -> Result<bool, H::Error> {
    h.check_stack_and_int()?;
    let ji = h.join_info(n);
    if ji.kind == PG_NODE_RANGE_TBL_REF && ji.rti > 0 {
        return col_reaches_rel_walk(
            h,
            q,
            stack,
            ji.rti as u32,
            attno,
            cx,
            in_body,
            below_body,
            hop + 1,
        );
    }
    Ok(ji.kind == PG_NODE_SETOP
        && ji.jtype == 1
        && union_col_reaches_rel(h, q, stack, ji.a, attno, cx, in_body, below_body, hop)?
        && union_col_reaches_rel(h, q, stack, ji.b, attno, cx, in_body, below_body, hop)?)
}

#[allow(clippy::too_many_arguments)]
fn col_reaches_rel_walk<H: CteBodyHost>(
    h: &mut H,
    q: PgPtr,
    stack: &[PgPtr],
    varno: u32,
    attno: i16,
    cx: &ColReachParams,
    in_body: bool,
    below_body: bool,
    hop: i32,
) -> Result<bool, H::Error> {
    if hop > 16 || q.is_null() {
        return Ok(false);
    }
    let Some(rte) = rte_at(h, q, varno) else {
        return Ok(false);
    };
    let ri = h.rte_info(rte);
    if ri.kind == PG_RTE_RELATION {
        return Ok(!cx.require_body || in_body);
    }
    if attno <= 0 {
        return Ok(false);
    }
    if ri.kind == PG_RTE_JOIN {
        if cx.where_raises && (below_body || q == cx.body) {
            return Ok(false);
        }
        if (attno as usize) > h.list_len(ri.aux) {
            return Ok(false);
        }
        let expr = h.list_nth(ri.aux, (attno - 1) as usize);
        return expr_reaches_rel_walk(h, q, stack, expr, cx, in_body, below_body, hop + 1);
    }
    if (ri.flags & (PG_RTE_LATERAL | PG_RTE_SEC_QUALS)) != 0 {
        return Ok(false);
    }
    let mut src = PgPtr::default();
    let mut sub_stack = Vec::new();
    let mut entering_body = false;
    if ri.kind == PG_RTE_SUBQUERY && !ri.subquery.is_null() {
        src = ri.subquery;
        sub_stack.push(src);
        sub_stack.extend_from_slice(stack);
    } else if ri.kind == PG_RTE_CTE
        && (ri.flags & PG_RTE_SELF_REF) == 0
        && (ri.ctelevelsup as usize) < stack.len()
    {
        let lvl = ri.ctelevelsup as usize;
        let cte_owner = stack[lvl];
        if !cx.name.is_empty() && ri.ctename == cx.name && cte_owner == cx.owner {
            src = cx.body;
            entering_body = true;
        } else if let Some((cte, ci)) = find_cte_by_name(h, cte_owner, &ri.ctename)
            && !ci.recursive
            && h.node_kind(ci.ctequery) == PG_NODE_QUERY
            && h.cte_inlined(cte)?
        {
            src = ci.ctequery;
        }
        if !src.is_null() {
            sub_stack.push(src);
            sub_stack.extend_from_slice(&stack[lvl..]);
        }
    }
    let (sub_in, sub_below) = if entering_body {
        (true, false)
    } else {
        (in_body, below_body || q == cx.body)
    };
    if src.is_null() {
        return Ok(false);
    }
    let sqi = h.query_info(src);
    if (sqi.flags & PG_Q_SELECT) == 0 || (sqi.flags & (PG_Q_HAS_LIMIT | PG_Q_HAS_OFFSET)) != 0 {
        return Ok(false);
    }
    if !sqi.setops.is_null() {
        return Ok(!cx.where_raises
            && union_col_reaches_rel(
                h, src, &sub_stack, sqi.setops, attno, cx, sub_in, sub_below, hop,
            )?);
    }
    const BELOW_BAD: u32 = PG_Q_HAS_HAVING
        | PG_Q_HAS_AGGS
        | PG_Q_HAS_GROUP_CLAUSE
        | PG_Q_HAS_GSETS
        | PG_Q_HAS_WINDOW
        | PG_Q_HAS_DISTINCT;
    let jt_quals = if sqi.jointree.is_null() {
        PgPtr::default()
    } else {
        h.join_info(sqi.jointree).quals
    };
    if sub_below
        && cx.where_raises
        && (h.list_len(sqi.rtable) != 1
            || sqi.jointree.is_null()
            || !jt_quals.is_null()
            || (sqi.flags & BELOW_BAD) != 0)
    {
        return Ok(false);
    }
    let (found, resjunk, expr) = h.tle_by_resno(sqi.tlist, attno);
    if !found || resjunk {
        return Ok(false);
    }
    let Some(folded) = h.fold_spine_expr(expr)? else {
        return Ok(false);
    };
    if entering_body
        && cx.where_raises
        && !h.query_info(cx.body).jointree.is_null()
        && !body_where_allows_col(h, cx, folded, hop)?
    {
        return Ok(false);
    }
    expr_reaches_rel_walk(h, src, &sub_stack, folded, cx, sub_in, sub_below, hop)
}

/// Public entry for `sift_cte_col_reaches_rel_ex`.
pub fn run_col_reaches_rel<H: CteBodyHost>(
    h: &mut H,
    q: PgPtr,
    stack_list: PgPtr,
    varno: u32,
    attno: i16,
    cx: &ColReachParams,
    hop: i32,
) -> Result<bool, H::Error> {
    let stack = list_ptrs(h, stack_list);
    col_reaches_rel_walk(h, q, &stack, varno, attno, cx, q == cx.body, false, hop)
}

/// Public entry for `sift_cte_groups_raise`.
pub fn run_groups_raise<H: CteBodyHost>(
    h: &mut H,
    q: PgPtr,
    chk: PgPtr,
    no_quals: PgPtr,
    body: PgPtr,
    direct: u32,
    can_prove_quiet: bool,
) -> Result<bool, H::Error> {
    let (is_pg17, lists) = h.groups_raise_lists(chk, no_quals)?;
    if lists.is_empty() {
        return Ok(false);
    }
    let bqi = h.query_info(body);
    let qqi = h.query_info(q);
    let shape_ok = can_prove_quiet
        && !bqi.jointree.is_null()
        && !h.join_info(bqi.jointree).quals.is_null()
        && (bqi.flags & (PG_Q_HAS_SETOPS | PG_Q_HAS_GROUP_CLAUSE | PG_Q_HAS_GSETS | PG_Q_HAS_AGGS))
            == 0
        && !qqi.jointree.is_null()
        && {
            let fj = h.join_info(qqi.jointree);
            h.list_len(fj.a) == 1 && {
                let first = h.join_info(h.list_nth(fj.a, 0));
                first.kind == PG_NODE_RANGE_TBL_REF && first.rti == direct as i32
            }
        };
    for group_list in lists {
        if !shape_ok {
            return Ok(true);
        }
        for key in list_ptrs(h, group_list) {
            if !h.group_expr_quiet_after_body(q, key, body, direct)? {
                return Ok(true);
            }
        }
        if is_pg17 {
            h.strip_pg17_quiet_groups(chk, group_list)?;
        }
    }
    Ok(false)
}

fn eval_col_walk<H: CteBodyHost>(
    h: &mut H,
    n: PgPtr,
    rti: u32,
    col: i16,
    need_agg: bool,
) -> Result<bool, H::Error> {
    if n.is_null() {
        return Ok(false);
    }
    h.check_stack_and_int()?;
    let step = h.eval_col_step(n, need_agg, rti, col);
    match step.action {
        1 => Ok(true),
        2 => eval_col_walk(h, step.next, rti, col, need_agg),
        3 => {
            for item in list_ptrs(h, step.next) {
                if eval_col_walk(h, item, rti, col, need_agg)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        4 => eval_col_walk(h, step.next, rti, col, false),
        _ => Ok(false),
    }
}

fn reader_col_always_evaluated<H: CteBodyHost>(
    h: &mut H,
    q: PgPtr,
    rti: u32,
    col: i16,
    all: bool,
    used: PgPtr,
) -> Result<bool, H::Error> {
    if h.col_evaluated(q, rti, col, all, used)? {
        return Ok(true);
    }
    let qi = h.query_info(q);
    for sgc in list_ptrs(h, qi.gclause) {
        let se = h.sgc_expr(sgc, qi.tlist)?;
        if eval_col_walk(h, se, rti, col, false)? {
            return Ok(true);
        }
    }
    for te in list_ptrs(h, qi.tlist) {
        let (resno, _, sgref, expr) = h.tle_info(te);
        let kept = all || sgref != 0 || h.bms_member(used, i32::from(resno));
        if kept && eval_col_walk(h, expr, rti, col, true)? {
            return Ok(true);
        }
    }
    eval_col_walk(h, qi.having, rti, col, true)
}

/// Public entry for `sift_cte_grouped_bounds_ok`.
pub fn run_grouped_bounds_ok<H: CteBodyHost>(h: &mut H, q: PgPtr) -> Result<bool, H::Error> {
    let qi = h.query_info(q);
    if (qi.flags & (PG_Q_HAS_AGGS | PG_Q_HAS_GROUP_CLAUSE | PG_Q_HAS_GSETS)) == 0
        || (qi.flags
            & (PG_Q_HAS_WINDOW
                | PG_Q_HAS_SRFS
                | PG_Q_HAS_DISTINCT
                | PG_Q_HAS_SETOPS
                | PG_Q_HAS_ROWMARKS))
            != 0
    {
        return Ok(false);
    }
    let (lim_raw, off_raw) = h.query_limits(q);
    for (expr, min_val) in [(lim_raw, 1i64), (off_raw, 0i64)] {
        if expr.is_null() {
            continue;
        }
        if h.limit_raises(expr)? {
            return Ok(false);
        }
        let Some(folded) = h.fold_spine_expr(expr)? else {
            return Ok(false);
        };
        if folded.is_null() || h.node_kind(folded) != PG_NODE_CONST {
            return Ok(false);
        }
        let (is_null, is_int8, val) = h.const_int8_info(folded);
        if !is_null && (!is_int8 || val < min_val) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Public entry for `sift_cte_reader_covers_cols`.
#[allow(clippy::too_many_arguments)]
pub fn run_reader_covers_cols<H: CteBodyHost>(
    h: &mut H,
    q: PgPtr,
    rti: u32,
    all: bool,
    used: PgPtr,
    whole: bool,
    raising: PgPtr,
    folded: PgPtr,
) -> Result<Vec<i32>, H::Error> {
    let qi = h.query_info(q);
    let conds = h.reader_conds(q)?;
    let (sall, read) = h.cols_read(q, rti, all, used)?;
    if (qi.flags & (PG_Q_HAS_AGGS | PG_Q_HAS_GROUP_CLAUSE | PG_Q_HAS_GSETS)) == 0
        || (!whole && (qi.flags & (PG_Q_HAS_GROUP_CLAUSE | PG_Q_HAS_GSETS)) != 0)
        || (qi.flags & (PG_Q_HAS_SETOPS | PG_Q_HAS_ROWMARKS)) != 0
        || ((qi.flags & (PG_Q_HAS_LIMIT | PG_Q_HAS_OFFSET)) != 0 && !run_grouped_bounds_ok(h, q)?)
        || h.planner_replaces(qi.tlist)?
        || h.planner_replaces(qi.having)?
        || qi.jointree.is_null()
    {
        return Ok(Vec::new());
    }
    let fj = h.join_info(qi.jointree);
    if h.list_len(fj.a) != 1 {
        return Ok(Vec::new());
    }
    let first = h.join_info(h.list_nth(fj.a, 0));
    if first.kind != PG_NODE_RANGE_TBL_REF || first.rti != rti as i32 {
        return Ok(Vec::new());
    }
    let raising_cols = h.bms_members(raising);
    if !conds.is_null() {
        let folded_set: BTreeSet<u32> = h.bms_members(folded).into_iter().collect();
        let all_folded = raising_cols.iter().all(|c| folded_set.contains(c));
        if (qi.flags & PG_Q_HAS_GSETS) != 0
            || !all_folded
            || !h.conds_on_folded(conds, rti, folded)?
        {
            return Ok(Vec::new());
        }
    }
    let mut out = Vec::new();
    for col_u in raising_cols {
        let col = col_u as i32;
        let covered = if !conds.is_null() {
            sall || read.contains(&col)
        } else {
            reader_col_always_evaluated(h, q, rti, col as i16, all, used)?
        };
        if covered {
            out.push(col);
        }
    }
    Ok(out)
}

/// Public entry for `sift_cte_reader_takes_cols`.
pub fn run_reader_takes_cols<H: CteBodyHost>(
    h: &mut H,
    q: PgPtr,
    rti: u32,
    all: bool,
    used: PgPtr,
    raising: PgPtr,
) -> Result<Vec<i32>, H::Error> {
    let qi = h.query_info(q);
    let mut out = Vec::new();
    for col_u in h.bms_members(raising) {
        let col = col_u as i16;
        let mut taken = false;
        for sgc in list_ptrs(h, qi.gclause) {
            let se = h.sgc_expr(sgc, qi.tlist)?;
            if eval_col_walk(h, se, rti, col, false)? {
                taken = true;
                break;
            }
        }
        if !taken {
            for te in list_ptrs(h, qi.tlist) {
                let (resno, _, sgref, expr) = h.tle_info(te);
                let kept = all || sgref != 0 || h.bms_member(used, i32::from(resno));
                if kept && eval_col_walk(h, expr, rti, col, false)? {
                    taken = true;
                    break;
                }
            }
        }
        if taken {
            out.push(i32::from(col));
        }
    }
    Ok(out)
}
