//! PostgreSQL `float8` order (`sift_f8_cmp` in `src/core/cachebudget.h`).

use core::cmp::Ordering;

/// A NaN is above every number, `+Infinity` included, and equals a NaN; `-0.0` equals `0.0`.
#[inline]
pub fn f8_order(a: f64, b: f64) -> Ordering {
    a.partial_cmp(&b).unwrap_or_else(|| a.is_nan().cmp(&b.is_nan()))
}

/// `f8_order` as the -1, 0 or 1 that the C comparators return.
#[inline]
pub fn f8_cmp(a: f64, b: f64) -> i32 {
    f8_order(a, b) as i32
}

/// Whether `x` takes the place of `current` as the minimum or maximum; of equal values the later one does.
#[inline]
pub fn f8_takes(x: f64, current: f64, is_min: bool) -> bool {
    let order = f8_order(x, current);
    if is_min { order.is_le() } else { order.is_ge() }
}

const QUIET_BIT: u64 = 1 << 51;

/// Makes a NaN quiet; sign and payload stay.
#[inline]
pub const fn f8_quiet(nan: f64) -> f64 {
    f64::from_bits(nan.to_bits() | QUIET_BIT)
}

#[inline]
pub const fn f8_is_signaling(x: f64) -> bool {
    x.is_nan() && x.to_bits() & QUIET_BIT == 0
}

/// Which NaN the server keeps when it adds two: bit `2 * previous is signaling + next is signaling` is set for the
/// next one.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct NanRule(pub u8);

impl NanRule {
    /// The NaN of a sum of two numbers of which at least one is NaN.
    #[inline]
    pub const fn fold(self, previous: f64, next: f64) -> f64 {
        let case = 2 * f8_is_signaling(previous) as u8 + f8_is_signaling(next) as u8;
        let keep_previous = previous.is_nan() && (!next.is_nan() || (self.0 >> case) & 1 == 0);
        f8_quiet(if keep_previous { previous } else { next })
    }

    /// PostgreSQL's `float8` addition; `None` when finite numbers overflow.
    #[inline]
    pub const fn add(self, a: f64, b: f64) -> Option<f64> {
        if a.is_nan() || b.is_nan() {
            return Some(self.fold(a, b));
        }
        let sum = a + b;
        if sum.is_infinite() && !a.is_infinite() && !b.is_infinite() { None } else { Some(sum) }
    }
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
