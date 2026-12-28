//! exact analytical cost, pricing, read, and cardinality helpers
//! replacing `src/agg/cost/{spill,preagg,lookup_guess,key_share,cost,price,read,card}.c`.

use sift_abi::SIFT_RS_BLCKSZ;
use sift_plan_ir::PgCostParams;

use crate::card_stats::card_ndv;
use crate::model::{
    CostInputs, CostPair, SIFT_CACHED_OPEN_OPS, SIFT_COLLATE_CMP_OPS, SIFT_COST_R_BW_CPU,
    SIFT_HEAP_VISIT_OPS, SIFT_IMAGE_INFLATE, SIFT_IN_BITMAP_SPAN, SIFT_IN_LEVEL_OPS,
    SIFT_INDEX_DESCENT_OPS, SIFT_OPEN_F2_PART_OPS, SIFT_OPEN_MAP_OPS, SIFT_OPEN_OPS,
    SIFT_OPEN_PART_OPS, SIFT_SUBSELECT_RUN_OPS, SIFT_TABLE_FETCH_OPS, SIFT_TABLE_VET_OPS,
    cold_share, estimate_cost,
};
use crate::price::{SIFT_AGG_GROUP_HEADROOM, SIFT_AGG_SPILL_ROW_FIXED, SIFT_AGG_SPILL_VALUE_BYTES};

pub(crate) const SIFT_AGG_CARD_TRUST: f64 = 0.5;
pub(crate) const SIFT_TWO_SHARED_SAVINGS_FRAC: f64 = 0.45;
pub(crate) const SIFT_CORR_CLUSTERED: f64 = 0.7;

#[derive(Debug)]
pub struct GroupSpillCostExactArgs<'a0> {
    pub nkeys: i32,
    pub naggs: i32,
    pub slot64_bytes: usize,
    pub acc_bytes: usize,
    pub eff_groups: f64,
    pub rows: f64,
    pub budget_bytes: f64,
    pub params: &'a0 PgCostParams,
}
/// Exact hash-group spill cost matching `src/agg/cost/spill.c`.
pub fn group_spill_cost_exact(
    GroupSpillCostExactArgs {
        nkeys,
        naggs,
        slot64_bytes,
        acc_bytes,
        eff_groups,
        rows,
        budget_bytes,
        params,
    }: GroupSpillCostExactArgs<'_>,
) -> (f64, f64) {
    let per_group = (slot64_bytes as f64)
        + 1.0
        + (nkeys.saturating_sub(1).max(0) as f64) * 8.0
        + (naggs.max(1) as f64) * (acc_bytes as f64);
    let need_bytes = eff_groups * per_group;
    if need_bytes <= budget_bytes || nkeys == 0 {
        return (0.0, need_bytes);
    }
    let held = budget_bytes / (per_group * SIFT_AGG_GROUP_HEADROOM);
    let spilled = if eff_groups > held {
        rows * (1.0 - held / eff_groups)
    } else {
        0.0
    };
    let pages = spilled
        * (SIFT_AGG_SPILL_ROW_FIXED + SIFT_AGG_SPILL_VALUE_BYTES * ((nkeys + naggs) as f64))
        / (SIFT_RS_BLCKSZ as f64);
    let cost = pages * 2.0 * (params.random_page_cost + params.seq_page_cost)
        + spilled * 2.0 * params.cpu_tuple_cost;
    (cost, need_bytes)
}

