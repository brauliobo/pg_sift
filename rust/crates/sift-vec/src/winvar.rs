//! Safe window variance/stddev accumulators (float64 Welford and exact 256-bit integer).
//!
//! Backs `agg_exec_f2_ffi::tseries_win` (`src/agg/win/datebin.h`) with zero `unsafe`.

use crate::WelfordAcc;

pub const SWV_VAR_POP: u32 = 0;
pub const SWV_VAR_SAMP: u32 = 1;
pub const SWV_STDDEV_POP: u32 = 2;
pub const SWV_STDDEV_SAMP: u32 = 3;

#[inline]
pub const fn winvar_is_sample(kind: u32) -> bool {
    kind == SWV_VAR_SAMP || kind == SWV_STDDEV_SAMP
}

#[inline]
pub const fn winvar_is_stddev(kind: u32) -> bool {
    kind == SWV_STDDEV_POP || kind == SWV_STDDEV_SAMP
}

/// Adds one `f64` value to `(n, sx, sxx)` using PostgreSQL-compatible Welford semantics.
/// Returns `false` if finite inputs overflowed to infinity.
pub fn winvar_f64_add(n: &mut u64, sx: &mut f64, sxx: &mut f64, x: f64) -> bool {
    let mut acc = WelfordAcc {
        n: *n as i64,
        sx: *sx,
        sxx: *sxx,
        flags: 0,
    };
    let old_n = *n;
    let old_sx = *sx;
    acc.add(x);
    *n = acc.n as u64;
    *sx = acc.sx;
    *sxx = acc.sxx;
    if old_n > 0 && (sx.is_infinite() || sxx.is_infinite()) {
        if !old_sx.is_infinite() && !x.is_infinite() {
            return false;
        }
        *sxx = f64::NAN;
    } else if old_n == 0 && (x.is_nan() || x.is_infinite()) {
        *sxx = f64::NAN;
    }
    !acc.overflowed()
}

/// Finalizes a float64 window variance/stddev accumulator; returns `None` when SQL NULL.
#[inline]
pub fn winvar_f64_final(n: u64, sxx: f64, kind: u32) -> Option<f64> {
    let sample = winvar_is_sample(kind);
    if n == 0 || (sample && n <= 1) {
        return None;
    }
    let nf = n as f64;
    let var = sxx / if sample { nf - 1.0 } else { nf };
    Some(if winvar_is_stddev(kind) {
        var.sqrt()
    } else {
        var
    })
}

/// Adds `b` into 256-bit unsigned little-endian limb array `a`; returns `false` on overflow.
#[inline]
pub fn u256_add_u128(a: &mut [u64; 4], b: u128) -> bool {
    let mut carry = b;
    let mut i = 0usize;
    while i < 4 && carry != 0 {
        let t = u128::from(a[i]) + u128::from(carry as u64);
        a[i] = t as u64;
        carry = (carry >> 64) + (t >> 64);
        i += 1;
    }
    carry == 0
}

/// Exact 128x128 -> 256-bit unsigned multiplication.
#[inline]
pub fn u256_mul_u128(a: u128, b: u128) -> [u64; 4] {
    let a0 = u128::from(a as u64);
    let a1 = u128::from((a >> 64) as u64);
    let b0 = u128::from(b as u64);
    let b1 = u128::from((b >> 64) as u64);
    let p00 = a0 * b0;
    let p01 = a0 * b1;
    let p10 = a1 * b0;
    let p11 = a1 * b1;
    let mid = (p00 >> 64) + u128::from(p01 as u64) + u128::from(p10 as u64);
    let hi = (mid >> 64) + (p01 >> 64) + (p10 >> 64) + p11;
    [p00 as u64, mid as u64, hi as u64, (hi >> 64) as u64]
}

/// Multiplies a 256-bit unsigned integer by `m`; returns `None` on overflow.
#[inline]
pub fn u256_mul_u64(a: &[u64; 4], m: u64) -> Option<[u64; 4]> {
    let mut out = [0u64; 4];
    let mut carry = 0u128;
    for i in 0..4 {
        let t = u128::from(a[i]) * u128::from(m) + carry;
        out[i] = t as u64;
        carry = t >> 64;
    }
    (carry == 0).then_some(out)
}

/// Compares two 256-bit unsigned little-endian integers.
#[inline]
pub fn u256_cmp(a: &[u64; 4], b: &[u64; 4]) -> i32 {
    for i in (0..4).rev() {
        if a[i] != b[i] {
            return if a[i] < b[i] { -1 } else { 1 };
        }
    }
    0
}

/// Subtracts `b` from `a` in place (caller guarantees `a >= b`).
#[inline]
pub fn u256_sub_assign(a: &mut [u64; 4], b: &[u64; 4]) {
    let mut borrow = 0u64;
    for i in 0..4 {
        let x = a[i];
        let y = b[i];
        let d = x.wrapping_sub(y).wrapping_sub(borrow);
        borrow = u64::from(x < y || (borrow != 0 && x == y));
        a[i] = d;
    }
}

/// Adds one `i64` sample to exact integer variance state `(n, sx, sxx)`.
/// Returns `false` if `sxx` overflows 256 bits.
#[inline]
pub fn winvar_int_add(n: &mut u64, sx: &mut i128, sxx: &mut [u64; 4], x: i64) -> bool {
    let mag = u128::from(x.unsigned_abs());
    *n = n.wrapping_add(1);
    *sx = sx.wrapping_add(i128::from(x));
    u256_add_u128(sxx, mag * mag)
}

/// Finalizes exact 256-bit numerator and 128-bit denominator for integer window variance.
/// Returns `None` on overflow; `Some((is_null, num, den))` otherwise.
pub fn winvar_int_final(
    n: u64,
    sx: i128,
    sxx: &[u64; 4],
    kind: u32,
) -> Option<(bool, [u64; 4], u128)> {
    let sample = winvar_is_sample(kind);
    if n == 0 || (sample && n <= 1) {
        return Some((true, [0u64; 4], 0));
    }
    let mut n_sxx = u256_mul_u64(sxx, n)?;
    let sx_mag = sx.unsigned_abs();
    let sx_sq = u256_mul_u128(sx_mag, sx_mag);
    let num = if u256_cmp(&n_sxx, &sx_sq) > 0 {
        u256_sub_assign(&mut n_sxx, &sx_sq);
        n_sxx
    } else {
        [0u64; 4]
    };
    let den = if sample {
        u128::from(n) * u128::from(n - 1)
    } else {
        u128::from(n) * u128::from(n)
    };
    Some((false, num, den))
}
