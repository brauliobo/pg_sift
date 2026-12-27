//! Safe Rust driver for CTE projection pushdown analysis, filter-output pruning,
//! and materialized-CTE unused-output pruning (`src/agg/plan/cte_projection.c`).

use std::collections::BTreeSet;

pub use crate::cte::projection_prune::run_prepare_filters;
pub use crate::cte::projection_prune::run_prune_materialized_outputs;

use crate::pg_ast::{
    PG_JOIN_FULL, PG_JOIN_INNER, PG_JOIN_LEFT, PG_NODE_FROM_EXPR, PG_NODE_JOIN_EXPR, PG_NODE_QUERY,
    PG_NODE_RANGE_TBL_REF, PG_NODE_SETOP, PG_Q_HAS_AGGS, PG_Q_HAS_DISTINCT, PG_Q_HAS_GROUP_CLAUSE,
    PG_Q_HAS_GSETS, PG_Q_HAS_HAVING, PG_Q_HAS_LIMIT, PG_Q_HAS_OFFSET, PG_Q_HAS_SETOPS,
    PG_Q_HAS_SRFS, PG_Q_HAS_SUBLINKS, PG_Q_HAS_WINDOW, PG_RTE_CTE, PG_RTE_FUNCTION, PG_RTE_GROUP,
    PG_RTE_JOIN, PG_RTE_LATERAL, PG_RTE_OTHER, PG_RTE_RELATION, PG_RTE_SEC_QUALS, PG_RTE_SELF_REF,
    PG_RTE_SUBQUERY, PG_RTE_TABLESAMPLE, PG_RTE_VALUES, PgAstRead, PgPtr, find_cte_by_name,
    list_ptrs, rte_at,
};

/// `TargetEntry` metadata for pruning and projection checks.
#[derive(Copy, Clone, Debug, Default)]
pub struct ProjTleInfo {
    pub resno: i16,
    pub resjunk: bool,
    pub ressortgroupref: u32,
    pub is_const: bool,
    pub expr: PgPtr,
}

/// Join-equality clause metadata extracted by the host.
#[derive(Copy, Clone, Debug, Default)]
pub struct ProjJoinEqInfo {
    pub is_eq_op: bool,
    pub hashjoinable_builtin_vars: bool,
    pub arg0: PgPtr,
    pub arg1: PgPtr,
}

/// Items extracted from a PG expression node for `projection_walk`.
#[derive(Clone, Debug, Default)]
pub struct ProjExprWalkItems {
    pub vars: Vec<PgPtr>,
    pub coalesce_pairs: Vec<(PgPtr, PgPtr)>,
    pub subqueries: Vec<PgPtr>,
}

/// Direct `SubLink`s and `JoinExpr`s collected from one `Query` level.
#[derive(Clone, Debug, Default)]
pub struct QueryFilterItems {
    pub sublinks: Vec<(bool, PgPtr, PgPtr)>,
    pub joins: Vec<PgPtr>,
}

/// Host callbacks required by `cte_projection_driver`.
pub trait CteProjectionHost: PgAstRead {
    fn tle_info(&self, te: PgPtr) -> ProjTleInfo;
    fn tle_expr_by_resno(&self, tlist: PgPtr, resno: i16) -> (bool, PgPtr);
    fn rte_extra_exprs(&self, rte: PgPtr) -> (PgPtr, PgPtr, PgPtr, PgPtr, bool);
    fn setop_is_union(&self, setop: PgPtr) -> bool;
    fn expr_has_sublink(&mut self, n: PgPtr) -> Result<bool, Self::Error>;
    fn var_nulling_has(&self, var: PgPtr, rti: u32) -> bool;
    fn relids_in_jointree(&mut self, n: PgPtr) -> Result<BTreeSet<u32>, Self::Error>;
    fn and_clauses(&mut self, quals: PgPtr) -> Result<Vec<PgPtr>, Self::Error>;
    fn join_eq_info(&mut self, clause: PgPtr) -> Result<ProjJoinEqInfo, Self::Error>;
    fn left_column_nonconstant(
        &mut self,
        q: PgPtr,
        stack: &[PgPtr],
        var: PgPtr,
    ) -> Result<bool, Self::Error>;
    fn projection_source(
        &mut self,
        q: PgPtr,
        stack: &[PgPtr],
        rti: u32,
        cross: bool,
    ) -> Result<bool, Self::Error>;
    fn right_grouped_barrier(
        &mut self,
        q: PgPtr,
        stack: &[PgPtr],
        node: PgPtr,
    ) -> Result<bool, Self::Error>;
    fn collect_proj_expr_items(
        &mut self,
        expr: PgPtr,
        want_coalesce: bool,
    ) -> Result<ProjExprWalkItems, Self::Error>;
    fn collect_query_proj_exprs(&mut self, q: PgPtr) -> Result<Vec<PgPtr>, Self::Error>;
    fn cols_read(&mut self, q: PgPtr, rti: u32) -> Result<(bool, BTreeSet<i16>), Self::Error>;
    fn expr_prunable_subq(&mut self, expr: PgPtr) -> Result<bool, Self::Error>;
    fn expr_prunable_mat_cte(&mut self, expr: PgPtr) -> Result<bool, Self::Error>;
    fn replace_te_with_null(&mut self, te: PgPtr) -> Result<(), Self::Error>;
    fn has_agg_or_window(&mut self, q: PgPtr) -> Result<bool, Self::Error>;
    fn collect_query_sublinks_and_joins(
        &mut self,
        q: PgPtr,
    ) -> Result<QueryFilterItems, Self::Error>;
    fn query_reads_rls(&mut self, root: PgPtr) -> Result<bool, Self::Error>;
}