#[derive(Debug)]
pub struct AggScanCostExactArgs<'a0> {
    pub open: f64,
    pub qual_row: f64,
    pub tuples: f64,
    pub rows: f64,
    pub pages: f64,
    pub f_prune: f64,
    pub row_frac: f64,
    pub groups: f64,
    pub f_join: f64,
    pub ncols_read: i32,
    pub natts: i32,
    pub params: &'a0 PgCostParams,
}
/// Exact Sift aggregate scan cost matching `src/agg/cost/cost.c::sift_agg_scan_cost`.
pub fn agg_scan_cost_exact(
    AggScanCostExactArgs {
        open,
        qual_row,
        tuples,
        rows,
        pages,
        f_prune,
        row_frac,
        groups,
        f_join,
        ncols_read,
        natts,
        params,
    }: AggScanCostExactArgs<'_>,
) -> CostPair {
    let g_rows = (params.granule_rows.max(1)) as f64;
    let rows_kept = tuples * row_frac;
    let stored = tuples - rows_kept;
    let granules = (stored / g_rows).ceil().max(1.0);
    let decoded = stored.max(1.0).min((f_prune * granules).max(1.0) * g_rows) + rows_kept;
    let nc = (ncols_read.max(1)) as f64;
    let na = (natts.max(1)) as f64;
    let costs = CostInputs {
        g_eff: decoded / g_rows,
        b_dec: decoded * nc * 8.0,
        b_io: decoded * pages * (SIFT_RS_BLCKSZ as f64) / tuples.max(1.0) * (nc / na).min(1.0),
        n_groups: groups.max(1.0),
        f_join: if f_join > 1.0 { f_join } else { 1.0 },
        r_bw_cpu: SIFT_COST_R_BW_CPU,
        f_cold: cold_share(pages, params),
        n_ship: 0.0,
        qual_row,
    };
    let sel = (rows.max(1.0) / decoded).min(1.0);
    let fixed = open + rows_kept * SIFT_TABLE_VET_OPS * params.cpu_operator_cost;
    estimate_cost(&costs, params, sel, false, false, fixed, 0)
}

/// Open cost in PG cost units (`sift_agg_open_cost`).
#[inline]
pub fn open_cost_exact(cached: bool, is_map_each: bool, cpu_operator_cost: f64) -> f64 {
    let ops = if cached {
        SIFT_CACHED_OPEN_OPS
    } else if is_map_each {
        SIFT_OPEN_MAP_OPS
    } else {
        SIFT_OPEN_OPS
    };
    ops * cpu_operator_cost
}

/// Single-key NDV from `pg_statistic.stadistinct` (`sift_agg_key_pg_ndv`).
#[inline]
pub fn key_pg_ndv(stadistinct: f64, rows: f64) -> f64 {
    if stadistinct < 0.0 {
        -stadistinct * rows
    } else {
        stadistinct.min(rows)
    }
}

/// Columnar scan savings for a Two-Level Aggregate fusing multiple arms (`sift_agg_two_shared_savings`).
pub fn two_shared_savings(own_costs: &[f64]) -> f64 {
    if own_costs.len() <= 1 {
        return 0.0;
    }
    let mut sum = 0.0;
    let mut min_v = own_costs[0];
    for &c in own_costs {
        sum += c;
        if c < min_v {
            min_v = c;
        }
    }
    (sum - min_v) * SIFT_TWO_SHARED_SAVINGS_FRAC
}

/// Extra floor cost for unindexed dimension scans in Two-Level Aggregates (`sift_agg_two_dim_cost`).
#[inline]
pub fn two_dim_floor_extra(
    parent_pages: f64,
    parent_tuples: f64,
    child_total: f64,
    params: &PgCostParams,
) -> f64 {
    let floor_cost = parent_pages.max(1.0) * params.seq_page_cost
        + parent_tuples * (params.cpu_tuple_cost + params.cpu_operator_cost * 2.0);
    (floor_cost - child_total).max(0.0)
}

/// Yao granule survival probability for a scattered predicate (`yao_share`).
#[inline]
pub(crate) fn yao_share(sel: f64, granule_rows: f64) -> f64 {
    if sel >= 1.0 {
        1.0
    } else {
        -(granule_rows * (-sel).ln_1p()).exp_m1()
    }
}

/// Exact granule share for a single clause given correlation and selectivity (`clause_share`).
#[inline]
pub fn clause_share_exact(sel: f64, corr: f64, granule_rows: f64) -> f64 {
    let alpha = ((corr - SIFT_CORR_CLUSTERED) / (1.0 - SIFT_CORR_CLUSTERED)).clamp(0.0, 1.0);
    alpha * sel + (1.0 - alpha) * yao_share(sel, granule_rows)
}

