//! Deferred JSONB SRF fence drivers (`src/agg/plan/cte_hoist.c`).

use std::collections::HashSet;

use crate::cte_hoist::{deferred_fence_hit_index, deferred_fence_tag_loc};
use crate::cte_hoist_driver::CteHoistHost;
use crate::pg_ast::{
    PG_RTE_FUNCTION, PG_RTE_LATERAL, PG_RTE_SUBQUERY, PgPtr, collect_child_queries,
};

fn collect_srf_exprs<H: CteHoistHost>(
    host: &mut H,
    q: PgPtr,
    fence_rtes: &[PgPtr],
    depth: i32,
    fes: &mut Vec<PgPtr>,
    locs: &mut Vec<i32>,
) -> Result<(), H::Error> {
    if q.is_null() || depth > 4 {
        return Ok(());
    }
    let rtable = host.query_info(q).rtable;
    for i in 0..host.list_len(rtable) {
        let rte_ptr = host.list_nth(rtable, i);
        let rte = host.rte_info(rte_ptr);
        if rte.kind == PG_RTE_FUNCTION && (depth >= 0 || (rte.flags & PG_RTE_LATERAL) != 0) {
            let fns = host.rte_info(rte_ptr).aux;
            for j in 0..host.list_len(fns) {
                if let Some((fe, loc)) = host.rtf_jsonb_funcexpr(host.list_nth(fns, j))? {
                    fes.push(fe);
                    locs.push(loc);
                }
            }
        } else if rte.kind == PG_RTE_SUBQUERY
            && !rte.subquery.is_null()
            && (depth >= 0 || (rte.flags & PG_RTE_LATERAL) != 0 || fence_rtes.contains(&rte_ptr))
        {
            collect_srf_exprs(host, rte.subquery, fence_rtes, depth + 1, fes, locs)?;
        }
    }
    Ok(())
}

fn collect_deferred_walk<H: CteHoistHost>(
    host: &mut H,
    q: PgPtr,
    deferred_set: &HashSet<PgPtr>,
    seen: &mut HashSet<PgPtr>,
    fences_out: &mut PgPtr,
) -> Result<(), H::Error> {
    if q.is_null() || !seen.insert(q) {
        return Ok(());
    }
    host.check_stack_and_int()?;
    let qi = host.query_info(q);
    let mut f_rtes = Vec::new();
    for i in 0..host.list_len(qi.rtable) {
        let rte = host.list_nth(qi.rtable, i);
        if deferred_set.contains(&rte) {
            f_rtes.push(rte);
        }
    }
    if !f_rtes.is_empty() {
        let mut fes = Vec::new();
        let mut locs = Vec::new();
        collect_srf_exprs(host, q, &f_rtes, -1, &mut fes, &mut locs)?;
        if fes.is_empty() {
            for r in f_rtes {
                host.wrap_rte_offset_zero(r)?;
            }
        } else {
            let df = host.make_deferred_fence(&f_rtes, &fes, &locs)?;
            *fences_out = host.list_append(*fences_out, df)?;
        }
    }
    for child in collect_child_queries(host, q, true)? {
        collect_deferred_walk(host, child, deferred_set, seen, fences_out)?;
    }
    Ok(())
}

/// Runs `sift_cte_collect_deferred_fences`.
pub fn run_collect_deferred_fences<H: CteHoistHost>(
    host: &mut H,
    root: PgPtr,
    deferred_fence_rtes: PgPtr,
) -> Result<PgPtr, H::Error> {
    let n = host.list_len(deferred_fence_rtes);
    if root.is_null() || n == 0 {
        return Ok(PgPtr::default());
    }
    let set: HashSet<PgPtr> = (0..n)
        .map(|i| host.list_nth(deferred_fence_rtes, i))
        .collect();
    let mut seen = HashSet::new();
    let mut fences = PgPtr::default();
    collect_deferred_walk(host, root, &set, &mut seen, &mut fences)?;
    Ok(fences)
}

/// Runs `sift_cte_tag_deferred_fences`.
pub fn run_tag_deferred_fences<H: CteHoistHost>(host: &mut H, fences: PgPtr, skip: PgPtr) {
    for idx in 0..host.list_len(fences) {
        if host.bms_member(skip, idx as i32) {
            continue;
        }
        let (_, fes, _) = host.deferred_fence_parts(host.list_nth(fences, idx));
        let loc = deferred_fence_tag_loc(idx as i32);
        for j in 0..host.list_len(fes) {
            host.set_funcexpr_loc(host.list_nth(fes, j), loc);
        }
    }
}

/// Runs `sift_cte_restore_deferred_fences`.
pub fn run_restore_deferred_fences<H: CteHoistHost>(host: &mut H, fences: PgPtr) {
    for idx in 0..host.list_len(fences) {
        let (_, fes, locs) = host.deferred_fence_parts(host.list_nth(fences, idx));
        let n = host.list_len(fes).min(host.list_len(locs));
        for j in 0..n {
            host.set_funcexpr_loc(host.list_nth(fes, j), host.list_nth_int(locs, j));
        }
    }
}

/// Runs `sift_cte_join_needs_deferred_fence`.
pub fn run_join_needs_deferred_fence<H: CteHoistHost>(
    host: &mut H,
    root: PgPtr,
) -> Result<bool, H::Error> {
    let rtable = host.planner_info_rtable(root);
    for i in 0..host.list_len(rtable) {
        let rte_ptr = host.list_nth(rtable, i);
        let rte = host.rte_info(rte_ptr);
        if rte.kind != PG_RTE_FUNCTION {
            continue;
        }
        let fns = host.rte_info(rte_ptr).aux;
        for j in 0..host.list_len(fns) {
            if let Some((_, loc)) = host.rtf_jsonb_funcexpr(host.list_nth(fns, j))?
                && loc <= crate::cte_hoist::DEFERRED_LOC_BASE
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Runs `sift_cte_hit_deferred_fences`.
pub fn run_hit_deferred_fences<H: CteHoistHost>(
    host: &mut H,
    stmt: PgPtr,
    n_fences: i32,
) -> Result<PgPtr, H::Error> {
    if stmt.is_null() || n_fences <= 0 {
        return Ok(PgPtr::default());
    }
    let mut hits = PgPtr::default();
    for scan in host.collect_stmt_fn_scans(stmt)? {
        if let Some(idx) = deferred_fence_hit_index(
            scan.loc,
            n_fences,
            scan.is_jsonb_srf,
            scan.has_var_or_exec_param,
        ) {
            hits = host.bms_add(hits, idx)?;
        }
    }
    Ok(hits)
}

/// Runs `sift_cte_wrap_deferred_fences`.
pub fn run_wrap_deferred_fences<H: CteHoistHost>(
    host: &mut H,
    fences: PgPtr,
    which: PgPtr,
) -> Result<(), H::Error> {
    for idx in 0..host.list_len(fences) {
        if !host.bms_member(which, idx as i32) {
            continue;
        }
        let (rtes, _, _) = host.deferred_fence_parts(host.list_nth(fences, idx));
        for j in 0..host.list_len(rtes) {
            host.wrap_rte_offset_zero(host.list_nth(rtes, j))?;
        }
    }
    Ok(())
}
