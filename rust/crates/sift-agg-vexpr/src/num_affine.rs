//! Safe 64/128/192-bit exact scaled-integer affine factor product evaluation.

use sift_vec::VEC_WORDS;

/// Maximum number of affine factors in a single derived numeric product.
pub const AFFINE_MAX_FACTORS: usize = 3;

/// One affine factor `(m * x[r] + k)` over a dense `i64` column slice.
#[derive(Copy, Clone, Debug)]
pub struct AffineCol<'a> {
    pub x: &'a [i64],
    pub k: i64,
    pub m: i64,
}

/// Unsigned 192-bit magnitude in little-endian 64-bit limbs.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct Mag192 {
    pub l: [u64; 3],
}

/// Computes `10^p` for `0 <= p <= 18` (returns `1` for `p <= 0`).
#[inline]
pub const fn pow10_i64_exact(p: i32) -> i64 {
    if p <= 0 {
        return 1;
    }
    match crate::arith::pow10_i64(p as u32) {
        Some(v) => v,
        None => 0,
    }
}

/// Parses a PostgreSQL `numeric_out` ASCII string into `(val, scale)` with `<= 18` digits.
pub fn parse_scaled_numeric(bytes: &[u8]) -> Option<(i64, i32)> {
    let mut idx = 0usize;
    let neg = if bytes.first() == Some(&b'-') {
        idx = 1;
        true
    } else {
        false
    };
    let mut v = 0i64;
    let mut scale = -1i32;
    let mut digits = 0i32;
    for &b in &bytes[idx..] {
        if b == b'.' && scale < 0 {
            scale = 0;
        } else if b.is_ascii_digit() && digits < 18 {
            digits += 1;
            v = v * 10 + i64::from(b - b'0');
            if scale >= 0 {
                scale += 1;
            }
        } else {
            return None;
        }
    }
    if digits == 0 {
        return None;
    }
    let final_scale = scale.max(0);
    let final_v = if neg { -v } else { v };
    Some((final_v, final_scale))
}

#[inline]
fn factor_value_i64(f: &AffineCol<'_>, r: usize) -> (i64, bool) {
    let (t, ovf1) = f.m.overflowing_mul(f.x[r]);
    let (res, ovf2) = t.overflowing_add(f.k);
    (res, ovf1 | ovf2)
}

#[inline]
fn factor_value_i128(f: &AffineCol<'_>, r: usize) -> i128 {
    i128::from(f.m) * i128::from(f.x[r]) + i128::from(f.k)
}

#[inline]
const fn row_wanted(todo: &[u64; VEC_WORDS], r: usize) -> bool {
    ((todo[r >> 6] >> (r & 63)) & 1) != 0
}

/// Converts `(lo, hi)` limbs into a signed `i128`.
#[inline]
pub const fn limbs_to_i128(lo: u64, hi: i64) -> i128 {
    (((hi as u64 as u128) << 64) | (lo as u128)) as i128
}

/// Converts a signed `i128` into `(negative, Mag192)`.
#[inline]
pub const fn i128_to_mag(v: i128) -> (bool, Mag192) {
    let u = v.unsigned_abs();
    (
        v < 0,
        Mag192 {
            l: [u as u64, (u >> 64) as u64, 0],
        },
    )
}

/// Decodes a signed 256-bit two's-complement limb array into `(negative, Mag192)`.
#[inline]
pub const fn decode_i256_mag(x: [u64; 4]) -> (bool, Mag192) {
    let neg = (x[2] as i64) < 0;
    let m = if !neg {
        Mag192 {
            l: [x[0], x[1], x[2]],
        }
    } else {
        Mag192 {
            l: [
                x[0].wrapping_neg(),
                (!x[1]).wrapping_add(if x[0] == 0 { 1 } else { 0 }),
                (!x[2]).wrapping_add(if x[0] == 0 && x[1] == 0 { 1 } else { 0 }),
            ],
        }
    };
    (neg, m)
}