/// Fraction of sampled granules overlapping TID block range `[lo, hi)` (`tid_share`).
pub fn tid_share_exact(tid_mins: &[u64], tid_maxs: &[u64], lo: u64, hi: u64) -> f64 {
    let n = tid_mins.len().min(tid_maxs.len());
    if n == 0 {
        return -1.0;
    }
    let lo_blk = lo >> 16;
    let hi_blk = if hi > lo { (hi - 1) >> 16 } else { 0 };
    let mut hit = 0u32;
    for i in 0..n {
        if tid_maxs[i] == 0 {
            return -1.0;
        }
        if hi > lo && (tid_maxs[i] >> 16) >= lo_blk && (tid_mins[i] >> 16) <= hi_blk {
            hit += 1;
        }
    }
    (hit as f64) / (n as f64)
}

/// Fraction of virtual blocks covered by TID range `[lo, hi)` (`block_share`).
#[inline]
pub fn block_share_exact(
    nblocks: f64,
    lo: u64,
    hi: u64,
    has_lead_att: bool,
    granule_rows: f64,
) -> f64 {
    let blocks = nblocks.max(1.0);
    let first = (lo >> 16) as f64;
    let last = if hi <= lo {
        -1.0
    } else {
        (((hi - 1) >> 16) as f64).min(blocks - 1.0)
    };
    if last < first {
        return 0.0;
    }
    let frac = (last - first + 1.0) / blocks;
    if !has_lead_att {
        frac
    } else {
        yao_share(frac, granule_rows)
    }
}

/// Per-row decoded array image bytes from `pg_statistic` (`image_bytes`).
#[inline]
pub fn image_bytes_exact(
    stadistinct: f64,
    stawidth: f64,
    total_live_rows: f64,
    total_granules: f64,
) -> f64 {
    let rows = total_live_rows.max(1.0);
    let g_rows = rows / total_granules.max(1.0);
    let raw_ndv = if stadistinct < 0.0 {
        -stadistinct * rows
    } else {
        stadistinct
    };
    SIFT_IMAGE_INFLATE * stawidth * card_ndv(raw_ndv, rows, g_rows) / g_rows
}

/// Share of rows in a granule holding a value not yet seen (`granule_new_share`).
#[inline]
pub fn granule_new_share(ndv: f64, granule_rows: f64) -> f64 {
    ndv * -(-granule_rows / ndv.max(1.0)).exp_m1() / granule_rows
}

/// Operator count for an integer IN-list test (`in_test_ops`).
#[inline]
pub fn in_test_ops_exact(
    n: f64,
    has_col: bool,
    min_i64: i64,
    max_i64: i64,
    zone_overlap_ratio: f64,
    total_granules: f64,
) -> f64 {
    if n <= 1.0 {
        return 0.0;
    }
    if has_col {
        let span = (max_i64 as f64) - (min_i64 as f64);
        let overlap = zone_overlap_ratio.max(1.0 / total_granules.max(1.0));
        if span * overlap < SIFT_IN_BITMAP_SPAN {
            return 1.0;
        }
    }
    SIFT_IN_LEVEL_OPS * (n + 1.0).log2()
}

/// Exact open cost across F2 parts (`open_parts_cost`).
#[inline]
pub fn parts_open_cost_exact(
    base: f64,
    parts: f64,
    table_rows: f64,
    granule_rows: f64,
    cpu_operator_cost: f64,
) -> f64 {
    let full = (table_rows / granule_rows.max(1.0)).ceil().max(1.0);
    base + (parts.min(full) * SIFT_OPEN_PART_OPS + (parts - full).max(0.0) * SIFT_OPEN_F2_PART_OPS)
        * cpu_operator_cost
}

/// Pre-aggregate scaling factor applied to `f_prune` and `surv` (`sift_agg_agg_price`).
#[inline]
pub fn preagg_scale_exact(answered: f64, g_cells: f64, g_rows: f64) -> f64 {
    let cell_share = (g_cells / g_rows.max(1.0)).min(1.0);
    1.0 - answered + answered * cell_share
}

