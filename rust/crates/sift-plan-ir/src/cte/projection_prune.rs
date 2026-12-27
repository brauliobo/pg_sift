//! Filter-projection and materialized-CTE unused-output pruning
//! split from `cte_projection_driver` (`src/agg/plan/cte_projection.c`).

use std::collections::{BTreeSet, HashSet};

use crate::cte::projection_driver::CteProjectionHost;
use crate::cte::projection_driver::ancestor;
use crate::pg_ast::{
    PG_CTE_MAT_ALWAYS, PG_CTE_MAT_NEVER, PG_JOIN_INNER, PG_NODE_QUERY, PG_NODE_RANGE_TBL_REF,
    PG_Q_HAS_DISTINCT, PG_Q_HAS_DISTINCT_ON, PG_Q_HAS_LIMIT, PG_Q_HAS_MOD_CTE, PG_Q_HAS_ROW_SEC,
    PG_Q_HAS_ROWMARKS, PG_Q_HAS_SETOPS, PG_Q_HAS_SRFS, PG_Q_HAS_SUBLINKS, PG_Q_SELECT, PG_RTE_CTE,
    PG_RTE_SEC_BARRIER, PG_RTE_SEC_QUALS, PG_RTE_SELF_REF, PG_RTE_SUBQUERY, PgPtr,
    find_cte_by_name, list_ptrs, rte_at,
};

fn prune_unused_subquery_outputs<H: CteProjectionHost>(
    h: &mut H,
    q: PgPtr,
) -> Result<(), H::Error> {
    h.check_stack_and_int()?;
    let qi = h.query_info(q);
    if !qi.setops.is_null() {
        return Ok(());
    }
    for (idx, rte) in list_ptrs(h, qi.rtable).into_iter().enumerate() {
        let rti = (idx + 1) as u32;
        let ri = h.rte_info(rte);
        if ri.kind != PG_RTE_SUBQUERY || (ri.flags & PG_RTE_SEC_BARRIER) != 0 {
            continue;
        }
        let sub = ri.subquery;
        let sqi = h.query_info(sub);
        if !sqi.setops.is_null()
            || ((sqi.flags & PG_Q_HAS_DISTINCT) != 0 && (sqi.flags & PG_Q_HAS_DISTINCT_ON) == 0)
        {
            continue;
        }
        let (all, read) = h.cols_read(q, rti)?;
        if !all {
            for te in list_ptrs(h, sqi.tlist) {
                let ti = h.tle_info(te);
                let kept = ti.ressortgroupref != 0 || read.contains(&ti.resno);
                if !ti.resjunk && !kept && !ti.is_const && h.expr_prunable_subq(ti.expr)? {
                    h.replace_te_with_null(te)?;
                }
            }
        }
        prune_unused_subquery_outputs(h, sub)?;
    }
    Ok(())
}

fn materialized_filter<H: CteProjectionHost>(
    h: &mut H,
    scope: &[PgPtr],
    rte: PgPtr,
) -> Result<Option<PgPtr>, H::Error> {
    let ri = h.rte_info(rte);
    if ri.kind != PG_RTE_CTE || (ri.flags & PG_RTE_SELF_REF) != 0 {
        return Ok(None);
    }
    let Some(idx) = ancestor(scope, ri.ctelevelsup) else {
        return Ok(None);
    };
    if let Some((cte, ci)) = find_cte_by_name(h, scope[idx], &ri.ctename)
        && ci.mat == PG_CTE_MAT_ALWAYS
        && !ci.recursive
        && h.has_agg_or_window(ci.ctequery)?
    {
        return Ok(Some(cte));
    }
    Ok(None)
}

fn keep_materialized_filter<H: CteProjectionHost>(
    h: &mut H,
    cte: PgPtr,
    prune_outputs: bool,
    seen: &mut HashSet<PgPtr>,
    out: &mut Vec<PgPtr>,
) -> Result<(), H::Error> {
    if seen.insert(cte) {
        if prune_outputs {
            let cq = h.cte_info(cte).ctequery;
            prune_unused_subquery_outputs(h, cq)?;
        }
        out.push(cte);
    }
    Ok(())
}