struct ProjWalk {
    top: PgPtr,
    owner: PgPtr,
    cte: PgPtr,
    cte_name: String,
    cte_query: PgPtr,
    leaf_rti: u32,
    column: i16,
    predicate: bool,
    nulling_join: bool,
    lrels: BTreeSet<u32>,
    rrels: BTreeSet<u32>,
}

pub(crate) fn ancestor(scope: &[PgPtr], levels: u32) -> Option<usize> {
    let lv = levels as usize;
    (lv < scope.len()).then(|| scope.len() - 1 - lv)
}

fn rev_stack(scope: &[PgPtr]) -> Vec<PgPtr> {
    scope.iter().rev().copied().collect()
}

fn setop_column<H: CteProjectionHost>(
    h: &mut H,
    n: PgPtr,
    col: i16,
    scope: &[PgPtr],
    w: &ProjWalk,
    spine: Option<&BTreeSet<u32>>,
) -> Result<bool, H::Error> {
    h.check_stack_and_int()?;
    let ji = h.join_info(n);
    if ji.kind == PG_NODE_RANGE_TBL_REF {
        let cur_q = *scope.last().unwrap_or(&PgPtr::default());
        let Some(rte) = rte_at(h, cur_q, ji.rti as u32) else {
            return Ok(false);
        };
        return projection_column(h, rte, col, scope, w, spine);
    }
    Ok(
        setop_column(h, ji.a, col, scope, w, spine)?
            || setop_column(h, ji.b, col, scope, w, spine)?,
    )
}