#[derive(Debug)]
pub struct ScanInputsExactArgs<'a0> {
    pub table_rows: f64,
    pub f_prune: f64,
    pub surv: f64,
    pub filter_row: f64,
    pub measure_row: f64,
    pub filter_io_row: f64,
    pub measure_io_row: f64,
    pub pages: f64,
    pub params: &'a0 PgCostParams,
}
/// Builds `CostInputs` from extracted `ScanBytes` (`scan_inputs`).
pub fn scan_inputs_exact(
    ScanInputsExactArgs {
        table_rows,
        f_prune,
        surv,
        filter_row,
        measure_row,
        filter_io_row,
        measure_io_row,
        pages,
        params,
    }: ScanInputsExactArgs<'_>,
) -> CostInputs {
    let g_rows = (params.granule_rows.max(1)) as f64;
    let decoded = table_rows.min((f_prune * table_rows).max(surv));
    CostInputs {
        g_eff: decoded / g_rows,
        b_dec: decoded * filter_row + surv * measure_row,
        b_io: decoded * filter_io_row + surv * measure_io_row,
        n_groups: 1.0,
        f_join: 1.0,
        r_bw_cpu: SIFT_COST_R_BW_CPU,
        f_cold: cold_share(pages, params),
        n_ship: 0.0,
        qual_row: 0.0,
    }
}

/// Per-row PG qual excess cost (`pg_qual_rows_cost`).
#[inline]
pub fn pg_qual_rows_cost_exact(sel: f64, pg_sel: f64, ops: f64, cpu_operator_cost: f64) -> f64 {
    (sel / pg_sel.max(sel)).min(1.0) * ops * cpu_operator_cost
}

/// Row fetch cost for table vs index (`sift_agg_fetch_cost`).
#[inline]
pub fn fetch_cost_exact(is_table: bool, params: &PgCostParams) -> f64 {
    if is_table {
        SIFT_TABLE_FETCH_OPS * params.cpu_operator_cost
    } else {
        params.cpu_tuple_cost
    }
}

/// Cached relation sequential read cost (`sift_agg_rel_read_cost`).
#[inline]
pub fn rel_read_cost_exact(
    pages: f64,
    spc_seq: f64,
    restrict_startup: f64,
    tuples: f64,
    restrict_per_tuple: f64,
    params: &PgCostParams,
) -> f64 {
    cold_share(pages, params) * pages * spc_seq
        + restrict_startup
        + tuples * (params.cpu_tuple_cost + restrict_per_tuple)
}

/// Scales a cost discount proportionally (`scale_discount`).
#[inline]
pub fn scale_discount_exact(total: f64, sum: f64, disc: f64) -> f64 {
    let d = if total < sum && sum > 0.0 {
        disc * (total / sum)
    } else {
        disc
    };
    (total - d).max(0.0)
}

/// Cold sequential-scan discount (`seq_cold_discount`).
#[inline]
pub(crate) fn seq_cold_discount_exact(pages: f64, spc_seq: f64, params: &PgCostParams) -> f64 {
    (1.0 - cold_share(pages, params)) * pages * spc_seq
}

/// Non-C collation comparison ops across a B-tree descent (`collate_ops`).
#[inline]
pub fn collate_ops_exact(non_c_coll: bool, tuples: f64) -> f64 {
    if non_c_coll {
        tuples.max(2.0).log2().ceil() * SIFT_COLLATE_CMP_OPS
    } else {
        0.0
    }
}

/// Cached B-tree index probe cost (`cached_probe_cost`).
#[inline]
pub fn cached_probe_cost_exact(
    pages: f64,
    rows: f64,
    descents: f64,
    raw_cost: f64,
    extra_ops: f64,
    per_row_qual: f64,
    params: &PgCostParams,
) -> f64 {
    let cpu = (descents * (SIFT_INDEX_DESCENT_OPS + extra_ops)
        + rows.min(pages.max(1.0)) * SIFT_HEAP_VISIT_OPS)
        * params.cpu_operator_cost
        + rows * (params.cpu_index_tuple_cost + params.cpu_tuple_cost + per_row_qual);
    cpu + cold_share(pages, params) * raw_cost
}

