use crate::vexpr::ordered_set_scan::osa_round_pair;
use sift_agg_group::osa::{pct_cont_positions, pct_disc_position};
use sift_pg_core::sys::crt::osa_order::{osa_lerp, osa_prop};
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pct_positions(fraction: f64, n: i64, lo: *mut i64, hi: *mut i64) {
    let (l, h) = pct_cont_positions(fraction, n.max(1) as usize);
    unsafe {
        *lo = l as i64;
        *hi = h as i64;
    }
}
pub extern "C" fn sift_agg_pct_disc_pos(fraction: f64, n: i64) -> i64 {
    pct_disc_position(fraction, n.max(1) as usize) as i64
}
pub extern "C" fn sift_agg_pct_interpolate(
    fraction: f64,
    n: i64,
    lo: i64,
    hi: i64,
    first: f64,
    second: f64,
) -> f64 {
    if lo == hi {
        return first;
    }
    let (prop_fused, lerp_fused) = osa_round_pair(false);
    let prop = osa_prop(fraction, n, lo, prop_fused);
    osa_lerp(first, second, prop, lerp_fused)
}
