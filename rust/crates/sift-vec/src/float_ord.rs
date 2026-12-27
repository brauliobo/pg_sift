//! PostgreSQL `float8` total-order parity, NaN folding, and base-10000 wire numeric encoding.
//!
//! Mirrors `src/core/cmp.h` (`sift_f8_*`), `src/core/ffi.h`, and `src/agg/accumulator.h`
//! (`sift_agg_i128_digits`).

use sift_host::SiftError;

/// PostgreSQL numeric wire sign word for negative values (`NUMERIC_NEG`).
pub const AGG_NUMERIC_SIGN_NEG: u16 = 0x4000;
/// PostgreSQL numeric wire sign word for positive values (`NUMERIC_POS`).
pub const AGG_NUMERIC_SIGN_POS: u16 = 0x0000;
/// PostgreSQL numeric wire sign word for NaN (`NUMERIC_NAN`).
pub const AGG_NUMERIC_SIGN_NAN: u16 = 0xC000;
/// Maximum base-10000 digits produced by `i128_to_pg_digits`.
pub const AGG_NUMERIC_MAX_DIGITS: usize = 12;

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

/// PostgreSQL `float8` equality (`NaN == NaN`, `-0.0 == +0.0`).
#[inline]
pub fn f8_eq(a: f64, b: f64) -> bool {
    f8_cmp(a, b) == 0
}

/// Whether `x` replaces `cur` as minimum or maximum, matching PostgreSQL's
/// `float8smaller` / `float8larger` (`sift_f8_takes`): on equal values
/// (`-0.0` vs `+0.0`, or two NaNs), the later operand wins.
#[inline]
pub fn f8_takes(x: f64, cur: f64, is_min: bool) -> bool {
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
pub fn f8_inf_nan() -> f64 {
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
pub fn ldexp_f64(mut x: f64, mut exp: i32) -> f64 {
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

/// Base-10000 wire representation consumed by PostgreSQL `numeric_recv`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PgWireDigits {
    pub neg: bool,
    pub is_nan: bool,
    pub weight: i16,
    pub dscale: u16,
    pub digits: Vec<u16>,
}

impl PgWireDigits {
    pub fn nan() -> Self {
        Self {
            neg: false,
            is_nan: true,
            weight: 0,
            dscale: 0,
            digits: Vec::new(),
        }
    }

    /// Serializes to PostgreSQL `numeric_recv` big-endian wire format:
    /// `[ndigits: u16, weight: i16, sign: u16, dscale: u16, digits...: u16]`.
    pub fn encode_wire(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(8 + self.digits.len() * 2);
        let ndigits = u16::try_from(self.digits.len()).unwrap_or(u16::MAX);
        let sign = if self.is_nan {
            AGG_NUMERIC_SIGN_NAN
        } else if self.neg && !self.digits.is_empty() {
            AGG_NUMERIC_SIGN_NEG
        } else {
            AGG_NUMERIC_SIGN_POS
        };
        out.extend_from_slice(&ndigits.to_be_bytes());
        out.extend_from_slice(&self.weight.to_be_bytes());
        out.extend_from_slice(&sign.to_be_bytes());
        out.extend_from_slice(&self.dscale.to_be_bytes());
        for &d in &self.digits {
            out.extend_from_slice(&d.to_be_bytes());
        }
        out
    }
}

/// Extracts PostgreSQL base-10000 wire digits from a scaled `i128` (`v * 10^-scale`).
///
/// Exact port of `sift_agg_i128_digits` in `src/agg/accumulator.h`.
/// Returns `None` only when padding `|v|` to a multiple-of-4 decimal scale overflows `u128`.
pub fn i128_to_pg_digits(v: i128, scale: u16) -> Option<PgWireDigits> {
    const POW10: [u128; 4] = [1, 10, 100, 1000];
    let neg = v < 0;
    let mut u = v.unsigned_abs();
    let pad = (4 - (scale % 4)) % 4;
    let frac = i32::from(scale + pad) / 4;

    if u > u128::MAX / POW10[usize::from(pad)] {
        return None;
    }
    u *= POW10[usize::from(pad)];

    let mut raw = [0u16; AGG_NUMERIC_MAX_DIGITS + 1];
    let mut n = 0usize;
    while u != 0 {
        let q = u / 10_000;
        raw[n] = (u - q * 10_000) as u16;
        u = q;
        n += 1;
    }
    if n == 0 {
        return Some(PgWireDigits {
            neg: false,
            is_nan: false,
            weight: 0,
            dscale: scale,
            digits: Vec::new(),
        });
    }
    let mut last = 0usize;
    while last < n && raw[last] == 0 {
        last += 1;
    }
    let weight = (n as i32 - 1 - frac) as i16;
    let mut digits = Vec::with_capacity(n - last);
    for i in (last..n).rev() {
        digits.push(raw[i]);
    }
    Some(PgWireDigits {
        neg,
        is_nan: false,
        weight,
        dscale: scale,
        digits,
    })
}

/// Extracts PostgreSQL base-10000 wire digits from a signed 192-bit two's complement
/// integer `(l0, l1, l2)` scaled by `10^-scale` (`AGGA_SUM_WIDE`).
pub fn wide_to_pg_digits(l0: u64, l1: u64, l2: i64, scale: u16) -> PgWireDigits {
    let neg = l2 < 0;
    let mut limbs = if neg {
        // Two's complement negate 192-bit value into unsigned magnitude [w0, w1, w2, 0].
        let a = (!l0) as u128 + 1;
        let b = (!l1) as u128 + (a >> 64);
        let c = (!(l2 as u64)) as u128 + (b >> 64);
        [a as u64, b as u64, c as u64, (c >> 64) as u64]
    } else {
        [l0, l1, l2 as u64, 0u64]
    };

    let pad = (4 - (scale % 4)) % 4;
    let frac = i32::from(scale + pad) / 4;
    let mul = 10u64.pow(u32::from(pad)) as u128;
    if mul > 1 {
        let mut carry = 0u128;
        for limb in &mut limbs {
            let prod = (*limb as u128) * mul + carry;
            *limb = prod as u64;
            carry = prod >> 64;
        }
    }

    let mut raw = Vec::with_capacity(18);
    while (limbs[0] | limbs[1] | limbs[2] | limbs[3]) != 0 {
        let mut rem = 0u128;
        for i in (0..4).rev() {
            let cur = (rem << 64) | u128::from(limbs[i]);
            limbs[i] = (cur / 10_000) as u64;
            rem = cur % 10_000;
        }
        raw.push(rem as u16);
    }

    if raw.is_empty() {
        return PgWireDigits {
            neg: false,
            is_nan: false,
            weight: 0,
            dscale: scale,
            digits: Vec::new(),
        };
    }

    let mut last = 0usize;
    while last < raw.len() && raw[last] == 0 {
        last += 1;
    }
    let weight = (raw.len() as i32 - 1 - frac) as i16;
    let mut digits = Vec::with_capacity(raw.len() - last);
    for i in (last..raw.len()).rev() {
        digits.push(raw[i]);
    }
    PgWireDigits {
        neg,
        is_nan: false,
        weight,
        dscale: scale,
        digits,
    }
}