#[derive(Debug)]
pub struct NativeBtreeReadCostExactArgs<'a0> {
    pub best: f64,
    pub rows: f64,
    pub rel_pages: f64,
    pub pages_fetched: f64,
    pub spc_random: f64,
    pub extra_ops: f64,
    pub per_row_qual: f64,
    pub params: &'a0 PgCostParams,
}
/// Native B-tree read cost (`sift_agg_native_read_cost`).
#[inline]
pub fn native_btree_read_cost_exact(
    NativeBtreeReadCostExactArgs {
        best,
        rows,
        rel_pages,
        pages_fetched,
        spc_random,
        extra_ops,
        per_row_qual,
        params,
    }: NativeBtreeReadCostExactArgs<'_>,
) -> f64 {
    let cpu = ((SIFT_INDEX_DESCENT_OPS + extra_ops)
        + rows.min(rel_pages.max(1.0)) * SIFT_HEAP_VISIT_OPS)
        * params.cpu_operator_cost
        + rows * (params.cpu_index_tuple_cost + params.cpu_tuple_cost + per_row_qual);
    best.min(cpu + pages_fetched * spc_random)
}

/// Whether a dimension relation is too large relative to the fact table to discount (`dim_price`).
#[inline]
pub fn dim_size_exceeds_fact(
    rel_pages: f64,
    rel_tuples: f64,
    fact_pages: f64,
    fact_tuples: f64,
    rel_scannable: bool,
) -> bool {
    (fact_pages > 0.0
        && rel_pages > fact_pages * 2.0
        && (rel_scannable || (fact_tuples > 0.0 && rel_tuples > fact_tuples)))
        || (fact_tuples > 0.0
            && (rel_tuples > fact_tuples * 2.0 || (rel_tuples > fact_tuples && rel_scannable)))
}

#[derive(Debug)]
pub struct DimSeqCostExactArgs<'a0> {
    pub total_cost: f64,
    pub startup_cost: f64,
    pub tuples: f64,
    pub per_tuple: f64,
    pub pages: f64,
    pub spc_seq: f64,
    pub div: f64,
    pub params: &'a0 PgCostParams,
}
/// Discounted sequential-scan dimension price (`dim_price` seqscan arm).
#[inline]
pub fn dim_seq_cost_exact(
    DimSeqCostExactArgs {
        total_cost,
        startup_cost,
        tuples,
        per_tuple,
        pages,
        spc_seq,
        div,
        params,
    }: DimSeqCostExactArgs<'_>,
) -> f64 {
    let cpu = (params.cpu_tuple_cost + per_tuple) * tuples / div;
    let io = (total_cost - startup_cost - cpu).max(0.0);
    let disc = (seq_cold_discount_exact(pages, spc_seq, params) / div).min(io);
    (total_cost - disc).max(0.0)
}

#[derive(Debug)]
pub struct PlanCachedProbeCostExactArgs<'a0> {
    pub pages: f64,
    pub fetch_rows: f64,
    pub scan_total: f64,
    pub per_row_qual: f64,
    pub reltuples: f64,
    pub spc_random: f64,
    pub is_wrapped: bool,
    pub params: &'a0 PgCostParams,
}
/// Finished-plan cached probe run cost (`plan_cached_probe_run_cost`).
#[inline]
pub fn plan_cached_probe_cost_exact(
    PlanCachedProbeCostExactArgs {
        pages,
        fetch_rows,
        scan_total,
        per_row_qual,
        reltuples,
        spc_random,
        is_wrapped,
        params,
    }: PlanCachedProbeCostExactArgs<'_>,
) -> f64 {
    let mut probe = cached_probe_cost_exact(
        pages,
        fetch_rows,
        1.0,
        scan_total,
        0.0,
        per_row_qual,
        params,
    );
    if reltuples > 0.0 && fetch_rows > 0.0 {
        let extra_io = pages.min(pages * (fetch_rows / reltuples)) * spc_random;
        probe = (probe + extra_io).min(scan_total);
    }
    if is_wrapped {
        probe += SIFT_SUBSELECT_RUN_OPS * params.cpu_operator_cost;
    }
    probe
}

