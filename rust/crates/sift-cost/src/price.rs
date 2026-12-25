//! `AggPrice`, hash-group spill (`1.75x` headroom), `plan_equiv_cost` (`1.01`
//! fuzz), Top-K offset cost, distinct sort cost, and partitioned scan pricing
//! (`src/agg/cost/{cost,price,read,spill}.c`, `src/agg/plan/part_price.c`).

use sift_abi::SIFT_RS_BLCKSZ;
use sift_plan_ir::{PathCost, PgCostParams};

use crate::model::{CostInputs, SIFT_OPEN_F2_PART_OPS, SIFT_OPEN_OPS, SIFT_OPEN_PART_OPS};

pub const SIFT_AGG_GROUP_HEADROOM: f64 = 1.75;
pub const SIFT_AGG_SPILL_ROW_FIXED: f64 = 5.0;
pub const SIFT_AGG_SPILL_VALUE_BYTES: f64 = 12.0;
pub const SIFT_AGG_SLOT64_BYTES: f64 = 24.0;
pub const SIFT_AGG_ACC_BYTES: f64 = 32.0;
pub const CTE_COST_FUZZ: f64 = 1.01;
pub const TEMPLATE_MIN_PARTS: usize = 8;
pub const TEMPLATE_SAMPLES: usize = 3;

/// Cached per-scan pricing inputs (`SiftAggAggPrice`).
#[derive(Copy, Clone, Default, PartialEq, Debug)]
pub struct AggPrice {
    pub inputs: CostInputs,
    pub selectivity: f64,
    pub open: f64,
    pub rows_in_units: f64,
    pub budget_rows: f64,
    pub granule_rows: f64,
    pub answered: f64,
    pub range_prune: f64,
}

impl AggPrice {}

/// Hash-group spill cost result.
#[derive(Copy, Clone, Default, PartialEq, Debug)]
pub struct SpillEstimate {
    pub spill_cost: f64,
    pub need_bytes: f64,
    pub budget_bytes: f64,
    pub spilled_rows: f64,
}

/// Spill cost of hash-aggregate groups exceeding `work_mem * hash_mem_multiplier`
/// using `1.75x` headroom (`sift_agg_group_spill_cost`).
pub fn group_spill_cost(
    nkeys: u32,
    naggs: u32,
    groups: f64,
    rows: f64,
    params: &PgCostParams,
) -> SpillEstimate {
    let per_group = SIFT_AGG_SLOT64_BYTES
        + 1.0
        + (nkeys.saturating_sub(1) as f64) * 8.0
        + (naggs.max(1) as f64) * SIFT_AGG_ACC_BYTES;
    let budget = params.hash_memory_limit().max(1.0);
    let eff = groups.max(1.0);
    let need_bytes = eff * per_group;
    if need_bytes <= budget || nkeys == 0 {
        return SpillEstimate {
            spill_cost: 0.0,
            need_bytes,
            budget_bytes: budget,
            spilled_rows: 0.0,
        };
    }
    let held = budget / (per_group * SIFT_AGG_GROUP_HEADROOM);
    let spilled = if eff > held {
        rows.max(0.0) * (1.0 - held / eff)
    } else {
        0.0
    };
    let row_bytes =
        SIFT_AGG_SPILL_ROW_FIXED + SIFT_AGG_SPILL_VALUE_BYTES * ((nkeys + naggs) as f64);
    let pages = spilled * row_bytes / (SIFT_RS_BLCKSZ as f64);
    let spill_cost = pages * 2.0 * (params.random_page_cost + params.seq_page_cost)
        + spilled * 2.0 * params.cpu_tuple_cost;
    SpillEstimate {
        spill_cost,
        need_bytes,
        budget_bytes: budget,
        spilled_rows: spilled,
    }
}

/// Extra heap cost for `OFFSET` in Top-K (`sift_agg_topk_offset_cost`).
#[inline]
pub fn topk_offset_cost(n: f64, k: f64, page: f64, params: &PgCostParams) -> f64 {
    let heap = |m: f64| -> f64 {
        let entered = if n > m && m > 0.0 {
            m * (1.0 + (n / m).ln())
        } else {
            n
        };
        params.cpu_operator_cost * (entered + n.min(m)) * m.max(2.0).log2()
    };
    (heap(k) - heap(page)).max(0.0)
}

/// Extra sort cost for unsorted `DISTINCT` aggregate inputs (`sift_agg_distinct_sort_cost`).
#[inline]
pub fn distinct_sort_cost(group_rows: f64, filter_sel: f64, params: &PgCostParams) -> f64 {
    let rows = (group_rows * filter_sel.clamp(0.0, 1.0)).max(0.0);
    2.0 * params.cpu_operator_cost * rows * rows.max(1.0).log2()
}

/// Open cost across `n_parts` F2 part files (`open_parts_cost`).
#[inline]
pub fn parts_open_cost(base_open: f64, extra_parts: f64, params: &PgCostParams) -> f64 {
    base_open + extra_parts.max(0.0) * SIFT_OPEN_F2_PART_OPS * params.cpu_operator_cost
}

/// Compact cost summary used by `plan_equiv_cost` and `plan_no_costlier_plain`.
#[derive(Copy, Clone, Default, PartialEq, Debug)]
pub struct PlanCostSummary {
    pub cost: PathCost,
    /// Equivalent plain cost after rescaling for unnest fanout or self-join CTEs.
    pub equiv_total: Option<f64>,
}

