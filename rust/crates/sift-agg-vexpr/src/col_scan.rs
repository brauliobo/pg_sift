//! Safe columnar scan (`Sift Scan`) opfamily clause classification, cost calculation,
//! and batch row-selection helpers moved out of `src/agg/col_scan.c`.
//!
//! 100% `#![forbid(unsafe_code)]`.

pub(crate) const SIFT_HEAP_VISIT_OPS: f64 = 7.0;

/// Checks whether a base relation is eligible for `Sift Scan` (`sift_agg_col_scan_rel_paths`).
#[inline]
pub fn col_scan_rel_eligible(
    enable_agg: bool,
    enable_col_scan: bool,
    enable_indexscan: bool,
    planning_without: bool,
    is_rte_rel: bool,
    is_baserel: bool,
    has_quals: bool,
    has_rowmarks: bool,
    is_result_rel: bool,
    has_upper_ops: bool,
    base_rel_ok: bool,
    reads_sys_col: bool,
) -> bool {
    enable_agg
        && enable_col_scan
        && enable_indexscan
        && !planning_without
        && is_rte_rel
        && is_baserel
        && has_quals
        && !has_rowmarks
        && !is_result_rel
        && !has_upper_ops
        && base_rel_ok
        && !reads_sys_col
}

/// Computes heap fetch cost for non-covering `Sift Scan` (`col_scan_fetch_cost`).
#[inline]
pub fn col_scan_fetch_cost(
    rows: f64,
    pages: f64,
    fetch_cost: f64,
    cold_share: f64,
    spc_random: f64,
    cpu_operator_cost: f64,
) -> f64 {
    rows * (fetch_cost + SIFT_HEAP_VISIT_OPS * cpu_operator_cost) + cold_share * rows.min(pages.max(1.0)) * spc_random
}

/// Computes `(startup, total)` path costs for a covering or heap-fetching `Sift Scan`.
#[inline]
pub fn col_scan_path_costs(
    cover: bool,
    open: f64,
    scan: f64,
    target_startup: f64,
    target_per_tuple: f64,
    qual_startup: f64,
    qual_per_tuple: f64,
    cpu_tuple_cost: f64,
    rows: f64,
    pushed_rows: f64,
    fetch_cost: f64,
) -> (f64, f64) {
    let startup = open + target_startup + qual_startup;
    let total = if cover {
        scan + target_startup + qual_startup + (cpu_tuple_cost + target_per_tuple + qual_per_tuple) * rows
    } else {
        scan + fetch_cost
            + target_startup
            + qual_startup
            + (cpu_tuple_cost + target_per_tuple) * rows
            + qual_per_tuple * pushed_rows
    };
    (startup, total)
}
