//! Pure-Rust analytical planner costing and limit/threshold formulas for F2
//! `agg/part_prune`, `agg/plan/topn_rows`, `agg/plan/rewrite_topk`, and `agg/plan/adaptive_keys`.

pub const SIFT_ROWS_TOTALS: u8 = 1 << 0;
pub const SIFT_ROWS_DERIVED: u8 = 1 << 1;
pub const SIFT_ROWS_STAR: u8 = 1 << 2;
pub const SIFT_ROWS_TEXT: u8 = 1 << 3;

/// Computes estimated surviving partition share at scan start (`sift_agg_part_prune_start_share`).
#[inline]
pub fn part_prune_start_share(
    has_start: bool,
    nparts: i32,
    all_equal: bool,
    has_array: bool,
    est_arr_len: f64,
    default_ineq_sel: f64,
) -> f64 {
    if !has_start {
        return 1.0;
    }
    let one = 1.0 / f64::from(nparts.max(1));
    if !all_equal {
        return default_ineq_sel.max(one);
    }
    if !has_array {
        one
    } else {
        1.0 - (1.0 - one).powf(est_arr_len.max(1.0))
    }
}

/// Computes `limit + offset` with overflow checking for Top-K / locked-limit plans.
#[inline]
pub fn topk_limit_plus_offset(limit: i64, offset: i64, max_k: i64) -> u32 {
    if limit < 1 || offset < 0 {
        return 0;
    }
    match limit.checked_add(offset) {
        Some(sum) if sum <= max_k => sum as u32,
        _ => 0,
    }
}

/// Returns true when forced-agg mode should skip a dominated custom path (`sift_agg_topk_paths`).
#[inline]
pub fn topk_path_force_skip(force: bool, total_cost: f64, cheapest_custom: f64) -> bool {
    force && total_cost > cheapest_custom * 1.01
}

/// Computes required `SiftOrderOps.rows_serves` capability bitmask (`topn_rows.c`).
#[inline]
pub const fn rows_served_asks(naggs: i32, nderive: i32, has_ext: bool, has_text: bool) -> u8 {
    let mut asks = 0u8;
    if naggs > 0 {
        asks |= SIFT_ROWS_TOTALS;
    }
    if nderive > 0 {
        asks |= SIFT_ROWS_DERIVED;
    }
    if has_ext {
        asks |= SIFT_ROWS_STAR;
    }
    if has_text {
        asks |= SIFT_ROWS_TEXT;
    }
    asks
}

#[derive(Debug)]
pub struct RowsIndexWalkCostArgs {
    pub walked: f64,
    pub tuples: f64,
    pub rel_rows: f64,
    pub open_cost: f64,
    pub base_scan_cost: f64,
    pub heap_fetch_cost: f64,
    pub can_walk: bool,
    pub open_part_ops: f64,
    pub cpu_op_cost: f64,
}
/// Computes fed rows and adjusted scan cost for `sift_agg_rows_index_price`.
/// Returns `(fed_rows, scan_cost_out, walks)`.
#[inline]
pub fn rows_index_walk_cost(
    RowsIndexWalkCostArgs {
        walked,
        tuples,
        rel_rows,
        open_cost,
        base_scan_cost,
        heap_fetch_cost,
        can_walk,
        open_part_ops,
        cpu_op_cost,
    }: RowsIndexWalkCostArgs,
) -> (f64, f64, bool) {
    let walks = walked >= 0.0;
    let fed = if walks { walked.min(tuples) } else { rel_rows };
    let mut scan = if walks {
        open_cost + heap_fetch_cost
    } else {
        base_scan_cost
    };
    if can_walk {
        scan += open_part_ops * cpu_op_cost;
    }
    (fed, scan, walks)
}

/// Returns true if row Top-N should be skipped because `k - offset >= rel_rows` above `topk_limit`.
#[inline]
pub fn rows_limit_skip_check(
    k: u32,
    rows_all: u32,
    topk_limit: u32,
    limit_minus_offset: f64,
    rel_rows: f64,
    has_window_funcs: bool,
) -> bool {
    k != rows_all && k > topk_limit && limit_minus_offset >= rel_rows && !has_window_funcs
}
