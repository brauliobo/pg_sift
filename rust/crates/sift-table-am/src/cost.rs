#![forbid(unsafe_code)]

//! Shared `sift_table` index-fetch cost pricing helper (`src/table/fetch_price.{h,c}`).

/// Microseconds represented by 1.0 planner cost unit (`SIFT_TBL_COST_UNIT_US`).
pub const SIFT_TBL_COST_UNIT_US: f64 = 10.0;

/// Planner index cost estimate (`amcostestimate` outputs).
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct IndexCostEstimate {
    pub startup: f64,
    pub total: f64,
    pub selectivity: f64,
    pub correlation: f64,
    pub pages: f64,
}

/// PostgreSQL `clamp_row_est`: returns at least `1.0`, rounding finite values above `1.0`.
#[inline]
pub fn clamp_row_est(nrows: f64) -> f64 {
    if !nrows.is_finite() || nrows <= 1.0 {
        1.0
    } else {
        nrows.round()
    }
}

/// Combines an index AM's base cost estimate with the table fetch price of the
/// rows retrieved (`sift_tbl_priced_index_cost` in `src/table/fetch_price.c`).
pub fn priced_index_cost<F>(
    mut base: IndexCostEstimate,
    table_tuples: f64,
    price_fn: F,
) -> IndexCostEstimate
where
    F: FnOnce(f64, f64) -> f64,
{
    let rows = clamp_row_est(base.selectivity * table_tuples);
    base.total += price_fn(rows, base.correlation).max(0.0);
    base
}

/// Parameters for estimating the table-fetch cost of retrieving `rows` from a
/// columnar `sift_table` given index order `correlation` in `[-1.0, 1.0]`.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct TableFetchModel {
    /// Rows per columnar granule / unit (e.g. `8192`).
    pub granule_rows: f64,
    /// Total granules in the table.
    pub total_granules: f64,
    /// Microseconds to decode one granule header/columns.
    pub per_granule_us: f64,
    /// Microseconds per fetched row within a decoded granule.
    pub per_row_us: f64,
    /// True when the scan is Index-Only (no table fetch needed).
    pub is_index_only: bool,
}

impl Default for TableFetchModel {
    fn default() -> Self {
        Self {
            granule_rows: 8192.0,
            total_granules: 1.0,
            per_granule_us: 120.0,
            per_row_us: 1.5,
            is_index_only: false,
        }
    }
}

/// Estimates table fetch price in PostgreSQL cost units (`us / SIFT_TBL_COST_UNIT_US`).
///
/// Interpolates between sequential granule touches (`|correlation| == 1.0`) and
/// Mackert-Lohman / random granule touches (`correlation == 0.0`).
pub fn estimate_table_fetch_price(model: &TableFetchModel, rows: f64, correlation: f64) -> f64 {
    if model.is_index_only || !rows.is_finite() || rows <= 0.0 {
        return 0.0;
    }
    let rows = clamp_row_est(rows);
    let gran_rows = model.granule_rows.max(1.0);
    let total_gran = model.total_granules.max(1.0);
    let corr = correlation.clamp(-1.0, 1.0).abs();

    let seq_granules = (rows / gran_rows).ceil().min(total_gran);
    // Random touches across `total_gran` granules: expected distinct granules touched
    // is `G * (1 - (1 - 1/G)^rows)`, bounded by `min(rows, total_gran)`.
    let rand_granules = if total_gran <= 1.0 {
        1.0
    } else {
        (total_gran * (1.0 - (1.0 - 1.0 / total_gran).powf(rows))).clamp(1.0, rows.min(total_gran))
    };
    let granules = seq_granules * corr + rand_granules * (1.0 - corr);
    let total_us = granules * model.per_granule_us.max(0.0) + rows * model.per_row_us.max(0.0);
    total_us / SIFT_TBL_COST_UNIT_US
}