fn projection_column<H: CteProjectionHost>(
    h: &mut H,
    rte: PgPtr,
    col: i16,
    scope: &[PgPtr],
    w: &ProjWalk,
    spine: Option<&BTreeSet<u32>>,
) -> Result<bool, H::Error> {
    let ri = h.rte_info(rte);
    let mut sub = PgPtr::default();
    let mut aliases = PgPtr::default();
    let mut target_scope_len = scope.len();

    match ri.kind {
        PG_RTE_CTE => {
            if (ri.flags & PG_RTE_SELF_REF) != 0 {
                return Ok(w.leaf_rti != 0);
            }
            let Some(idx) = ancestor(scope, ri.ctelevelsup) else {
                return Ok(w.leaf_rti != 0);
            };
            target_scope_len = idx + 1;
            let owner_q = scope[idx];
            if !w.cte.is_null() && owner_q == w.owner && ri.ctename == w.cte_name {
                return Ok(col == 0 || col == w.column);
            }
            if let Some((_, ci)) = find_cte_by_name(h, owner_q, &ri.ctename)
                && !ci.recursive
                && h.node_kind(ci.ctequery) == PG_NODE_QUERY
            {
                sub = ci.ctequery;
            }
        }
        PG_RTE_SUBQUERY => sub = ri.subquery,
        PG_RTE_JOIN => aliases = ri.aux,
        PG_RTE_GROUP => aliases = h.rte_extra_exprs(rte).3,
        PG_RTE_RELATION | PG_RTE_FUNCTION | PG_RTE_VALUES => return Ok(false),
        PG_RTE_OTHER => {
            let is_leaf_other = h.rte_extra_exprs(rte).4;
            return Ok(if is_leaf_other {
                false
            } else {
                w.leaf_rti != 0
            });
        }
        _ => return Ok(w.leaf_rti != 0),
    }

    if !aliases.is_null() {
        let len = h.list_len(aliases);
        if (col as usize) > len {
            return Ok(w.leaf_rti != 0);
        }
        if col == 0 {
            for item in list_ptrs(h, aliases) {
                if projection_expr(h, item, scope, w, spine)? {
                    return Ok(true);
                }
            }
            return Ok(false);
        }
        return projection_expr(h, h.list_nth(aliases, (col - 1) as usize), scope, w, spine);
    }
    if sub.is_null() {
        return Ok(w.leaf_rti != 0);
    }
    let mut child_scope = scope[..target_scope_len].to_vec();
    child_scope.push(sub);
    let sqi = h.query_info(sub);
    if !sqi.setops.is_null() {
        return setop_column(h, sqi.setops, col, &child_scope, w, None);
    }
    if col == 0 {
        for te in list_ptrs(h, sqi.tlist) {
            let ti = h.tle_info(te);
            if !ti.resjunk && projection_expr(h, ti.expr, &child_scope, w, None)? {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    let (found, expr) = h.tle_expr_by_resno(sqi.tlist, col);
    if !found {
        return Ok(w.leaf_rti != 0);
    }
    projection_expr(h, expr, &child_scope, w, None)
}

fn var_nulled_by_join<H: CteProjectionHost>(
    h: &H,
    vp: PgPtr,
    scope: &[PgPtr],
    w: &ProjWalk,
) -> bool {
    let v = h.var_info(vp);
    ancestor(scope, v.levelsup)
        .is_some_and(|idx| scope[idx] == w.owner && h.var_nulling_has(vp, w.leaf_rti))
}

fn projection_var<H: CteProjectionHost>(
    h: &mut H,
    vp: PgPtr,
    scope: &[PgPtr],
    w: &ProjWalk,
    spine: Option<&BTreeSet<u32>>,
) -> Result<bool, H::Error> {
    if !w.predicate {
        return Ok(false);
    }
    if w.nulling_join && var_nulled_by_join(h, vp, scope, w) {
        return Ok(true);
    }
    let v = h.var_info(vp);
    if v.varattno < 0 {
        return Ok(false);
    }
    let Some(idx) = ancestor(scope, v.levelsup) else {
        return Ok(w.leaf_rti != 0);
    };
    if !w.nulling_join && scope[idx] == w.owner && v.varno == w.leaf_rti {
        return Ok(v.varattno == 0 || v.varattno == w.column);
    }
    let Some(rte) = rte_at(h, scope[idx], v.varno) else {
        return Ok(false);
    };
    projection_column(h, rte, v.varattno, &scope[..=idx], w, spine)
}

fn projection_expr<H: CteProjectionHost>(
    h: &mut H,
    expr: PgPtr,
    scope: &[PgPtr],
    w: &ProjWalk,
    spine: Option<&BTreeSet<u32>>,
) -> Result<bool, H::Error> {
    if expr.is_null() {
        return Ok(false);
    }
    h.check_stack_and_int()?;
    let items = h.collect_proj_expr_items(expr, w.nulling_join)?;
    if w.predicate {
        for vp in items.vars {
            if projection_var(h, vp, scope, w, spine)? {
                return Ok(true);
            }
        }
        if w.nulling_join {
            for (a, b) in items.coalesce_pairs {
                let va = h.var_info(a);
                let vb = h.var_info(b);
                let intact = var_nulled_by_join(h, a, scope, w)
                    && var_nulled_by_join(h, b, scope, w)
                    && ((w.lrels.contains(&va.varno) && w.rrels.contains(&vb.varno))
                        || (w.lrels.contains(&vb.varno) && w.rrels.contains(&va.varno)));
                if !intact
                    && (projection_var(h, a, scope, w, spine)?
                        || projection_var(h, b, scope, w, spine)?)
                {
                    return Ok(true);
                }
            }
        }
    }
    for sub in items.subqueries {
        if projection_query(h, sub, scope, w)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn predicate_expr<H: CteProjectionHost>(
    h: &mut H,
    expr: PgPtr,
    scope: &[PgPtr],
    w: &ProjWalk,
    spine: Option<&BTreeSet<u32>>,
) -> Result<bool, H::Error> {
    let pw = ProjWalk {
        predicate: true,
        cte_name: w.cte_name.clone(),
        lrels: w.lrels.clone(),
        rrels: w.rrels.clone(),
        ..*w
    };
    projection_expr(h, expr, scope, &pw, spine)
}

fn full_join_may_reduce<H: CteProjectionHost>(
    h: &mut H,
    ji_a: PgPtr,
    ji_b: PgPtr,
    j_rti: u32,
    scope: &[PgPtr],
    w: &ProjWalk,
) -> Result<bool, H::Error> {
    let lrels = h.relids_in_jointree(ji_a)?;
    let rrels = h.relids_in_jointree(ji_b)?;
    let cur_q = *scope.last().unwrap_or(&PgPtr::default());
    let filter = ProjWalk {
        top: w.top,
        owner: cur_q,
        cte: PgPtr::default(),
        cte_name: String::new(),
        cte_query: PgPtr::default(),
        leaf_rti: j_rti,
        column: 0,
        predicate: false,
        nulling_join: true,
        lrels,
        rrels,
    };
    projection_query(h, w.top, &[], &filter)
}

fn spine_column_filtered<H: CteProjectionHost>(
    h: &mut H,
    scope: &[PgPtr],
    w: &ProjWalk,
    left_var: PgPtr,
) -> Result<bool, H::Error> {
    let v = h.var_info(left_var);
    let cur_q = *scope.last().unwrap_or(&PgPtr::default());
    let filter = ProjWalk {
        top: w.top,
        owner: cur_q,
        cte: PgPtr::default(),
        cte_name: String::new(),
        cte_query: PgPtr::default(),
        leaf_rti: v.varno,
        column: v.varattno,
        predicate: false,
        nulling_join: false,
        lrels: BTreeSet::new(),
        rrels: BTreeSet::new(),
    };
    projection_query(h, w.top, &[], &filter)
}

fn join_quals_read_column<H: CteProjectionHost>(
    h: &mut H,
    jnode: PgPtr,
    scope: &[PgPtr],
    w: &ProjWalk,
    spine: Option<&BTreeSet<u32>>,
) -> Result<bool, H::Error> {
    let ji = h.join_info(jnode);
    let cur_q = *scope.last().unwrap_or(&PgPtr::default());
    if w.leaf_rti != 0 {
        if cur_q == w.owner && (!w.nulling_join || ji.rti == w.leaf_rti as i32) {
            return Ok(false);
        }
        if !w.nulling_join && ji.jtype == PG_JOIN_FULL {
            return Ok(predicate_expr(h, ji.quals, scope, w, spine)?
                && full_join_may_reduce(h, ji.a, ji.b, ji.rti as u32, scope, w)?);
        }
    }
    let Some(sp) = spine else {
        return predicate_expr(h, ji.quals, scope, w, spine);
    };
    if w.nulling_join || ji.jtype != PG_JOIN_LEFT {
        return predicate_expr(h, ji.quals, scope, w, spine);
    }
    for c in h.and_clauses(ji.quals)? {
        if !predicate_expr(h, c, scope, w, Some(sp))? {
            continue;
        }
        let eq = h.join_eq_info(c)?;
        if !eq.is_eq_op {
            return Ok(true);
        }
        let v0 = h.var_info(eq.arg0);
        let left = if sp.contains(&v0.varno) {
            eq.arg0
        } else {
            eq.arg1
        };
        let stack = rev_stack(scope);
        let nonconst = h.left_column_nonconstant(cur_q, &stack, left)?;
        if !nonconst || (scope.len() > 1 && spine_column_filtered(h, scope, w, left)?) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn projection_jointree<H: CteProjectionHost>(
    h: &mut H,
    node: PgPtr,
    scope: &[PgPtr],
    w: &ProjWalk,
    spine: Option<&BTreeSet<u32>>,
) -> Result<bool, H::Error> {
    if node.is_null() {
        return Ok(false);
    }
    h.check_stack_and_int()?;
    let ji = h.join_info(node);
    if ji.kind == PG_NODE_FROM_EXPR {
        if predicate_expr(h, ji.quals, scope, w, spine)? {
            return Ok(true);
        }
        for item in list_ptrs(h, ji.a) {
            if projection_jointree(h, item, scope, w, spine)? {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    if ji.kind == PG_NODE_JOIN_EXPR {
        return Ok(join_quals_read_column(h, node, scope, w, spine)?
            || projection_jointree(h, ji.a, scope, w, spine)?
            || projection_jointree(h, ji.b, scope, w, spine)?);
    }
    Ok(false)
}

fn projection_sources<H: CteProjectionHost>(
    h: &mut H,
    q: PgPtr,
    stack: &[PgPtr],
    n: PgPtr,
    cross: bool,
    sources: &mut BTreeSet<u32>,
) -> Result<bool, H::Error> {
    h.check_stack_and_int()?;
    let ji = h.join_info(n);
    if ji.kind == PG_NODE_RANGE_TBL_REF && ji.rti > 0 {
        let rti = ji.rti as u32;
        if !h.projection_source(q, stack, rti, cross)? {
            return Ok(false);
        }
        sources.insert(rti);
        return Ok(true);
    }
    if ji.kind != PG_NODE_JOIN_EXPR {
        return Ok(false);
    }
    if ji.jtype == PG_JOIN_INNER && ji.quals.is_null() {
        return Ok(projection_sources(h, q, stack, ji.a, true, sources)?
            && projection_sources(h, q, stack, ji.b, true, sources)?);
    }
    let rarg_j = h.join_info(ji.b);
    let rarg_nonlat_ref = rarg_j.kind == PG_NODE_RANGE_TBL_REF
        && rarg_j.rti > 0
        && rte_at(h, q, rarg_j.rti as u32)
            .is_some_and(|rte| (h.rte_info(rte).flags & PG_RTE_LATERAL) == 0);
    if cross
        || ji.jtype != PG_JOIN_LEFT
        || (!h.right_grouped_barrier(q, stack, ji.b)? && !rarg_nonlat_ref)
        || !projection_sources(h, q, stack, ji.a, cross, sources)?
    {
        return Ok(false);
    }
    if rarg_j.kind != PG_NODE_RANGE_TBL_REF || rarg_j.rti <= 0 {
        return Ok(false);
    }
    let r = rarg_j.rti as u32;
    for c in h.and_clauses(ji.quals)? {
        let eq = h.join_eq_info(c)?;
        if !eq.hashjoinable_builtin_vars {
            return Ok(false);
        }
        let a = h.var_info(eq.arg0);
        let b = h.var_info(eq.arg1);
        let ok = a.levelsup == 0
            && b.levelsup == 0
            && a.varattno > 0
            && b.varattno > 0
            && ((b.varno == r && sources.contains(&a.varno))
                || (a.varno == r && sources.contains(&b.varno)));
        if !ok {
            return Ok(false);
        }
    }
    Ok(true)
}

fn projection_spine<H: CteProjectionHost>(
    h: &mut H,
    scope: &[PgPtr],
) -> Result<Option<BTreeSet<u32>>, H::Error> {
    let q = *scope.last().unwrap_or(&PgPtr::default());
    let qi = h.query_info(q);
    if qi.jointree.is_null() || !qi.having.is_null() {
        return Ok(None);
    }
    let fj = h.join_info(qi.jointree);
    if !fj.quals.is_null() || h.list_len(fj.a) != 1 {
        return Ok(None);
    }
    let first = h.list_nth(fj.a, 0);
    if h.node_kind(first) != PG_NODE_JOIN_EXPR {
        return Ok(None);
    }
    let stack = rev_stack(scope);
    let mut sources = BTreeSet::new();
    if projection_sources(h, q, &stack, first, false, &mut sources)? {
        Ok(Some(sources))
    } else {
        Ok(None)
    }
}

fn projection_query<H: CteProjectionHost>(
    h: &mut H,
    q: PgPtr,
    parent_scope: &[PgPtr],
    w: &ProjWalk,
) -> Result<bool, H::Error> {
    if q.is_null() || (!w.cte.is_null() && q == w.cte_query) {
        return Ok(false);
    }
    h.check_stack_and_int()?;
    let mut scope = parent_scope.to_vec();
    scope.push(q);
    let spine = if !w.cte.is_null() {
        projection_spine(h, &scope)?
    } else {
        None
    };
    let qi = h.query_info(q);
    if predicate_expr(h, qi.having, &scope, w, spine.as_ref())? {
        return Ok(true);
    }
    for rte in list_ptrs(h, qi.rtable) {
        let ri = h.rte_info(rte);
        if (ri.flags & (PG_RTE_SEC_QUALS | PG_RTE_TABLESAMPLE)) != 0 {
            return Ok(true);
        }
        let is_lat = (ri.flags & PG_RTE_LATERAL) != 0;
        if ri.kind == PG_RTE_SUBQUERY {
            let hit = if is_lat {
                let pw = ProjWalk {
                    predicate: true,
                    cte_name: w.cte_name.clone(),
                    lrels: w.lrels.clone(),
                    rrels: w.rrels.clone(),
                    ..*w
                };
                projection_query(h, ri.subquery, &scope, &pw)?
            } else {
                projection_query(h, ri.subquery, &scope, w)?
            };
            if hit {
                return Ok(true);
            }
            continue;
        }
        let (funcs, vals, tblfn, _, _) = h.rte_extra_exprs(rte);
        for ex in [funcs, vals, tblfn] {
            if ex.is_null() {
                continue;
            }
            let hit = if is_lat {
                predicate_expr(h, ex, &scope, w, spine.as_ref())?
            } else {
                projection_expr(h, ex, &scope, w, spine.as_ref())?
            };
            if hit {
                return Ok(true);
            }
        }
    }
    if projection_jointree(h, qi.jointree, &scope, w, spine.as_ref())? {
        return Ok(true);
    }
    if w.leaf_rti != 0
        && !qi.setops.is_null()
        && h.node_kind(qi.setops) == PG_NODE_SETOP
        && !h.setop_is_union(qi.setops)
    {
        let pw = ProjWalk {
            predicate: true,
            cte_name: w.cte_name.clone(),
            lrels: w.lrels.clone(),
            rrels: w.rrels.clone(),
            ..*w
        };
        if setop_column(h, qi.setops, 0, &scope, &pw, spine.as_ref())? {
            return Ok(true);
        }
    }
    for cte in list_ptrs(h, qi.ctes) {
        let cq = h.cte_info(cte).ctequery;
        if h.node_kind(cq) == PG_NODE_QUERY && projection_query(h, cq, &scope, w)? {
            return Ok(true);
        }
    }
    for ex in h.collect_query_proj_exprs(q)? {
        if projection_expr(h, ex, &scope, w, spine.as_ref())? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn inner_join_tree<H: CteProjectionHost>(h: &mut H, n: PgPtr) -> Result<bool, H::Error> {
    h.check_stack_and_int()?;
    let ji = h.join_info(n);
    if ji.kind == PG_NODE_RANGE_TBL_REF {
        return Ok(true);
    }
    if ji.kind != PG_NODE_JOIN_EXPR {
        return Ok(false);
    }
    Ok(ji.jtype == PG_JOIN_INNER && inner_join_tree(h, ji.a)? && inner_join_tree(h, ji.b)?)
}

/// Public entry for `sift_cte_projects_after_join`.
pub fn run_projects_after_join<H: CteProjectionHost>(
    h: &mut H,
    top: PgPtr,
    owner: PgPtr,
    cte: PgPtr,
    column: i16,
) -> Result<bool, H::Error> {
    let ci = h.cte_info(cte);
    let body = ci.ctequery;
    let bqi = h.query_info(body);
    const BAD: u32 = PG_Q_HAS_AGGS
        | PG_Q_HAS_SRFS
        | PG_Q_HAS_WINDOW
        | PG_Q_HAS_GROUP_CLAUSE
        | PG_Q_HAS_GSETS
        | PG_Q_HAS_HAVING
        | PG_Q_HAS_SETOPS
        | PG_Q_HAS_DISTINCT
        | PG_Q_HAS_LIMIT
        | PG_Q_HAS_OFFSET;
    if (bqi.flags & BAD) != 0 || bqi.jointree.is_null() {
        return Ok(false);
    }
    let fj = h.join_info(bqi.jointree);
    if h.list_len(fj.a) != 1
        || ((bqi.flags & PG_Q_HAS_SUBLINKS) != 0 && h.expr_has_sublink(bqi.jointree)?)
        || !inner_join_tree(h, h.list_nth(fj.a, 0))?
    {
        return Ok(false);
    }
    let w = ProjWalk {
        top,
        owner,
        cte,
        cte_name: ci.name,
        cte_query: body,
        leaf_rti: 0,
        column,
        predicate: false,
        nulling_join: false,
        lrels: BTreeSet::new(),
        rrels: BTreeSet::new(),
    };
    Ok(!projection_query(h, top, &[], &w)?)
}