/// Encodes `(negative, Mag192)` into a signed 256-bit two's-complement limb array.
#[inline]
pub const fn encode_i256(neg: bool, m: Mag192) -> [u64; 4] {
    if neg && (m.l[0] | m.l[1] | m.l[2]) != 0 {
        let l0 = m.l[0].wrapping_neg();
        let l1 = (!m.l[1]).wrapping_add(if m.l[0] == 0 { 1 } else { 0 });
        let l2 = (!m.l[2]).wrapping_add(if m.l[0] == 0 && m.l[1] == 0 { 1 } else { 0 });
        [l0, l1, l2, !0u64]
    } else {
        [m.l[0], m.l[1], m.l[2], 0]
    }
}

/// Multiplies a 192-bit magnitude by `f`; returns `false` on signed 192-bit overflow.
pub(crate) fn mag192_mul(m: &mut Mag192, f: u128) -> bool {
    let fl = [f as u64, (f >> 64) as u64];
    let mut r = [0u64; 5];
    for i in 0..3 {
        let mut carry = 0u128;
        for j in 0..2 {
            let t = u128::from(m.l[i]) * u128::from(fl[j]) + u128::from(r[i + j]) + carry;
            r[i + j] = t as u64;
            carry = t >> 64;
        }
        r[i + 2] = carry as u64;
    }
    if r[3] != 0 || r[4] != 0 || (r[2] >> 63) != 0 {
        return false;
    }
    m.l = [r[0], r[1], r[2]];
    true
}