fn filter_projection_query<H: CteProjectionHost>(
    h: &mut H,
    q: PgPtr,
    scope: &mut Vec<PgPtr>,
    prune_outputs: bool,
    seen: &mut HashSet<PgPtr>,
    out: &mut Vec<PgPtr>,
) -> Result<(), H::Error> {
    if q.is_null() || h.node_kind(q) != PG_NODE_QUERY {
        return Ok(());
    }
    h.check_stack_and_int()?;
    scope.push(q);
    let items = h.collect_query_sublinks_and_joins(q)?;
    let (sublinks, joins) = (items.sublinks, items.joins);
    for (is_any, sub, _) in &sublinks {
        if *is_any && h.node_kind(*sub) == PG_NODE_QUERY {
            scope.push(*sub);
            let sqi = h.query_info(*sub);
            let mut mat_cte = None;
            if !sqi.jointree.is_null() {
                let fj = h.join_info(sqi.jointree);
                if h.list_len(fj.a) == 1 {
                    let first = h.join_info(h.list_nth(fj.a, 0));
                    if first.kind == PG_NODE_RANGE_TBL_REF
                        && first.rti > 0
                        && let Some(rte) = rte_at(h, *sub, first.rti as u32)
                    {
                        mat_cte = materialized_filter(h, scope, rte)?;
                    }
                }
            }
            scope.pop();
            if let Some(cte) = mat_cte {
                keep_materialized_filter(h, cte, prune_outputs, seen, out)?;
            } else if prune_outputs && h.has_agg_or_window(*sub)? {
                prune_unused_subquery_outputs(h, *sub)?;
            }
        }
    }
    for jnode in joins {
        let ji = h.join_info(jnode);
        if ji.jtype == PG_JOIN_INNER && !ji.quals.is_null() {
            for side in [ji.a, ji.b] {
                let sj = h.join_info(side);
                if sj.kind == PG_NODE_RANGE_TBL_REF
                    && sj.rti > 0
                    && let Some(rte) = rte_at(h, q, sj.rti as u32)
                    && let Some(cte) = materialized_filter(h, scope, rte)?
                    && (h.query_info(h.cte_info(cte).ctequery).flags & PG_Q_HAS_LIMIT) != 0
                {
                    keep_materialized_filter(h, cte, prune_outputs, seen, out)?;
                }
            }
        }
    }
    let qi = h.query_info(q);
    for rte in list_ptrs(h, qi.rtable) {
        let ri = h.rte_info(rte);
        if ri.kind == PG_RTE_SUBQUERY {
            filter_projection_query(h, ri.subquery, scope, prune_outputs, seen, out)?;
        }
    }
    for cte in list_ptrs(h, qi.ctes) {
        filter_projection_query(h, h.cte_info(cte).ctequery, scope, prune_outputs, seen, out)?;
    }
    for (_, sub, _) in sublinks {
        filter_projection_query(h, sub, scope, prune_outputs, seen, out)?;
    }
    scope.pop();
    Ok(())
}

/// Public entry for `sift_cte_prepare_filters`.
pub fn run_prepare_filters<H: CteProjectionHost>(
    h: &mut H,
    q: PgPtr,
    prune_outputs: bool,
) -> Result<Vec<PgPtr>, H::Error> {
    let mut scope = Vec::new();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    filter_projection_query(h, q, &mut scope, prune_outputs, &mut seen, &mut out)?;
    Ok(out)
}

struct MatReadersState<'a> {
    owner: PgPtr,
    cte: PgPtr,
    cte_name: &'a str,
    read: BTreeSet<i16>,
    readers: i32,
    all: bool,
}

fn mat_cte_readers_walk<H: CteProjectionHost>(
    h: &mut H,
    q: PgPtr,
    scope: &mut Vec<PgPtr>,
    w: &mut MatReadersState<'_>,
) -> Result<bool, H::Error> {
    if q.is_null() || w.all || h.node_kind(q) != PG_NODE_QUERY {
        return Ok(w.all);
    }
    h.check_stack_and_int()?;
    scope.push(q);
    let qi = h.query_info(q);
    for (idx, rte) in list_ptrs(h, qi.rtable).into_iter().enumerate() {
        let rti = (idx + 1) as u32;
        let ri = h.rte_info(rte);
        if ri.kind != PG_RTE_CTE || (ri.flags & PG_RTE_SELF_REF) != 0 {
            continue;
        }
        let Some(tidx) = ancestor(scope, ri.ctelevelsup) else {
            continue;
        };
        if scope[tidx] != w.owner || ri.ctename != w.cte_name {
            continue;
        }
        w.readers += 1;
        let (r_all, cols) = h.cols_read(q, rti)?;
        w.all |= r_all;
        w.read.extend(cols);
        if w.all {
            scope.pop();
            return Ok(true);
        }
    }
    let has_sub = (qi.flags & PG_Q_HAS_SUBLINKS) != 0;
    let mut seen_self = has_sub || q != w.owner;
    for cte in list_ptrs(h, qi.ctes) {
        if !seen_self {
            seen_self = cte == w.cte;
            continue;
        }
        if mat_cte_readers_walk(h, h.cte_info(cte).ctequery, scope, w)? {
            break;
        }
    }
    if !w.all {
        for rte in list_ptrs(h, qi.rtable) {
            let ri = h.rte_info(rte);
            if ri.kind == PG_RTE_SUBQUERY && mat_cte_readers_walk(h, ri.subquery, scope, w)? {
                break;
            }
        }
    }
    if !w.all && has_sub {
        for sub in h.collect_sublink_queries(q)? {
            if mat_cte_readers_walk(h, sub, scope, w)? {
                break;
            }
        }
    }
    scope.pop();
    Ok(w.all)
}

