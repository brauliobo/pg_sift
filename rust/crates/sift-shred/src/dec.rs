//! Decimal number text parsing and exact integer / float conversion matching
//! `src/col/shred/dec.c` and `src/col/shred/shred.c`.

use crate::schema::ShredType;

/// Below this magnitude (`2^53`), every integer is represented exactly in `f64`
/// (`SIFT_F8_EXACT_INT` in `src/col/api/leaf.h`).
pub(crate) const F8_EXACT_INT: f64 = 9_007_199_254_740_992.0;

/// Returns `true` when `v` is an integral `f64` strictly inside `(-2^53, 2^53)`
/// (`sift_f8_exact_int` in `src/col/api/leaf.h`).
#[inline]
pub fn f8_exact_int(v: f64) -> bool {
    v > -F8_EXACT_INT && v < F8_EXACT_INT && v == (v as i64) as f64
}

/// Parsed decimal literal (`SiftShredDec` in `src/col/shred/ffi.h`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ShredDec<'a> {
    pub neg: bool,
    pub int_digits: &'a [u8],
    pub frac_digits: &'a [u8],
    pub exp: i64,
}

impl<'a> ShredDec<'a> {
    /// Parses `[+-]digits[.digits][(e|E)[+-]digits]` covering all of `bytes`,
    /// requiring at least one digit (`sift_shred_dec_parse`).
    pub fn parse(bytes: &'a [u8]) -> Option<Self> {
        let mut p = 0usize;
        let len = bytes.len();
        let mut neg = false;

        if p < len && (bytes[p] == b'-' || bytes[p] == b'+') {
            neg = bytes[p] == b'-';
            p += 1;
        }
        let int_start = p;
        p += bytes[p..].iter().take_while(|b| b.is_ascii_digit()).count();
        let int_digits = &bytes[int_start..p];

        let frac_digits = if p < len && bytes[p] == b'.' {
            p += 1;
            let frac_start = p;
            p += bytes[p..].iter().take_while(|b| b.is_ascii_digit()).count();
            &bytes[frac_start..p]
        } else {
            &bytes[p..p]
        };

        if int_digits.is_empty() && frac_digits.is_empty() {
            return None;
        }

        let mut exp = 0i64;
        if p < len && (bytes[p] == b'e' || bytes[p] == b'E') {
            p += 1;
            let mut eneg = false;
            if p < len && (bytes[p] == b'+' || bytes[p] == b'-') {
                eneg = bytes[p] == b'-';
                p += 1;
            }
            if p >= len || !bytes[p].is_ascii_digit() {
                return None;
            }
            let edigits = bytes[p..].iter().take_while(|b| b.is_ascii_digit()).count();
            for &b in &bytes[p..p + edigits] {
                if exp < 100_000 {
                    exp = exp * 10 + i64::from(b - b'0');
                }
            }
            p += edigits;
            if eneg {
                exp = -exp;
            }
        }

        if p != len {
            return None;
        }

        Some(Self {
            neg,
            int_digits,
            frac_digits,
            exp,
        })
    }

    #[inline]
    fn digit_at(&self, i: usize) -> u8 {
        if i < self.int_digits.len() {
            self.int_digits[i]
        } else {
            self.frac_digits[i - self.int_digits.len()]
        }
    }

    /// Returns `true` if any digit in the mantissa is non-zero.
    #[inline]
    pub(crate) fn has_nonzero_digit(&self) -> bool {
        self.int_digits.iter().any(|&b| b != b'0') || self.frac_digits.iter().any(|&b| b != b'0')
    }

    /// Returns the unsigned magnitude when the decimal represents an exact
    /// integer below `10^19`; `None` for a fraction or larger number
    /// (`sift_shred_dec_integral`).
    pub fn to_integral_mag(&self) -> Option<u64> {
        let nint = self.int_digits.len();
        let nfrac = self.frac_digits.len();
        if self.exp == 0 && nfrac == 0 && nint <= 18 {
            let mut mag = 0u64;
            for &b in self.int_digits {
                mag = mag * 10 + u64::from(b - b'0');
            }
            return Some(mag);
        }

        let total = nint + nfrac;
        let lead = (0..total)
            .take_while(|&idx| self.digit_at(idx) == b'0')
            .count();
        if lead == total {
            return Some(0);
        }
        let mut end = total;
        while self.digit_at(end - 1) == b'0' {
            end -= 1;
        }
        let scale = self.exp - (nfrac as i64) + ((total - end) as i64);
        if scale < 0 || ((end - lead) as i64) + scale > 19 {
            return None;
        }
        let mut mag = 0u64;
        for i in lead..end {
            mag = mag
                .checked_mul(10)?
                .checked_add(u64::from(self.digit_at(i) - b'0'))?;
        }
        for _ in 0..scale {
            mag = mag.checked_mul(10)?;
        }
        Some(mag)
    }

    /// Converts the decimal text to `f32` (widened to `f64`) or `f64` with
    /// exact PostgreSQL `float4in`/`float8in` and C `sift_shred_dec_float`
    /// semantics.
    pub fn to_float(&self, text: &[u8], is_f4: bool) -> Option<f64> {
        let nint = self.int_digits.len();
        let nfrac = self.frac_digits.len();

        // Fast path: up to 15 digits with zero exponent (and integer-only for f32).
        if self.exp == 0 && nint + nfrac <= 15 && (!is_f4 || nfrac == 0) {
            const POW10: [f64; 16] = [
                1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14,
                1e15,
            ];
            let mut m = 0u64;
            for &b in self.int_digits {
                m = m * 10 + u64::from(b - b'0');
            }
            for &b in self.frac_digits {
                m = m * 10 + u64::from(b - b'0');
            }
            if !is_f4 || m <= (1u64 << 24) {
                let v = if m == 0 {
                    0.0
                } else {
                    let signed = if self.neg { -(m as f64) } else { m as f64 };
                    signed / POW10[nfrac]
                };
                return Some(v);
            }
        }

        let s = core::str::from_utf8(text).ok()?;
        let v: f64 = if is_f4 {
            let f = s.parse::<f32>().ok()?;
            f64::from(f)
        } else {
            s.parse::<f64>().ok()?
        };

        if !v.is_finite() {
            return None;
        }
        // Underflow to zero when the decimal itself is non-zero is out of range.
        if v == 0.0 && self.has_nonzero_digit() {
            return None;
        }
        // A non-integer that rounds to an exact f64 integer (< 2^53) overflows
        // so that zone-map ALL_INT_EXACT stays exact.
        if !is_f4 && f8_exact_int(v) && self.to_integral_mag().is_none() {
            return None;
        }
        Some(if v == 0.0 { 0.0 } else { v })
    }
}

/// Checks whether a signed integer `(neg, mag)` fits into `ty` (`Int2`/`Int4`/`Int8`)
/// and returns its `i64` representation (`int_fits` in `src/col/shred/shred.c`).
#[inline]
pub fn int_fits(ty: ShredType, neg: bool, mag: u64) -> Option<i64> {
    let max_pos: u64 = match ty {
        ShredType::Int2 => i16::MAX as u64,
        ShredType::Int4 => i32::MAX as u64,
        ShredType::Int8 => i64::MAX as u64,
        _ => return None,
    };
    let limit = max_pos + u64::from(neg);
    if mag > limit {
        return None;
    }
    if neg {
        if mag == 0 {
            Some(0)
        } else {
            Some(-((mag - 1) as i64) - 1)
        }
    } else {
        Some(mag as i64)
    }
}
