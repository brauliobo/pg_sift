use sift_col_am::osa::{osa_lerp as osa_lerp_impl, osa_prop as osa_prop_impl};

/* ---- 3. agg/osa/round.h ---- */
pub fn osa_prop(frac: f64, n: i64, first: i64, fused: bool) -> f64 {
    osa_prop_impl(frac, n, first, fused)
}
pub fn osa_lerp(lo: f64, hi: f64, prop: f64, fused: bool) -> f64 {
    osa_lerp_impl(lo, hi, prop, fused)
}
