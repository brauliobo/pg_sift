//! Deferred JSONB SRF fence drivers (`src/agg/plan/cte_hoist.c`).

use std::collections::HashSet;

use crate::cte::hoist::deferred_fence_tag_loc;
use crate::cte::hoist_driver::CteHoistHost;
use crate::pg_ast::{PG_RTE_FUNCTION, PG_RTE_LATERAL, PG_RTE_SUBQUERY, PgPtr, collect_child_queries, list_ptrs};

#[derive(Debug)]
pub struct DeferredFence {
    rtes: Vec<PgPtr>,
    functions: Vec<(PgPtr, i32)>,
}

fn collect_srf_exprs<H: CteHoistHost>(
    host: &mut H,
    q: PgPtr,
    fence_rtes: &[PgPtr],
    depth: i32,
    functions: &mut Vec<(PgPtr, i32)>,
) -> Result<(), H::Error> {
    if q.is_none() || depth > 4 {
        return Ok(());
    }
    for rte_ptr in list_ptrs(host, host.query_info(q).rtable) {
        let rte = host.rte_info(rte_ptr);
        let lateral = (rte.flags & PG_RTE_LATERAL) != 0;
        if rte.kind == PG_RTE_FUNCTION && (depth >= 0 || lateral) {
            for fn_ptr in list_ptrs(host, rte.aux) {
                if let Some(function) = host.rtf_jsonb_funcexpr(fn_ptr)? {
                    functions.push(function);
                }
            }
        } else if rte.kind == PG_RTE_SUBQUERY
            && rte.subquery.is_some()
            && (depth >= 0 || lateral || fence_rtes.contains(&rte_ptr))
        {
            collect_srf_exprs(host, rte.subquery, fence_rtes, depth + 1, functions)?;
        }
    }
    Ok(())
}

fn collect_deferred_walk<H: CteHoistHost>(
    host: &mut H,
    q: PgPtr,
    deferred_set: &HashSet<PgPtr>,
    seen: &mut HashSet<PgPtr>,
    fences: &mut Vec<DeferredFence>,
) -> Result<(), H::Error> {
    if q.is_none() || !seen.insert(q) {
        return Ok(());
    }
    host.check_stack_and_int()?;
    let f_rtes: Vec<PgPtr> =
        list_ptrs(host, host.query_info(q).rtable).into_iter().filter(|rte| deferred_set.contains(rte)).collect();
    if !f_rtes.is_empty() {
        let mut functions = Vec::new();
        collect_srf_exprs(host, q, &f_rtes, -1, &mut functions)?;
        if functions.is_empty() {
            for r in f_rtes {
                host.wrap_rte_offset_zero(r)?;
            }
        } else {
            fences.push(DeferredFence { rtes: f_rtes, functions });
        }
    }
    for child in collect_child_queries(host, q, true)? {
        collect_deferred_walk(host, child, deferred_set, seen, fences)?;
    }
    Ok(())
}

/// Runs `sift_cte_collect_deferred_fences`.
pub fn run_collect_deferred_fences<H: CteHoistHost>(
    host: &mut H,
    root: PgPtr,
    deferred_fence_rtes: PgPtr,
) -> Result<Vec<DeferredFence>, H::Error> {
    let n = host.list_len(deferred_fence_rtes);
    if root.is_none() || n == 0 {
        return Ok(Vec::new());
    }
    let set: HashSet<PgPtr> = host.list_items(deferred_fence_rtes).into_iter().collect();
    let mut seen = HashSet::new();
    let mut fences = Vec::new();
    collect_deferred_walk(host, root, &set, &mut seen, &mut fences)?;
    Ok(fences)
}

/// Runs `sift_cte_tag_deferred_fences`.
pub fn run_tag_deferred_fences<H: CteHoistHost>(host: &mut H, fences: &[DeferredFence], skip: PgPtr) {
    for (idx, fence) in fences.iter().enumerate() {
        if host.bms_member(skip, idx as i32) {
            continue;
        }
        let loc = deferred_fence_tag_loc(idx as i32);
        for &(item, _) in &fence.functions {
            host.set_funcexpr_loc(item, loc);
        }
    }
}

/// Runs `sift_cte_restore_deferred_fences`.
pub fn run_restore_deferred_fences<H: CteHoistHost>(host: &mut H, fences: &[DeferredFence]) {
    for fence in fences {
        for &(fe, loc) in &fence.functions {
            host.set_funcexpr_loc(fe, loc);
        }
    }
}

/// Runs `sift_cte_join_needs_deferred_fence`.
pub fn run_join_needs_deferred_fence<H: CteHoistHost>(host: &mut H, root: PgPtr) -> Result<bool, H::Error> {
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
    fences: &[DeferredFence],
    which: PgPtr,
) -> Result<(), H::Error> {
    for (idx, fence) in fences.iter().enumerate() {
        if !host.bms_member(which, idx as i32) {
            continue;
        }
        for &item in &fence.rtes {
            host.wrap_rte_offset_zero(item)?;
        }
    }
    Ok(())
}
