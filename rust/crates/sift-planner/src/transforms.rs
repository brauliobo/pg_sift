//! Query-level rewrites & transforms:
//! - Multi-arm `UNION ALL` collapse (`union_collapse.c`)
//! - Shared fact-side reduce (`shared_reduce.c`)
//! - Adaptive `_sift_key_route` small/large break-even (`adaptive_keys.c`)
//! - Flat/all rewrite (`flat_rewrite.c`, `all_rewrite.c`)
//! - Lateral inlining & union pushdown (`lateral_inline.c`, `lateral_union.c`)
//! - Partition pruning (`part_prune.c`)

use sift_plan_ir::{
    AdaptiveBranch, QueryFlags, QueryIr, QueryRewriteDirective, RelId, RewriteVariantKind, RteKind,
    SetOpKind, StoreCatalogSnapshot, TimeWindow,
};

pub const ADAPTIVE_MAX_THRESHOLD: u32 = 4096;
pub const ADAPTIVE_ROUTE_CTE_BASE: &str = "_sift_key_route";
pub const ADAPTIVE_SMALL_ALIAS: &str = "_sift_small";
pub const ADAPTIVE_LARGE_ALIAS: &str = "_sift_large";

/// Evaluates whether a `UNION ALL` of aggregates over the same Sift-backed fact
/// relation can be collapsed into one pass (`union_collapse.c`).
pub fn plan_union_collapse(ir: &QueryIr) -> Option<QueryRewriteDirective> {
    let set_op = ir.set_op.as_deref()?;
    if set_op.kind != SetOpKind::UnionAll || set_op.arms.len() < 2 {
        return None;
    }
    let first_oid = arm_fact_oid(&set_op.arms[0])?;
    if !set_op.arms.iter().all(|a| {
        arm_fact_oid(a) == Some(first_oid)
            && (a.flags.contains(QueryFlags::HAS_AGGS) || !a.group_clause.is_empty())
            && !a.flags.contains(QueryFlags::HAS_WINDOWS)
    }) {
        return None;
    }
    Some(QueryRewriteDirective {
        variant: RewriteVariantKind::UnionCollapsed,
        inline_ctes: Vec::new(),
        keep_ctes: Vec::new(),
        adaptive_threshold: None,
        collapse_union_arms: true,
        drop_redundant_quals: Vec::new(),
    })
}

fn arm_fact_oid(arm: &QueryIr) -> Option<u32> {
    arm.rels
        .iter()
        .find(|r| r.rte_kind == RteKind::Relation && r.sift_source.is_some())
        .map(|r| r.rel_oid)
}

/// Break-even calculation for adaptive `_sift_key_route` small vs large routing
/// (`adaptive_keys.c`).
#[derive(Copy, Clone, PartialEq, Debug)]
pub struct AdaptiveBreakEven {
    pub threshold_keys: u32,
    pub per_key_probe_cost: f64,
    pub one_pass_scan_cost: f64,
}

/// Computes the adaptive break-even key count `ceil(scan_cost / per_key_probe_cost)`
/// clamped to `[1, ADAPTIVE_MAX_THRESHOLD]`.
pub fn compute_adaptive_breakeven(
    per_key_probe_cost: f64,
    one_pass_scan_cost: f64,
) -> Option<AdaptiveBreakEven> {
    if per_key_probe_cost <= 0.0 || one_pass_scan_cost <= 0.0 {
        return None;
    }
    let raw = (one_pass_scan_cost / per_key_probe_cost).ceil();
    if !raw.is_finite() || raw < 1.0 {
        return None;
    }
    let threshold = (raw as u32).clamp(1, ADAPTIVE_MAX_THRESHOLD);
    Some(AdaptiveBreakEven {
        threshold_keys: threshold,
        per_key_probe_cost,
        one_pass_scan_cost,
    })
}

/// Decides whether to wrap a materialized-key CTE join in `_sift_key_route`
/// (`_sift_small` probe branch vs `_sift_large` one-pass scan branch).
pub fn plan_adaptive_keys(
    ir: &QueryIr,
    _catalog: &StoreCatalogSnapshot,
    measured_breakeven: Option<AdaptiveBreakEven>,
) -> Option<QueryRewriteDirective> {
    // Never nest adaptive routing inside an already-routed branch.
    if ir
        .rels
        .iter()
        .any(|r| r.adaptive_branch != AdaptiveBranch::None)
    {
        return None;
    }
    let key_cte = ir
        .ctes
        .iter()
        .find(|c| !c.recursive && c.is_dimension_like && c.ref_count >= 1 && !c.has_raising_expr)?;
    let has_sift_fact = ir.rels.iter().any(|r| r.sift_source.is_some())
        || ir
            .set_op
            .as_deref()
            .is_some_and(|so| so.arms.iter().any(|a| arm_fact_oid(a).is_some()));
    if !has_sift_fact {
        return None;
    }

    let threshold = if let Some(be) = measured_breakeven {
        be.threshold_keys
    } else {
        // Estimate default break-even from fact tuples vs index probe cost.
        let fact_rows = ir
            .rels
            .iter()
            .filter(|r| r.sift_source.is_some())
            .map(|r| r.pg_tuples)
            .reduce(f64::max)
            .unwrap_or(100_000.0);
        let one_pass = fact_rows * 0.005 + 100.0;
        let per_key =
            4.0 * ir.cost_params.random_page_cost + 27.0 * ir.cost_params.cpu_operator_cost;
        compute_adaptive_breakeven(per_key, one_pass)?.threshold_keys
    };

    Some(QueryRewriteDirective {
        variant: RewriteVariantKind::AdaptiveKeyRoute,
        inline_ctes: Vec::new(),
        keep_ctes: vec![key_cte.name.clone()],
        adaptive_threshold: Some(threshold),
        collapse_union_arms: ir.set_op.is_some(),
        drop_redundant_quals: Vec::new(),
    })
}

/// Partition descriptor with inclusive key range `[lo, hi]`.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct PartitionBound {
    pub rel_id: RelId,
    pub lo: i64,
    pub hi: i64,
}

/// Pure window-based partition pruning helper.
pub fn prune_partitions_by_window(win: &TimeWindow, partitions: &[PartitionBound]) -> Vec<RelId> {
    if win.is_empty() {
        return Vec::new();
    }
    partitions
        .iter()
        .filter(|p| {
            let after_lo = !win.has_lo || p.hi >= win.lo;
            let before_hi = !win.has_hi || p.lo <= win.hi;
            after_lo && before_hi
        })
        .map(|p| p.rel_id)
        .collect()
}
