//! Pure Format 1 index-scan cost combination & range intersection math (`#![forbid(unsafe_code)]`).

pub const COL_SCAN_FIXED: f64 = 24.0;
pub const COL_SCAN_FIXED_TID: f64 = 12.0;
pub const COL_SCAN_WALK: f64 = 0.03;
pub const COL_SCAN_WORD: f64 = 0.002;
pub const COL_SCAN_PROBE: f64 = 4.0;
pub const COL_SCAN_UNIT: f64 = 22.0;
pub const COL_SCAN_UNIT_RESCAN: f64 = 5.0;
pub const COL_SCAN_UNIT_PAGES: f64 = 3.0;
pub const COL_SCAN_KEY: f64 = 20.0;
pub const COL_SCAN_KEY_UNITS: f64 = 8.0;
pub const COL_SCAN_FETCH: f64 = 0.5;
pub const COL_SCAN_FETCH_ROW: f64 = 0.1;
pub const COL_SCAN_IOS_PROBE: f64 = 15.0;
pub const COL_SCAN_EMIT: f64 = 0.01;
pub const COL_SCAN_EMIT_IOS: f64 = 0.055;
pub const COL_SCAN_EMIT_IOS_COL: f64 = 0.001;
pub const COL_SCAN_EMIT_IOS_VAR: f64 = 0.06;

#[allow(clippy::too_many_arguments)]
pub fn combine_scan_cost(
    units: f64,
    kept: f64,
    nprobes: i32,
    tid: f64,
    extra: f64,
    idx_rows: f64,
    rel_tuples: f64,
    index_pages: f64,
    num_sa_scans: f64,
    redundant: f64,
    loop_count: f64,
    row_cost: f64,
    scale: f64,
    seq_page_cost: f64,
    cpu_tuple_cost: f64,
    cpu_index_tuple_cost: f64,
    is_index_scan: bool,
    is_index_only: bool,
    nkeycolumns: i32,
    ios_var_cols: i32,
    rescan: f64,
) -> (f64, f64) {
    let kept_units = kept * units;
    let repeat = loop_count.max(1.0);
    let startup_core = COL_SCAN_FIXED
        - (if nprobes > 0 { tid } else { 0.0 }) * (COL_SCAN_FIXED - COL_SCAN_FIXED_TID)
        + if nprobes > 0 {
            nprobes as f64 * COL_SCAN_PROBE + kept_units * COL_SCAN_WORD
        } else {
            units * COL_SCAN_WALK
        };
    let startup = scale * (startup_core / repeat + extra);
    let unit_read_scale = if nprobes > 0 { 1.0 - tid } else { 1.0 };
    let unit_cpu = if repeat > 1.0 {
        kept_units.min(1.0) * COL_SCAN_UNIT_RESCAN + (kept_units - 1.0).max(0.0) * COL_SCAN_UNIT
    } else {
        kept_units * COL_SCAN_UNIT
    };
    let unit_io =
        kept_units * COL_SCAN_UNIT_PAGES.min((index_pages / units).max(1.0)) * seq_page_cost;
    let filter_rows = if nprobes > 0 {
        idx_rows * (1.0 - tid)
    } else {
        kept * rel_tuples
    };
    let sa_term = if nprobes == 0 || extra > 0.0 {
        (num_sa_scans / redundant - 1.0).max(0.0)
            * COL_SCAN_KEY
            * (kept_units / COL_SCAN_KEY_UNITS).min(1.0)
            * scale
    } else {
        0.0
    };
    let fetch_term = if is_index_scan {
        idx_rows
            * (if repeat > 1.0 {
                COL_SCAN_FETCH
            } else {
                COL_SCAN_FETCH_ROW
            })
            * scale
    } else if repeat > 1.0 {
        COL_SCAN_IOS_PROBE * scale
    } else {
        0.0
    };
    let emit_per_row = if is_index_only {
        COL_SCAN_EMIT_IOS
            + COL_SCAN_EMIT_IOS_COL * nkeycolumns as f64
            + COL_SCAN_EMIT_IOS_VAR * ios_var_cols as f64
    } else {
        COL_SCAN_EMIT
    };
    let total = startup
        + unit_read_scale * (scale * unit_cpu + unit_io)
        + filter_rows * row_cost * scale
        + sa_term
        + index_pages * cpu_tuple_cost / repeat
        + fetch_term
        + idx_rows * (scale * emit_per_row + cpu_index_tuple_cost);
    (startup, total.max(rescan))
}

/// Returns whether a zone `[zlo, zhi]` intersects `[lo, hi]` and, if provided,
/// at least one element of the sorted `set`.
pub fn range_meets_i64(lo: i64, hi: i64, set: Option<&[i64]>, zlo: i64, zhi: i64) -> bool {
    if zlo > zhi || zhi < lo || zlo > hi {
        return false;
    }
    match set {
        None => true,
        Some(s) => {
            if s.is_empty() {
                return false;
            }
            let idx = s.partition_point(|&v| v < zlo);
            idx < s.len() && s[idx] <= zhi
        }
    }
}
