#![forbid(unsafe_code)]

//! Shared `sift_table` index-fetch cost pricing helper (`src/table/fetch_price.{h,c}`).

/// Microseconds represented by 1.0 planner cost unit (`SIFT_TBL_COST_UNIT_US`).
pub const SIFT_TBL_COST_UNIT_US: f64 = 10.0;

/// PostgreSQL `clamp_row_est`: returns at least `1.0`, rounding finite values above `1.0`.
#[inline]
pub fn clamp_row_est(nrows: f64) -> f64 {
    if !nrows.is_finite() || nrows <= 1.0 {
        1.0
    } else {
        nrows.round()
    }
}
