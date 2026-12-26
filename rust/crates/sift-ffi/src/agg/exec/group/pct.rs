//! Live C-ABI replacement for `src/agg/pct.c` math helpers (`sift-agg-group::osa`).

use crate::r3_core_ffi::osa_order_ffi::{osa_lerp, osa_prop};
use sift_agg_group::osa::{pct_cont_positions, pct_disc_position};

/// C-ABI mirror of `OsaRound` (`src/agg/osa/round.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct COsaRound {
    pub prop: bool,
    pub lerp: bool,
}

use crate::agg::exec::vexpr::host_ext::osa_round_pair;

/// Computes the lower and upper 0-based ranks for `percentile_cont`.
///
/// # Safety
/// `lo` and `hi` must be valid writable pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pct_positions(fraction: f64, n: i64, lo: *mut i64, hi: *mut i64) {
    let (l, h) = pct_cont_positions(fraction, n.max(1) as usize);
    // SAFETY: `lo` and `hi` are valid writable pointers.
    unsafe {
        *lo = l as i64;
        *hi = h as i64;
    }
}

/// Computes the 0-based rank for `percentile_disc`.
pub extern "C" fn sift_agg_pct_disc_pos(fraction: f64, n: i64) -> i64 {
    pct_disc_position(fraction, n.max(1) as usize) as i64
}

/// Interpolates between `first` and `second` matching the PostgreSQL server rounding mode.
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