/// Rounded integer bound for comparing an integer column against a floating/numeric constant (`real_pred`).
///
/// `op_code`: `0 = '='`, `1 = '<'`, `2 = '<='`, `3 = '>'`, `4 = '>='`.
/// Returns `(adjusted_op_code, bound_i64, keep_flipped)` or `None` if not representable.
pub fn card_real_pred_bound(c: f64, op_code: u8, swapped: bool) -> Option<(u8, i64, bool)> {
    const MAX_EXACT_F64_INT: f64 = 9_007_199_254_740_992.0; // 1 << 53
    if c.is_nan() || c.abs() >= MAX_EXACT_F64_INT {
        return None;
    }
    if c == c.floor() {
        return Some((op_code, c as i64, swapped));
    }
    match op_code {
        1 | 2 => {
            // < or <=
            let adj_op = if swapped { 4 } else { 2 }; // >= vs <=
            let val = if swapped {
                c.ceil() as i64
            } else {
                c.floor() as i64
            };
            Some((adj_op, val, false))
        }
        3 | 4 => {
            // > or >=
            let adj_op = if swapped { 2 } else { 4 }; // <= vs >=
            let val = if swapped {
                c.floor() as i64
            } else {
                c.ceil() as i64
            };
            Some((adj_op, val, false))
        }
        _ => None,
    }
}

/// Whether a cardinality estimate should replace PostgreSQL's `rel->rows` (`card_rel_apply`).
#[inline]
pub fn card_rel_should_apply(
    confidence: f64,
    exact_zero: bool,
    rel_tuples: f64,
    npreds: u32,
    rel_rows: f64,
    est_rows: f64,
) -> bool {
    if confidence < SIFT_AGG_CARD_TRUST {
        return false;
    }
    !(!exact_zero
        && rel_tuples > 0.0
        && npreds == 1
        && rel_rows > 0.0
        && est_rows >= rel_rows * 0.65
        && est_rows <= rel_rows * 1.55)
}

/// Shape-based granule prune factor for an ordering/equality clause (`sift_agg_card_shape_prune`).
#[inline]
pub fn card_shape_prune_factor(sel: f64, zone_overlap_ratio: f64, total_granules: f64) -> f64 {
    (sel + zone_overlap_ratio.max(1.0 / total_granules.max(1.0))).min(1.0)
}

/// Distinct modulo-key group cap (`modulo_groups`).
#[inline]
pub fn card_modulo_groups(
    values: f64,
    rows: f64,
    has_range: bool,
    min_i64: i64,
    divisor: i64,
) -> f64 {
    let base = if values >= 0.0 { values } else { rows };
    let abs_m = (divisor as f64).abs();
    let cap = if has_range && min_i64 >= 0 {
        abs_m
    } else {
        2.0 * abs_m - 1.0
    };
    base.min(cap)
}

/// Whether PG's own statistics are fresh enough to prefer PG's multi-key group estimate (`mstats_pg_fresh`).
pub fn card_mstats_pg_fresh(
    rel_tuples: f64,
    total_live_rows: u64,
    d_est: &[f64],
    pg_est: &[f64],
) -> bool {
    if d_est.is_empty() || d_est.len() != pg_est.len() || rel_tuples <= 0.0 || total_live_rows == 0
    {
        return false;
    }
    let live = total_live_rows as f64;
    if rel_tuples < live * 0.5 || rel_tuples > live * 2.0 {
        return false;
    }
    for (&d, &pg) in d_est.iter().zip(pg_est.iter()) {
        if pg < d * 0.5 || pg > d * 2.0 {
            return false;
        }
    }
    true
}