/// Ranks `a` vs `b` by `disabled_nodes` first, then `total <= b.total * fuzz`
/// (`sift_agg_plan_no_costlier`).
#[inline]
pub fn plan_no_costlier(a: PathCost, b: PathCost, fuzz: f64) -> bool {
    if a.disabled_nodes != b.disabled_nodes {
        a.disabled_nodes < b.disabled_nodes
    } else {
        a.total <= b.total * fuzz
    }
}

/// Computes equivalent cost of a plain plan against a rewritten plan
/// (`sift_agg_plan_equiv_cost`), clamping scaled cost to `plain_total`.
#[inline]
pub fn plan_equiv_cost(
    plain_total: f64,
    plain_own_cost: f64,
    child_scaled_cost: f64,
    row_scale: f64,
) -> f64 {
    let scaled = child_scaled_cost + plain_own_cost.max(0.0) * row_scale.max(0.0);
    scaled.min(plain_total).max(0.0)
}

/// Compares `rewritten` against `plain` with [`CTE_COST_FUZZ`] (`1.01`) and
/// returns `(wins, effective_plain_cost)` (`sift_agg_plan_no_costlier_plain`).
pub fn plan_no_costlier_plain(
    rewritten: PathCost,
    plain: PlanCostSummary,
    fuzz: f64,
) -> (bool, f64) {
    if rewritten.disabled_nodes != plain.cost.disabled_nodes {
        return (
            rewritten.disabled_nodes < plain.cost.disabled_nodes,
            plain.cost.total,
        );
    }
    let eff_plain = if plain.cost.disabled_nodes == 0 {
        plain
            .equiv_total
            .map_or(plain.cost.total, |eq| plain.cost.total.min(eq))
    } else {
        plain.cost.total
    };
    (rewritten.total <= eff_plain * fuzz, eff_plain)
}

/// Single partition leaf pricing output (`LeafPrice` in `src/agg/plan/part_price.c`).
#[derive(Copy, Clone, Default, PartialEq, Debug)]
pub struct PartitionLeafPrice {
    pub fixed: f64,
    pub open: f64,
    pub run: f64,
    pub emit: f64,
    pub alone: f64,
    pub rows: f64,
    pub tuples: f64,
}

/// Combined partitioned scan price (`sum_leaves` in `src/agg/plan/part_price.c`).
#[derive(Copy, Clone, Default, PartialEq, Debug)]
pub struct PartitionedPrice {
    pub startup: f64,
    pub total: f64,
    pub rows: f64,
    pub used_template: bool,
}

/// Prices a partitioned scan, sampling `(min, median, max)` partitions when
/// `leaves.len() > 8` and `all_alike` is true.
pub fn price_partitioned_scan(
    leaves: &[PartitionLeafPrice],
    all_alike: bool,
    start_prune_share: Option<f64>,
    params: &PgCostParams,
) -> PartitionedPrice {
    if leaves.is_empty() {
        return PartitionedPrice::default();
    }
    let part_open = SIFT_OPEN_PART_OPS * params.cpu_operator_cost;
    let delta_open = (SIFT_OPEN_PART_OPS - SIFT_OPEN_OPS) * params.cpu_operator_cost;

    let mut sum_open = 0.0;
    let mut sum_total = 0.0;
    let mut sum_rows = 0.0;
    let mut max_alone = 0.0f64;
    let mut max_emit = 0.0f64;

    let mut add_leaf = |lp: &PartitionLeafPrice, fixed: f64, var: f64| {
        let open = (lp.fixed + delta_open) * fixed;
        sum_open += open + (lp.open - lp.fixed) * var;
        sum_total += open + (lp.run - lp.fixed - lp.emit) * var;
        sum_rows += lp.rows * var;
        max_alone = max_alone.max(lp.alone);
        max_emit = max_emit.max(lp.emit);
    };

    let used_template = leaves.len() > TEMPLATE_MIN_PARTS && all_alike;
    if used_template {
        let mut order: Vec<usize> = (0..leaves.len()).collect();
        order.sort_by(|&a, &b| leaves[a].tuples.total_cmp(&leaves[b].tuples));
        let n = leaves.len();
        let picks = [order[0], order[n / 2], order[n - 1]];
        let total_tuples: f64 = leaves.iter().map(|l| l.tuples.max(0.0)).sum();
        let sampled_tuples: f64 = picks.iter().map(|&i| leaves[i].tuples.max(0.0)).sum();
        let fixed_w = (n as f64) / (TEMPLATE_SAMPLES as f64);
        let var_w = if sampled_tuples > 0.0 {
            total_tuples / sampled_tuples
        } else {
            fixed_w
        };
        for &idx in &picks {
            add_leaf(&leaves[idx], fixed_w, var_w);
        }
    } else {
        for lp in leaves {
            add_leaf(lp, 1.0, 1.0);
        }
    }

    if let Some(share) = start_prune_share {
        let s = share.clamp(0.0, 1.0);
        sum_open *= s;
        sum_total *= s;
        sum_rows *= s;
    }

    PartitionedPrice {
        startup: sum_open + max_alone - part_open,
        total: sum_total + max_alone - part_open + max_emit,
        rows: sum_rows,
        used_template,
    }
}
