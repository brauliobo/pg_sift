//! PostgreSQL `float8` total-order parity, NaN folding, and base-10000 wire numeric encoding.
//!
//! Mirrors `src/core/cachebudget.h` (`sift_f8_*`), `src/core/ffi.h`, and `src/agg/accumulator.h`
//! (`sift_agg_i128_digits`).

use sift_host::SiftError;

/// Quiet NaN bit mask in IEEE-754 binary64.
const F8_QUIET_BIT: u64 = 0x0008_0000_0000_0000;

/// Server float addition operation controlling two-NaN operand selection (`SiftNanOp`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum NanOp {
    #[default]
    Pl8 = 0,
    Pl4 = 1,
    Acc8 = 2,
    Acc4 = 3,
}

impl NanOp {
    #[inline]
    pub const fn for_agg(is_avg: bool, is_float4: bool) -> Self {
        match (is_avg, is_float4) {
            (false, false) => Self::Pl8,
            (false, true) => Self::Pl4,
            (true, false) => Self::Acc8,
            (true, true) => Self::Acc4,
        }
    }
}

/// Host NaN-selection rule table matching `sift_nan_next[4]` (`src/core/ffi.h`).
///
/// Bit `2 * prev_signaling + next_signaling` is `1` when the host's `prev + next`
/// keeps `next` instead of `prev`. Default `[0; 4]` matches standard x86-64/AArch64
/// IEEE-754 first-operand NaN propagation.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct NanFoldTable {
    pub next_mask: [u8; 4],
}

impl NanFoldTable {
    pub const DEFAULT: Self = Self { next_mask: [0; 4] };

    /// Folds two floats when at least one is NaN, preserving sign & payload and quieting it.
    #[inline]
    pub fn fold(self, op: NanOp, prev: f64, next: f64) -> f64 {
        let prev_nan = prev.is_nan();
        let next_nan = next.is_nan();
        let idx = (usize::from(f8_is_signaling(prev)) << 1) | usize::from(f8_is_signaling(next));
        let pick_next = ((self.next_mask[op as usize] >> idx) & 1) != 0;
        let keep_prev = prev_nan && (!next_nan || !pick_next);
        f8_quiet(if keep_prev { prev } else { next })
    }
}

/// Three-way comparison in PostgreSQL `float8` total order:
/// `NaN == NaN > +Infinity`, `-0.0 == +0.0`.
pub use sift_abi::float::f8_cmp;

/// `Ordering` wrapper over PostgreSQL `float8` total order.
pub use sift_abi::float::f8_order as f8_total_cmp;

/// Whether `x` replaces `cur` as minimum or maximum, matching PostgreSQL's
/// `float8smaller` / `float8larger` (`sift_f8_takes`): on equal values
/// (`-0.0` vs `+0.0`, or two NaNs), the later operand wins.
#[inline]
pub(crate) fn f8_takes(x: f64, cur: f64, is_min: bool) -> bool {
    let c = f8_cmp(x, cur);
    if is_min { c <= 0 } else { c >= 0 }
}

/// Makes a NaN quiet while preserving its sign and payload (`sift_f8_quiet`).
#[inline]
pub fn f8_quiet(nan: f64) -> f64 {
    f64::from_bits(nan.to_bits() | F8_QUIET_BIT)
}

/// Returns `true` iff `x` is a signaling NaN (`sift_f8_signaling`).
#[inline]
pub fn f8_is_signaling(x: f64) -> bool {
    x.is_nan() && (x.to_bits() & F8_QUIET_BIT) == 0
}

/// The NaN produced by `+Infinity + -Infinity` (`sift_f8_inf_nan`).
#[inline]
pub(crate) fn f8_inf_nan() -> f64 {
    f64::INFINITY + f64::NEG_INFINITY
}

/// PostgreSQL `float8pl`-compatible addition with NaN folding and overflow check.
#[inline]
pub fn f8_add(op: NanOp, table: NanFoldTable, a: f64, b: f64) -> Result<f64, SiftError> {
    if a.is_nan() || b.is_nan() {
        return Ok(table.fold(op, a, b));
    }
    let res = a + b;
    if res.is_infinite() && !a.is_infinite() && !b.is_infinite() {
        return Err(SiftError::Range {
            msg: "value out of range: overflow".to_owned(),
        });
    }
    Ok(res)
}

/// Pure-Rust exact IEEE-754 `ldexp(x, exp) = x * 2^exp` (no libm FFI required).
pub(crate) fn ldexp_f64(mut x: f64, mut exp: i32) -> f64 {
    if x == 0.0 || !x.is_finite() || exp == 0 {
        return x;
    }
    while exp > 1023 {
        x *= f64::from_bits(0x7FE0_0000_0000_0000); // 2^1023
        exp -= 1023;
        if !x.is_finite() {
            return x;
        }
    }
    while exp < -1022 {
        x *= f64::from_bits(0x0010_0000_0000_0000); // 2^-1022
        exp += 1022;
        if x == 0.0 {
            return x;
        }
    }
    let scale = f64::from_bits(((exp + 1023) as u64) << 52);
    x * scale
}