/// Evaluates the factor product in 64-bit arithmetic; returns `false` if any row overflows.
pub fn eval_affine_64(
    facs: &[AffineCol<'_>],
    pre: Option<&[i64]>,
    n: usize,
    out: &mut [i64],
) -> bool {
    let mut ovf = false;
    for r in 0..n {
        let mut i = 0usize;
        let mut v: i64;
        if let Some(p) = pre {
            v = p[r];
        } else {
            let (fv, o) = factor_value_i64(&facs[0], r);
            v = fv;
            ovf |= o;
            i = 1;
        }
        while i < facs.len() {
            let (xv, o1) = factor_value_i64(&facs[i], r);
            let (prod, o2) = v.overflowing_mul(xv);
            v = prod;
            ovf |= o1 | o2;
            i += 1;
        }
        out[r] = v;
    }
    !ovf
}

/// Evaluates the factor product in 128-bit arithmetic for active rows in `todo`.
/// Returns `false` if any active row overflows `i128`.
pub fn eval_affine_128(
    facs: &[AffineCol<'_>],
    has_pre: bool,
    pre_at: impl Fn(usize) -> i128,
    n: usize,
    todo: &[u64; VEC_WORDS],
    mut put: impl FnMut(usize, u64, i64),
) -> bool {
    let mut ovf = false;
    for r in 0..n {
        if !row_wanted(todo, r) {
            continue;
        }
        let mut i = 0usize;
        let mut v = if has_pre {
            pre_at(r)
        } else {
            i = 1;
            factor_value_i128(&facs[0], r)
        };
        while i < facs.len() {
            let x = factor_value_i128(&facs[i], r);
            let (prod, o) = v.overflowing_mul(x);
            v = prod;
            ovf |= o;
            i += 1;
        }
        put(r, v as u64, (v >> 64) as i64);
    }
    !ovf
}

/// Evaluates the factor product in signed 192-bit (256-bit container) arithmetic for active rows.
/// Returns `false` if any active row overflows signed 192-bit range.
pub fn eval_affine_256(
    facs: &[AffineCol<'_>],
    has_pre: bool,
    pre_mag: impl Fn(usize) -> (bool, Mag192),
    n: usize,
    todo: &[u64; VEC_WORDS],
    mut put: impl FnMut(usize, [u64; 4]),
) -> bool {
    for r in 0..n {
        if !row_wanted(todo, r) {
            continue;
        }
        let mut i = 0usize;
        let (mut neg, mut m) = if has_pre {
            pre_mag(r)
        } else {
            i = 1;
            i128_to_mag(factor_value_i128(&facs[0], r))
        };
        while i < facs.len() {
            let x = factor_value_i128(&facs[i], r);
            neg ^= x < 0;
            if !mag192_mul(&mut m, x.unsigned_abs()) {
                return false;
            }
            i += 1;
        }
        put(r, encode_i256(neg, m));
    }
    true
}

/// Input validity/NaN bitmaps for one vector participating in a derived numeric product.
#[derive(Copy, Clone, Debug)]
pub struct DeriveVecBits<'a> {
    pub valid: Option<&'a [u64]>,
    pub nan: Option<&'a [u64]>,
}

/// Combines validity and NaN masks across `used` vectors into `out_valid` and `out_nan`.
/// Returns `(all_valid, has_nan)`.
pub fn combine_derive_validity(
    used: &[DeriveVecBits<'_>],
    n: usize,
    out_valid: &mut [u64; VEC_WORDS],
    out_nan: &mut [u64; VEC_WORDS],
) -> (bool, bool) {
    let words = n.div_ceil(64).min(VEC_WORDS);
    let mut known = [0u64; VEC_WORDS];
    let mut nan_any = [0u64; VEC_WORDS];
    *out_valid = [0u64; VEC_WORDS];
    for w in out_valid.iter_mut().take(words) {
        *w = !0u64;
    }
    if (n & 63) != 0 && words > 0 {
        out_valid[words - 1] = (1u64 << (n & 63)) - 1;
    }
    known[..words].copy_from_slice(&out_valid[..words]);

    let mut all_valid = true;
    for u in used {
        if u.valid.is_some() {
            all_valid = false;
        }
        for w in 0..words {
            let nan = u.nan.and_then(|s| s.get(w).copied()).unwrap_or(0);
            if let Some(vs) = u.valid {
                let vw = vs.get(w).copied().unwrap_or(0);
                out_valid[w] &= vw;
                known[w] &= vw | nan;
            }
            nan_any[w] |= nan;
        }
    }

    let mut has_nan = false;
    for w in 0..words {
        out_nan[w] = nan_any[w] & known[w];
        has_nan |= out_nan[w] != 0;
    }
    (all_valid, has_nan)
}

#[derive(Debug)]
pub struct AffineIsProperPrefixArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub a_ncond: i32,
    pub a_attnos: &'a0 [i32],
    pub a_cval: &'a1 [i64],
    pub a_else: &'a2 [u8],
    pub b_ncond: i32,
    pub b_attnos: &'a3 [i32],
    pub b_cval: &'a4 [i64],
    pub b_else: &'a5 [u8],
}
/// Checks whether factor list `a` is a proper prefix of `b`.
pub fn affine_is_proper_prefix(
    AffineIsProperPrefixArgs {
        a_ncond,
        a_attnos,
        a_cval,
        a_else,
        b_ncond,
        b_attnos,
        b_cval,
        b_else,
    }: AffineIsProperPrefixArgs<'_, '_, '_, '_, '_, '_>,
) -> bool {
    if a_ncond <= 0 || a_ncond >= b_ncond {
        return false;
    }
    let nc = a_ncond as usize;
    if nc > a_attnos.len()
        || nc > b_attnos.len()
        || nc > a_cval.len()
        || nc > b_cval.len()
        || 4 * nc > a_else.len()
        || 4 * nc > b_else.len()
    {
        return false;
    }
    for i in 0..nc {
        if a_attnos[i] != b_attnos[i]
            || a_cval[i] != b_cval[i]
            || a_else[4 * i..4 * i + 4] != b_else[4 * i..4 * i + 4]
        {
            return false;
        }
    }
    true
}
