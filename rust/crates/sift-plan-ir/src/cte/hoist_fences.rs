//! Deferred JSONB SRF fence drivers (`src/agg/plan/cte_hoist.c`).

use std::collections::HashSet;

use crate::cte::hoist::deferred_fence_tag_loc;
use crate::cte::hoist_driver::CteHoistHost;
use crate::pg_ast::{AstResult, Node, Nodes, PG_RTE_FUNCTION, PG_RTE_LATERAL, PG_RTE_SUBQUERY, collect_child_queries};

#[derive(Debug)]
pub struct DeferredFence<N> {
    rtes: Vec<N>,
    functions: Vec<(N, i32)>,
}

fn collect_srf_exprs<H: CteHoistHost>(
    host: &mut H,
    q: Node<H>,
    fence_rtes: &[Node<H>],
    depth: i32,
    functions: &mut Vec<(Node<H>, i32)>,
) -> AstResult<H, ()> {
    if q.is_none() || depth > 4 {
        return Ok(());
    }
    for rte_ptr in host.list_items(host.query_info(q).rtable) {
        let rte = host.rte_info(rte_ptr);
        let lateral = (rte.flags & PG_RTE_LATERAL) != 0;
        if rte.kind == PG_RTE_FUNCTION && (depth >= 0 || lateral) {
            for fn_ptr in host.list_items(rte.aux) {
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
    q: Node<H>,
    deferred_set: &HashSet<Node<H>>,
    seen: &mut HashSet<Node<H>>,
    fences: &mut Vec<DeferredFence<Node<H>>>,
) -> AstResult<H, ()> {
    if q.is_none() || !seen.insert(q) {
        return Ok(());
    }
    host.check_stack_and_int()?;
    let f_rtes: Nodes<H> =
        host.list_items(host.query_info(q).rtable).into_iter().filter(|rte| deferred_set.contains(rte)).collect();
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
    root: Node<H>,
    deferred_fence_rtes: Node<H>,
) -> AstResult<H, Vec<DeferredFence<Node<H>>>> {
    let n = host.list_len(deferred_fence_rtes);
    if root.is_none() || n == 0 {
        return Ok(Vec::new());
    }
    let set: HashSet<Node<H>> = host.list_items(deferred_fence_rtes).into_iter().collect();
    let mut seen = HashSet::new();
    let mut fences = Vec::new();
    collect_deferred_walk(host, root, &set, &mut seen, &mut fences)?;
    Ok(fences)
}

/// Runs `sift_cte_tag_deferred_fences`.
pub fn run_tag_deferred_fences<H: CteHoistHost>(host: &mut H, fences: &[DeferredFence<Node<H>>], skip: Node<H>) {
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
pub fn run_restore_deferred_fences<H: CteHoistHost>(host: &mut H, fences: &[DeferredFence<Node<H>>]) {
    for fence in fences {
        for &(fe, loc) in &fence.functions {
            host.set_funcexpr_loc(fe, loc);
        }
    }
}

/// Runs `sift_cte_join_needs_deferred_fence`.
pub fn run_join_needs_deferred_fence<H: CteHoistHost>(host: &mut H, root: Node<H>) -> AstResult<H, bool> {
    for rte_ptr in host.list_items(host.planner_info_rtable(root)) {
        let rte = host.rte_info(rte_ptr);
        if rte.kind != PG_RTE_FUNCTION {
            continue;
        }
        for fn_ptr in host.list_items(rte.aux) {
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
    fences: &[DeferredFence<Node<H>>],
    which: Node<H>,
) -> AstResult<H, ()> {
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
