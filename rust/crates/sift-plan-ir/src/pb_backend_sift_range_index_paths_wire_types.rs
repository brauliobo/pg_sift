//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-agg-plan` (`#![forbid(unsafe_code)]`).

#[derive(Debug, Default)]
pub struct CostSettingsResult {
    pub slot64_bytes: u64,
    pub acc_bytes: u64,
    pub relid: u64,
    pub is_table: u64,
    pub keys: i64,
    pub aggregates: i64,
    pub hash_limit: f64,
}

#[derive(Debug, Default)]
pub struct ColumnEstimateResult {
    pub kind: u64,
    pub default_estimate: u64,
    pub distinct: f64,
    pub width: f64,
}

#[derive(Debug, Default)]
pub struct JsonLeafResult {
    pub is_json: u64,
    pub leaf: i64,
    pub weight: f64,
}
