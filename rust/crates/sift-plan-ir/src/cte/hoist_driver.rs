//! Host-trait drivers for CTE hoisting, safe dependency resolution,
//! unconditional-reachability barrier resolution, and deferred fences
//! (`src/agg/plan/cte_hoist.c`).

use crate::cte::hoist::CTE_MAT_CORR_AGG_SUBLINK;
use crate::cte::hoist::CTE_MAT_HAS_LIMIT;
use crate::cte::hoist::CTE_MAT_HAS_QUERY;
use crate::cte::hoist::CTE_MAT_HAS_SRFS;
use crate::cte::hoist::CTE_MAT_IS_INLINED;
use crate::cte::hoist::CTE_MAT_VOLATILE;
use crate::cte::hoist::CteSafeQueryGraph;
use crate::cte::hoist::CteUnnullableRef;
use crate::cte::hoist::HOIST_HAS_AGG_OR_WIN;
use crate::cte::hoist::HOIST_IS_ANY_SUBLINK;
use crate::cte::hoist::HOIST_IS_SELECT;
use crate::cte::hoist::HOIST_NO_CTES;
use crate::cte::hoist::HOIST_NO_MOD_CTE;
use crate::cte::hoist::HOIST_NO_OUTER_REF;
use crate::cte::hoist::HOIST_NO_ROWMARKS;
use crate::cte::hoist::HOIST_NON_VOLATILE;
use crate::cte::hoist::SafeQueryDep;
use crate::cte::hoist::alloc_next_hoisted_id;
use crate::cte::hoist::cte_needs_materialization;
use crate::cte::hoist::cte_sublink_hoistable;
use crate::cte::hoist::is_hoistable_cte_ref;
use crate::cte::hoist::resolve_uncond_reach_ctes;

use crate::pg_ast::{
    PG_JOIN_ANTI, PG_JOIN_LEFT, PG_JOIN_RIGHT, PG_JOIN_SEMI, PG_NODE_FROM_EXPR, PG_NODE_JOIN_EXPR,
    PG_NODE_QUERY, PG_NODE_RANGE_TBL_REF, PG_NODE_SETOP, PG_Q_HAS_AGGS, PG_Q_HAS_CTES,
    PG_Q_HAS_DISTINCT, PG_Q_HAS_GROUP_CLAUSE, PG_Q_HAS_GSETS, PG_Q_HAS_HAVING, PG_Q_HAS_LIMIT,
    PG_Q_HAS_MOD_CTE, PG_Q_HAS_OFFSET, PG_Q_HAS_ROWMARKS, PG_Q_HAS_SETOPS, PG_Q_HAS_SRFS,
    PG_Q_HAS_WINDOW, PG_Q_SELECT, PG_RTE_CTE, PG_RTE_SELF_REF, PG_RTE_SUBQUERY, PgAstRead, PgPtr,
    collect_child_queries,
};

/// Minimal info for a `FunctionScan` hit candidate in a `PlannedStmt`.
#[derive(Copy, Clone, Debug, Default)]
pub struct DeferredScanHit {
    pub loc: i32,
    pub is_jsonb_srf: bool,
    pub has_var_or_exec_param: bool,
}

