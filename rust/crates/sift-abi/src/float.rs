//! PostgreSQL `float8` order (`sift_f8_cmp` in `src/core/cachebudget.h`).

use core::cmp::Ordering;

/// A NaN is above every number, `+Infinity` included, and equals a NaN; `-0.0` equals `0.0`.
#[inline]
pub fn f8_order(a: f64, b: f64) -> Ordering {
    a.partial_cmp(&b)
        .unwrap_or_else(|| a.is_nan().cmp(&b.is_nan()))
}

/// `f8_order` as the -1, 0 or 1 that the C comparators return.
#[inline]
pub fn f8_cmp(a: f64, b: f64) -> i32 {
    f8_order(a, b) as i32
}

/// Maps an IEEE 754 `f64` to an order-preserving `i64` in PostgreSQL sort order:
/// `-Infinity < finite numbers < +Infinity < NaN`, with `-0.0 == +0.0`.
#[inline]
pub fn f64_order_i64(d: f64) -> i64 {
    if d.is_nan() {
        return i64::MAX;
    }
    let norm = if d == 0.0 { 0.0 } else { d };
    let s = norm.to_bits() as i64;
    if s < 0 { s ^ i64::MAX } else { s }
}

/// Neumaier compensated floating-point summation step.
#[inline]
pub fn kahan_add(sum: &mut f64, comp: &mut f64, v: f64) {
    let t = *sum + v;
    if sum.abs() >= v.abs() {
        *comp += (*sum - t) + v;
    } else {
        *comp += (v - t) + *sum;
    }
    *sum = t;
}