fn mat_cte_body_prunable<H: CteProjectionHost>(h: &H, body: PgPtr) -> bool {
    let qi = h.query_info(body);
    const BAD: u32 = PG_Q_HAS_SETOPS
        | PG_Q_HAS_DISTINCT
        | PG_Q_HAS_ROWMARKS
        | PG_Q_HAS_SRFS
        | PG_Q_HAS_MOD_CTE
        | PG_Q_HAS_ROW_SEC;
    if (qi.flags & PG_Q_SELECT) == 0 || (qi.flags & BAD) != 0 {
        return false;
    }
    for rte in list_ptrs(h, qi.rtable) {
        if (h.rte_info(rte).flags & (PG_RTE_SEC_BARRIER | PG_RTE_SEC_QUALS)) != 0 {
            return false;
        }
    }
    true
}

fn prune_mat_ctes_query<H: CteProjectionHost>(
    h: &mut H,
    owner: PgPtr,
    root: PgPtr,
    rls_state: &mut i32,
    pruned: &mut bool,
) -> Result<bool, H::Error> {
    if owner.is_null() || *rls_state < 0 || h.node_kind(owner) != PG_NODE_QUERY {
        return Ok(*rls_state < 0);
    }
    h.check_stack_and_int()?;
    let qi = h.query_info(owner);
    for cte in list_ptrs(h, qi.ctes) {
        let ci = h.cte_info(cte);
        if ci.recursive
            || h.node_kind(ci.ctequery) != PG_NODE_QUERY
            || ci.mat == PG_CTE_MAT_NEVER
            || (ci.mat != PG_CTE_MAT_ALWAYS && ci.refcount <= 1)
        {
            continue;
        }
        let body = ci.ctequery;
        if !mat_cte_body_prunable(h, body) {
            continue;
        }
        let tlist = list_ptrs(h, h.query_info(body).tlist);
        let has_cand = tlist.iter().any(|&te| {
            let ti = h.tle_info(te);
            !ti.resjunk && ti.ressortgroupref == 0 && !ti.is_const
        });
        if !has_cand {
            continue;
        }
        let mut rw = MatReadersState {
            owner,
            cte,
            cte_name: &ci.name,
            read: BTreeSet::new(),
            readers: 0,
            all: false,
        };
        let mut scope = Vec::new();
        mat_cte_readers_walk(h, owner, &mut scope, &mut rw)?;
        if rw.readers > 0 && !rw.all {
            for te in tlist {
                let ti = h.tle_info(te);
                if ti.resjunk
                    || ti.ressortgroupref != 0
                    || rw.read.contains(&ti.resno)
                    || ti.is_const
                    || !h.expr_prunable_mat_cte(ti.expr)?
                {
                    continue;
                }
                if *rls_state == 0 {
                    *rls_state = if h.query_reads_rls(root)? { -1 } else { 1 };
                }
                if *rls_state < 0 {
                    break;
                }
                h.replace_te_with_null(te)?;
                *pruned = true;
            }
        }
        if *rls_state < 0 {
            return Ok(true);
        }
    }
    for cte in list_ptrs(h, qi.ctes) {
        if prune_mat_ctes_query(h, h.cte_info(cte).ctequery, root, rls_state, pruned)? {
            return Ok(true);
        }
    }
    for rte in list_ptrs(h, qi.rtable) {
        let ri = h.rte_info(rte);
        if ri.kind == PG_RTE_SUBQUERY
            && prune_mat_ctes_query(h, ri.subquery, root, rls_state, pruned)?
        {
            return Ok(true);
        }
    }
    if (qi.flags & PG_Q_HAS_SUBLINKS) != 0 {
        for sub in h.collect_sublink_queries(owner)? {
            if prune_mat_ctes_query(h, sub, root, rls_state, pruned)? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Public entry for `sift_cte_prune_materialized_outputs`.
pub fn run_prune_materialized_outputs<H: CteProjectionHost>(
    h: &mut H,
    q: PgPtr,
) -> Result<bool, H::Error> {
    if q.is_null() {
        return Ok(false);
    }
    let mut rls_state = 0i32;
    let mut pruned = false;
    prune_mat_ctes_query(h, q, q, &mut rls_state, &mut pruned)?;
    Ok(pruned)
}