/// Host abstraction over PostgreSQL AST nodes for `cte_hoist.c`.
pub trait CteHoistHost: PgAstRead {
    fn collect_sublinks_in_query(&mut self, q: PgPtr) -> Result<Vec<PgPtr>, Self::Error>;
    fn sublink_info(&self, sl: PgPtr) -> (bool, PgPtr, PgPtr);
    fn cte_inlined(&mut self, cte: PgPtr) -> Result<bool, Self::Error>;
    fn outer_ref_check(
        &mut self,
        sub: PgPtr,
        owner: PgPtr,
        target: PgPtr,
    ) -> Result<bool, Self::Error>;
    fn rel_unnullable_in_from(&mut self, jt: PgPtr, rti: u32) -> Result<bool, Self::Error>;
    fn dep_may_raise_except(
        &mut self,
        ctequery: PgPtr,
        safe_queries: PgPtr,
    ) -> Result<bool, Self::Error>;
    fn check_inlined_dep_raises(
        &mut self,
        ancestors: PgPtr,
        dist: i32,
        dq: PgPtr,
        safe_queries: PgPtr,
    ) -> Result<(bool, bool), Self::Error>;
    fn body_quals_implicit(&mut self, body: PgPtr) -> Result<Vec<PgPtr>, Self::Error>;
    fn resolve_values_rtes(&mut self, body: PgPtr, ancestors: PgPtr) -> Result<PgPtr, Self::Error>;
    fn body_expr_may_raise_stack(
        &mut self,
        parents_tf: PgPtr,
        chk_body: PgPtr,
        expr: PgPtr,
        safe_queries: PgPtr,
    ) -> Result<bool, Self::Error>;
    fn check_body_keep_raises(
        &mut self,
        parents_tf: PgPtr,
        body: PgPtr,
        chk_body: PgPtr,
        keep: &[PgPtr],
        safe_queries: PgPtr,
    ) -> Result<bool, Self::Error>;
    fn drop_restated_sublink(&mut self, sl: PgPtr, owner_ctes: PgPtr) -> Result<bool, Self::Error>;
    fn make_hoisted_cte(&mut self, sl: PgPtr, id: i32) -> Result<PgPtr, Self::Error>;
    fn insert_ctes_before(
        &mut self,
        owner: PgPtr,
        target: PgPtr,
        added: &[PgPtr],
    ) -> Result<(), Self::Error>;
    fn wrap_rte_offset_zero(&mut self, rte: PgPtr) -> Result<(), Self::Error>;
    fn rtf_jsonb_funcexpr(&mut self, rtf: PgPtr) -> Result<Option<(PgPtr, i32)>, Self::Error>;
    fn make_deferred_fence(
        &mut self,
        fence_rtes: &[PgPtr],
        func_exprs: &[PgPtr],
        orig_locs: &[i32],
    ) -> Result<PgPtr, Self::Error>;
    fn deferred_fence_parts(&self, df: PgPtr) -> (PgPtr, PgPtr, PgPtr);
    fn set_funcexpr_loc(&mut self, fe: PgPtr, loc: i32);
    fn planner_info_rtable(&self, root: PgPtr) -> PgPtr;
    fn collect_stmt_fn_scans(&mut self, stmt: PgPtr) -> Result<Vec<DeferredScanHit>, Self::Error>;
}

