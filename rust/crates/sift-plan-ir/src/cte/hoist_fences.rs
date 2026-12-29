//! Deferred JSONB SRF fence drivers (`src/agg/plan/cte_hoist.c`).

use std::collections::HashSet;

use crate::cte::hoist::deferred_fence_tag_loc;
use crate::cte::hoist_driver::CteHoistHost;
use crate::pg_ast::{
    PG_RTE_FUNCTION, PG_RTE_LATERAL, PG_RTE_SUBQUERY, PgPtr, collect_child_queries, list_ptrs,
};

fn collect_srf_exprs<H: CteHoistHost>(
    host: &mut H,
    q: PgPtr,
    fence_rtes: &[PgPtr],
    depth: i32,
    fes: &mut Vec<PgPtr>,
    locs: &mut Vec<i32>,
) -> Result<(), H::Error> {
    if q.is_none() || depth > 4 {
        return Ok(());
    }
    for rte_ptr in list_ptrs(host, host.query_info(q).rtable) {
        let rte = host.rte_info(rte_ptr);
        let lateral = (rte.flags & PG_RTE_LATERAL) != 0;
        if rte.kind == PG_RTE_FUNCTION && (depth >= 0 || lateral) {
            for fn_ptr in list_ptrs(host, rte.aux) {
                if let Some((fe, loc)) = host.rtf_jsonb_funcexpr(fn_ptr)? {
                    fes.push(fe);
                    locs.push(loc);
                }
            }
        } else if rte.kind == PG_RTE_SUBQUERY
            && rte.subquery.is_some()
            && (depth >= 0 || lateral || fence_rtes.contains(&rte_ptr))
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
    if q.is_none() || !seen.insert(q) {
        return Ok(());
    }
    host.check_stack_and_int()?;
    let f_rtes: Vec<PgPtr> = list_ptrs(host, host.query_info(q).rtable)
        .into_iter()
        .filter(|rte| deferred_set.contains(rte))
        .collect();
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
    if root.is_none() || n == 0 {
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
    for rte_ptr in list_ptrs(host, host.planner_info_rtable(root)) {
        let rte = host.rte_info(rte_ptr);
        if rte.kind != PG_RTE_FUNCTION {
            continue;
        }
        for fn_ptr in list_ptrs(host, rte.aux) {
            if let Some((_, loc)) = host.rtf_jsonb_funcexpr(fn_ptr)?
                && loc <= crate::cte::hoist::DEFERRED_LOC_BASE
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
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
