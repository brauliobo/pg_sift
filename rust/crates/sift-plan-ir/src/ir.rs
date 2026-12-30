/// Pre-extracted `pg_statistic` summary for a single column (zero syscache in Rust).
#[derive(Clone, Default, PartialEq, Debug)]
pub struct PgColStatIr {
    pub attno: i16,
    pub is_default: bool,
    pub is_unique: bool,
    pub null_frac: f64,
    pub ndistinct: f64,
    pub correlation: f64,
    pub avg_width: i32,
    pub mcv_freqs: Vec<f64>,
    pub mcv_i64: Vec<i64>,
    pub hist_min: Option<i64>,
    pub hist_max: Option<i64>,
}