/// Pure depth-6 aggregate/window check (`sift_cte_has_agg_or_window`).
pub fn run_has_agg_or_window<H: CteHoistHost>(
    host: &mut H,
    n: PgPtr,
    q: PgPtr,
    depth: i32,
) -> Result<bool, H::Error> {
    if n.is_null() || depth <= 0 {
        return Ok(false);
    }
    host.check_stack_and_int()?;
    match host.node_kind(n) {
        PG_NODE_QUERY => {
            let qi = host.query_info(n);
            if (qi.flags & (PG_Q_HAS_AGGS | PG_Q_HAS_GROUP_CLAUSE | PG_Q_HAS_WINDOW)) != 0 {
                return Ok(true);
            }
            let next = if !qi.setops.is_null() {
                qi.setops
            } else {
                qi.jointree
            };
            run_has_agg_or_window(host, next, n, depth)
        }
        PG_NODE_RANGE_TBL_REF => {
            let ji = host.join_info(n);
            let qi = host.query_info(q);
            let rte = host.rte_info(host.list_nth(qi.rtable, (ji.rti - 1) as usize));
            if rte.kind == PG_RTE_SUBQUERY && !rte.subquery.is_null() {
                run_has_agg_or_window(host, rte.subquery, rte.subquery, depth - 1)
            } else {
                Ok(false)
            }
        }
        PG_NODE_FROM_EXPR => {
            let ji = host.join_info(n);
            for i in 0..host.list_len(ji.a) {
                if run_has_agg_or_window(host, host.list_nth(ji.a, i), q, depth)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        PG_NODE_JOIN_EXPR | PG_NODE_SETOP => {
            let ji = host.join_info(n);
            Ok(run_has_agg_or_window(host, ji.a, q, depth)?
                || run_has_agg_or_window(host, ji.b, q, depth)?)
        }
        _ => Ok(false),
    }
}

fn has_correlated_agg_sublink<H: CteHoistHost>(host: &mut H, q: PgPtr) -> Result<bool, H::Error> {
    if q.is_null() {
        return Ok(false);
    }
    host.check_stack_and_int()?;
    for sl in host.collect_sublinks_in_query(q)? {
        let (_, sub, _) = host.sublink_info(sl);
        if !sub.is_null()
            && host.node_kind(sub) == PG_NODE_QUERY
            && run_has_agg_or_window(host, sub, sub, 6)?
            && host.outer_ref_check(sub, PgPtr::default(), PgPtr::default())?
        {
            return Ok(true);
        }
    }
    for child in collect_child_queries(host, q, false)? {
        if has_correlated_agg_sublink(host, child)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn query_mat_flags<H: CteHoistHost>(
    host: &mut H,
    q: PgPtr,
    check_correlated: bool,
) -> Result<u32, H::Error> {
    if q.is_null() {
        return Ok(0);
    }
    let qi = host.query_info(q);
    let mut f = CTE_MAT_HAS_QUERY;
    if (qi.flags & (PG_Q_HAS_LIMIT | PG_Q_HAS_OFFSET)) != 0 {
        f |= CTE_MAT_HAS_LIMIT;
    }
    if (qi.flags & PG_Q_HAS_SRFS) != 0 {
        f |= CTE_MAT_HAS_SRFS;
    }
    if host.contain_volatile(q)? {
        f |= CTE_MAT_VOLATILE;
    }
    if check_correlated && has_correlated_agg_sublink(host, q)? {
        f |= CTE_MAT_CORR_AGG_SUBLINK;
    }
    Ok(f)
}

/// Runs `sift_cte_needs_materialization`.
pub fn run_needs_materialization<H: CteHoistHost>(
    host: &mut H,
    body: PgPtr,
    deps: PgPtr,
    shared_multi: bool,
) -> Result<bool, H::Error> {
    let bf = query_mat_flags(host, body, shared_multi)?;
    if cte_needs_materialization(bf, &[], shared_multi) {
        return Ok(true);
    }
    if !shared_multi {
        return Ok(false);
    }
    let nd = host.list_len(deps);
    let mut dep_flags = Vec::with_capacity(nd);
    for i in 0..nd {
        let dep = host.list_nth(deps, i);
        let ci = host.cte_info(dep);
        if !ci.ctequery.is_null()
            && host.node_kind(ci.ctequery) == PG_NODE_QUERY
            && host.cte_inlined(dep)?
        {
            dep_flags.push(query_mat_flags(host, ci.ctequery, true)? | CTE_MAT_IS_INLINED);
        } else {
            dep_flags.push(0);
        }
    }
    Ok(cte_needs_materialization(bf, &dep_flags, shared_multi))
}

/// Checks whether a CTE reference inside a candidate hoisted SubLink is hoistable.
pub fn run_hoistable_cte_ref<H: CteHoistHost>(
    host: &mut H,
    rte: PgPtr,
    owner: PgPtr,
    target: PgPtr,
    depth: i32,
) -> Result<bool, H::Error> {
    let ri = host.rte_info(rte);
    let mut sib_state = 0u8;
    if !owner.is_null() {
        let ctes = host.query_info(owner).ctes;
        for i in 0..host.list_len(ctes) {
            let sib = host.list_nth(ctes, i);
            if sib == target {
                break;
            }
            let ci = host.cte_info(sib);
            if ci.name == ri.ctename {
                let qf = host.query_info(ci.ctequery).flags;
                let safe = !ci.recursive
                    && (qf & PG_Q_SELECT) != 0
                    && (qf & (PG_Q_HAS_ROWMARKS | PG_Q_HAS_MOD_CTE)) == 0
                    && !host.contain_volatile(ci.ctequery)?;
                sib_state = if safe { 1 } else { 2 };
                break;
            }
        }
    }
    Ok(is_hoistable_cte_ref(
        ri.ctelevelsup,
        (ri.flags & PG_RTE_SELF_REF) != 0,
        depth,
        sib_state,
    ))
}

/// Runs `sift_cte_hoistable`.
pub fn run_sublink_hoistable<H: CteHoistHost>(
    host: &mut H,
    sl: PgPtr,
    restated: bool,
    owner: PgPtr,
    target: PgPtr,
) -> Result<bool, H::Error> {
    let (is_any, sub, _) = host.sublink_info(sl);
    if !is_any || sub.is_null() {
        return Ok(false);
    }
    let qf = host.query_info(sub).flags;
    let mut f = HOIST_IS_ANY_SUBLINK;
    if (qf & PG_Q_SELECT) != 0 {
        f |= HOIST_IS_SELECT;
    }
    if (qf & PG_Q_HAS_ROWMARKS) == 0 {
        f |= HOIST_NO_ROWMARKS;
    }
    if (qf & PG_Q_HAS_MOD_CTE) == 0 {
        f |= HOIST_NO_MOD_CTE;
    }
    if (qf & PG_Q_HAS_CTES) == 0 {
        f |= HOIST_NO_CTES;
    }
    if !restated && run_has_agg_or_window(host, sub, sub, 6)? {
        f |= HOIST_HAS_AGG_OR_WIN;
    }
    if !host.contain_volatile(sub)? {
        f |= HOIST_NON_VOLATILE;
    }
    if cte_sublink_hoistable(f | HOIST_NO_OUTER_REF, restated)
        && !host.outer_ref_check(sub, owner, target)?
    {
        f |= HOIST_NO_OUTER_REF;
    }
    Ok(cte_sublink_hoistable(f, restated))
}

fn find_ancestors_rec<H: CteHoistHost>(
    host: &mut H,
    q: PgPtr,
    target: PgPtr,
    out: &mut Vec<PgPtr>,
) -> Result<bool, H::Error> {
    if q.is_null() {
        return Ok(false);
    }
    host.check_stack_and_int()?;
    if q == target {
        out.push(q);
        return Ok(true);
    }
    let qi = host.query_info(q);
    for i in 0..host.list_len(qi.ctes) {
        let cte = host.cte_info(host.list_nth(qi.ctes, i));
        if !cte.ctequery.is_null()
            && host.node_kind(cte.ctequery) == PG_NODE_QUERY
            && find_ancestors_rec(host, cte.ctequery, target, out)?
        {
            out.push(q);
            return Ok(true);
        }
    }
    for i in 0..host.list_len(qi.rtable) {
        let rte = host.rte_info(host.list_nth(qi.rtable, i));
        if rte.kind == PG_RTE_SUBQUERY
            && !rte.subquery.is_null()
            && find_ancestors_rec(host, rte.subquery, target, out)?
        {
            out.push(q);
            return Ok(true);
        }
    }
    for sub_q in host.collect_sublink_queries(q)? {
        if find_ancestors_rec(host, sub_q, target, out)? {
            out.push(q);
            return Ok(true);
        }
    }
    Ok(false)
}

/// Runs `sift_cte_ancestors`, returning a PG `List *` ordered `[target, ..., top]`.
pub fn run_find_ancestors<H: CteHoistHost>(
    host: &mut H,
    top: PgPtr,
    target: PgPtr,
) -> Result<PgPtr, H::Error> {
    let mut vec = Vec::new();
    if top.is_null() || !find_ancestors_rec(host, top, target, &mut vec)? {
        vec.clear();
        vec.push(target);
    }
    let mut out = PgPtr::default();
    for q in vec {
        out = host.list_append(out, q)?;
    }
    Ok(out)
}

/// Runs `sift_cte_parents_top_first`, reversing `ancestors`.
pub fn run_parents_top_first<H: CteHoistHost>(
    host: &mut H,
    ancestors: PgPtr,
) -> Result<PgPtr, H::Error> {
    let n = host.list_len(ancestors);
    let mut out = PgPtr::default();
    for i in (0..n).rev() {
        out = host.list_append(out, host.list_nth(ancestors, i))?;
    }
    Ok(out)
}

fn find_cte_owner<H: CteHoistHost>(host: &H, ancestors: PgPtr, dep: PgPtr) -> Option<(PgPtr, i32)> {
    let n = host.list_len(ancestors);
    for d in 0..n {
        let q = host.list_nth(ancestors, d);
        let ctes = host.query_info(q).ctes;
        for j in 0..host.list_len(ctes) {
            if host.list_nth(ctes, j) == dep {
                return Some((q, d as i32));
            }
        }
    }
    None
}

fn is_plain_select_base<H: CteHoistHost>(host: &H, q: PgPtr) -> bool {
    if q.is_null() {
        return false;
    }
    let qi = host.query_info(q);
    (qi.flags & PG_Q_SELECT) != 0
        && (qi.flags
            & (PG_Q_HAS_ROWMARKS
                | PG_Q_HAS_AGGS
                | PG_Q_HAS_GROUP_CLAUSE
                | PG_Q_HAS_GSETS
                | PG_Q_HAS_HAVING
                | PG_Q_HAS_LIMIT
                | PG_Q_HAS_OFFSET
                | PG_Q_HAS_SETOPS
                | PG_Q_HAS_WINDOW
                | PG_Q_HAS_DISTINCT
                | PG_Q_HAS_CTES))
            == 0
        && !qi.jointree.is_null()
}

fn is_plain_unnullable_forwarder<H: CteHoistHost>(host: &H, q: PgPtr) -> bool {
    if !is_plain_select_base(host, q) {
        return false;
    }
    let jt = host.join_info(host.query_info(q).jointree);
    if !jt.quals.is_null() || host.list_len(jt.a) != 1 {
        return false;
    }
    let mut cur = host.list_nth(jt.a, 0);
    while host.node_kind(cur) == PG_NODE_JOIN_EXPR {
        let j = host.join_info(cur);
        match j.jtype {
            PG_JOIN_LEFT | PG_JOIN_SEMI | PG_JOIN_ANTI => cur = j.a,
            PG_JOIN_RIGHT => cur = j.b,
            _ => return false,
        }
    }
    host.node_kind(cur) == PG_NODE_RANGE_TBL_REF
}

fn collect_unnullable_refs<H: CteHoistHost>(
    host: &mut H,
    q: PgPtr,
) -> Result<Vec<CteUnnullableRef>, H::Error> {
    let mut out = Vec::new();
    if q.is_null() {
        return Ok(out);
    }
    let qi = host.query_info(q);
    if qi.jointree.is_null() {
        return Ok(out);
    }
    for i in 0..host.list_len(qi.rtable) {
        let rti = (i + 1) as u32;
        let rte = host.rte_info(host.list_nth(qi.rtable, i));
        if rte.kind == PG_RTE_CTE
            && (rte.flags & PG_RTE_SELF_REF) == 0
            && host.rel_unnullable_in_from(qi.jointree, rti)?
        {
            out.push(CteUnnullableRef {
                name: rte.ctename,
                levelsup: rte.ctelevelsup,
            });
        }
    }
    Ok(out)
}

fn list_contains_ptr<H: CteHoistHost>(host: &H, list: PgPtr, ptr: PgPtr) -> bool {
    for i in 0..host.list_len(list) {
        if host.list_nth(list, i) == ptr {
            return true;
        }
    }
    false
}

/// Runs `sift_cte_prepare_safe_queries`.
#[allow(clippy::too_many_arguments)]
pub fn run_prepare_safe_queries<H: CteHoistHost>(
    host: &mut H,
    top: PgPtr,
    owner: PgPtr,
    body: PgPtr,
    deps: PgPtr,
    raises_below: bool,
    safe_queries: PgPtr,
) -> Result<Option<(PgPtr, bool)>, H::Error> {
    let mut extra = PgPtr::default();
    for i in 0..host.list_len(safe_queries) {
        extra = host.list_append(extra, host.list_nth(safe_queries, i))?;
    }
    if !raises_below {
        return Ok(Some((extra, false)));
    }
    let ancestors = run_find_ancestors(host, top, owner)?;
    let bflags = host.query_info(body).flags;
    let mut graph = CteSafeQueryGraph {
        body_has_aggs_or_group: (bflags & (PG_Q_HAS_AGGS | PG_Q_HAS_GROUP_CLAUSE | PG_Q_HAS_GSETS))
            != 0,
        body_refs: collect_unnullable_refs(host, body)?,
        deps: Vec::new(),
    };

    let nd = host.list_len(deps);
    let mut dep_ptrs = Vec::with_capacity(nd);
    for i in 0..nd {
        let dep = host.list_nth(deps, i);
        let ci = host.cte_info(dep);
        let dq = if !ci.ctequery.is_null() && host.node_kind(ci.ctequery) == PG_NODE_QUERY {
            ci.ctequery
        } else {
            PgPtr::default()
        };
        let owner_dist = find_cte_owner(host, ancestors, dep).map_or(-1, |(_, d)| d);
        let already_safe = list_contains_ptr(host, safe_queries, ci.ctequery);
        let may_raise = !already_safe && host.dep_may_raise_except(ci.ctequery, safe_queries)?;
        let is_inlined = host.cte_inlined(dep)?;
        let dqf = if dq.is_null() {
            0
        } else {
            host.query_info(dq).flags
        };
        let is_plain_select = is_plain_select_base(host, dq) && (dqf & PG_Q_HAS_SRFS) == 0;
        let is_plain_forwarder = is_inlined && is_plain_unnullable_forwarder(host, dq);
        let unnullable_refs = if is_plain_forwarder {
            collect_unnullable_refs(host, dq)?
        } else {
            Vec::new()
        };
        graph.deps.push(SafeQueryDep {
            name: ci.name,
            owner_dist,
            already_safe,
            may_raise,
            is_inlined,
            has_query: !dq.is_null(),
            is_plain_select,
            is_plain_forwarder,
            has_aggs_or_group: !dq.is_null()
                && (dqf & (PG_Q_HAS_AGGS | PG_Q_HAS_GROUP_CLAUSE | PG_Q_HAS_GSETS)) != 0,
            non_where_raises: false,
            where_raises: false,
            unnullable_refs,
        });
        dep_ptrs.push((ci.ctequery, dq));
    }

    for (i, &(_, dq_ptr)) in dep_ptrs.iter().enumerate() {
        let d = &graph.deps[i];
        if d.already_safe
            || !d.may_raise
            || !d.has_query
            || !d.is_inlined
            || !d.is_plain_select
            || d.owner_dist < 0
        {
            continue;
        }
        if graph.body_reads_dep_unnullable(i) {
            let (rem_raises, where_raises) =
                host.check_inlined_dep_raises(ancestors, d.owner_dist, dq_ptr, safe_queries)?;
            graph.deps[i].non_where_raises = rem_raises;
            graph.deps[i].where_raises = where_raises;
        }
    }

    let plan = graph.solve(true);
    if !plan.ok {
        return Ok(None);
    }
    for idx in plan.accepted_dep_indices {
        extra = host.list_append(extra, dep_ptrs[idx as usize].0)?;
    }
    Ok(Some((extra, plan.force_where_raises)))
}

/// Runs `sift_cte_body_only_hoist_where_raises`.
pub fn run_body_only_hoist_where_raises<H: CteHoistHost>(
    host: &mut H,
    parents_tf: PgPtr,
    ancestors: PgPtr,
    target: PgPtr,
    safe_queries: PgPtr,
) -> Result<bool, H::Error> {
    let body = host.cte_info(target).ctequery;
    if body.is_null() || host.node_kind(body) != PG_NODE_QUERY {
        return Ok(false);
    }
    let qi = host.query_info(body);
    if (qi.flags & PG_Q_SELECT) == 0
        || (qi.flags
            & (PG_Q_HAS_ROWMARKS
                | PG_Q_HAS_AGGS
                | PG_Q_HAS_GROUP_CLAUSE
                | PG_Q_HAS_GSETS
                | PG_Q_HAS_HAVING
                | PG_Q_HAS_LIMIT
                | PG_Q_HAS_OFFSET
                | PG_Q_HAS_SETOPS
                | PG_Q_HAS_WINDOW
                | PG_Q_HAS_DISTINCT))
            != 0
        || qi.jointree.is_null()
    {
        return Ok(false);
    }
    let chk_body = host.resolve_values_rtes(body, ancestors)?;
    let n_parents = host.list_len(parents_tf);
    let owner = if n_parents > 0 {
        host.list_nth(parents_tf, n_parents - 1)
    } else {
        PgPtr::default()
    };
    let mut keep = Vec::new();
    for qual in host.body_quals_implicit(body)? {
        let (_, _, testexpr) = host.sublink_info(qual);
        let hoist_ok = host.node_kind(qual) == crate::pg_ast::PG_NODE_SUBLINK
            && run_sublink_hoistable(host, qual, false, owner, target)?
            && !host.body_expr_may_raise_stack(parents_tf, chk_body, testexpr, safe_queries)?;
        if !hoist_ok {
            keep.push(qual);
        }
    }
    let rem_raises =
        host.check_body_keep_raises(parents_tf, body, chk_body, &keep, safe_queries)?;
    Ok(!rem_raises)
}

fn collect_hoisted_ids<H: CteHoistHost>(
    host: &mut H,
    q: PgPtr,
    used: &mut Vec<i32>,
) -> Result<(), H::Error> {
    if q.is_null() {
        return Ok(());
    }
    host.check_stack_and_int()?;
    let qi = host.query_info(q);
    for i in 0..host.list_len(qi.ctes) {
        let ci = host.cte_info(host.list_nth(qi.ctes, i));
        if let Some(rest) = ci.name.strip_prefix("sift_hoisted_")
            && let Ok(v) = rest.parse::<i32>()
            && v > 0
        {
            used.push(v);
        }
        if !ci.ctequery.is_null() && host.node_kind(ci.ctequery) == PG_NODE_QUERY {
            collect_hoisted_ids(host, ci.ctequery, used)?;
        }
    }
    for child in collect_child_queries(host, q, false)? {
        collect_hoisted_ids(host, child, used)?;
    }
    Ok(())
}

fn hoist_query_sublinks<H: CteHoistHost>(
    host: &mut H,
    owner: PgPtr,
    target: PgPtr,
    check_restated: bool,
    used: &mut Vec<i32>,
    hoisted: &mut i32,
) -> Result<(), H::Error> {
    let body = host.cte_info(target).ctequery;
    if body.is_null() || host.query_info(body).jointree.is_null() {
        return Ok(());
    }
    let body_no_ctes = (host.query_info(body).flags & PG_Q_HAS_CTES) == 0;
    let owner_ctes = host.query_info(owner).ctes;
    let mut added = Vec::new();
    for qual in host.body_quals_implicit(body)? {
        if host.node_kind(qual) != crate::pg_ast::PG_NODE_SUBLINK {
            continue;
        }
        let restated =
            check_restated && body_no_ctes && host.drop_restated_sublink(qual, owner_ctes)?;
        if run_sublink_hoistable(host, qual, restated, owner, target)? {
            let next = alloc_next_hoisted_id(used, *hoisted);
            *hoisted = next;
            used.push(next);
            added.push(host.make_hoisted_cte(qual, next)?);
        }
    }
    if !added.is_empty() {
        host.insert_ctes_before(owner, target, &added)?;
    }
    Ok(())
}

/// Runs `sift_cte_hoist_in_body_and_deps`.
pub fn run_hoist_in_body_and_deps<H: CteHoistHost>(
    host: &mut H,
    top: PgPtr,
    owner: PgPtr,
    target: PgPtr,
    deps: PgPtr,
    hoisted: &mut i32,
) -> Result<(), H::Error> {
    let ancestors = run_find_ancestors(host, top, owner)?;
    let mut used = Vec::new();
    collect_hoisted_ids(host, top, &mut used)?;
    hoist_query_sublinks(host, owner, target, true, &mut used, hoisted)?;
    for i in 0..host.list_len(deps) {
        let dep = host.list_nth(deps, i);
        let ci = host.cte_info(dep);
        if ci.ctequery.is_null() || host.node_kind(ci.ctequery) != PG_NODE_QUERY {
            continue;
        }
        let Some((dep_owner, _)) = find_cte_owner(host, ancestors, dep) else {
            continue;
        };
        if host.cte_inlined(dep)? && (host.query_info(ci.ctequery).flags & PG_Q_HAS_CTES) == 0 {
            hoist_query_sublinks(host, dep_owner, dep, false, &mut used, hoisted)?;
        }
    }
    Ok(())
}

/// Runs `sift_cte_resolve_uncond_reach_ctes` directly over PG `List *`s.
pub fn run_resolve_uncond_reach_ctes<H: CteHoistHost>(
    host: &mut H,
    uncond_reach_ctes: PgPtr,
    mat_edge_ctes: PgPtr,
    mat_edge_deps: PgPtr,
    need_uncond_groups: PgPtr,
    barriers: &mut PgPtr,
) -> Result<bool, H::Error> {
    let n_groups = host.list_len(need_uncond_groups);
    if n_groups == 0 {
        return Ok(true);
    }
    let ur: Vec<u64> = (0..host.list_len(uncond_reach_ctes))
        .map(|i| host.list_nth(uncond_reach_ctes, i).0)
        .collect();
    let n_edges = host.list_len(mat_edge_ctes);
    let mut ec = Vec::with_capacity(n_edges);
    let mut eo = Vec::with_capacity(n_edges + 1);
    let mut ed = Vec::new();
    for i in 0..n_edges {
        ec.push(host.list_nth(mat_edge_ctes, i).0);
        eo.push(ed.len() as u32);
        let dl = host.list_nth(mat_edge_deps, i);
        for j in 0..host.list_len(dl) {
            ed.push(host.list_nth(dl, j).0);
        }
    }
    eo.push(ed.len() as u32);

    let mut go = Vec::with_capacity(n_groups + 1);
    let mut gc = Vec::new();
    for i in 0..n_groups {
        go.push(gc.len() as u32);
        let grp = host.list_nth(need_uncond_groups, i);
        for j in 0..host.list_len(grp) {
            gc.push(host.list_nth(grp, j).0);
        }
    }
    go.push(gc.len() as u32);

    let Some(res) = resolve_uncond_reach_ctes(&ur, &ec, &eo, &ed, &go, &gc) else {
        return Ok(false);
    };
    for tok in res {
        *barriers = host.list_append_unique_ptr(*barriers, PgPtr(tok))?;
    }
    Ok(true)
}

pub use crate::cte::hoist_fences::run_collect_deferred_fences;
pub use crate::cte::hoist_fences::run_join_needs_deferred_fence;
pub use crate::cte::hoist_fences::run_restore_deferred_fences;
pub use crate::cte::hoist_fences::run_tag_deferred_fences;
pub use crate::cte::hoist_fences::run_wrap_deferred_fences;
