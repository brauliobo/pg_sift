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
