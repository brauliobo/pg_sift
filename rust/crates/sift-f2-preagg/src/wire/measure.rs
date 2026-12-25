//! 48-byte `PreaggMeasure` exact int128, float8 compensated sum, NaN, and extrema-count math.

use sift_host::SiftError;

use super::{
    MeasKind, SIFT_PM_COUNT_MASK, SIFT_PM_COUNT_SHIFT_MAX, SIFT_PM_COUNT_SHIFT_MIN,
    SIFT_PM_EXTREMA_MASK, SIFT_PM_HAS_NAN, SIFT_PM_HAS_NINF, SIFT_PM_HAS_NONNAN, SIFT_PM_HAS_PINF,
    SIFT_PM_IS_FLOAT, SIFT_PM_IS_NUM64, SIFT_PM_SUM_NEG_ZERO, SIFT_PM_SUM_OVERFLOW, Span, corrupt,
};

/// 48-byte preaggregate measure (`SiftPreaggMeasure`) preserving bit-exact
/// integer 128-bit sums and IEEE-754 float bits/NaN/extrema counts.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PreaggMeasure {
    pub count_nonnull: u64,
    pub flags: u32,
    pub scale_or_special: u32,
    /// Raw union payload words:
    /// - int/num64: `[sum_lo as u64, sum_hi as u64, min_i as u64, max_i as u64]`
    /// - float:     `[sum_hi.to_bits(), sum_lo.to_bits(), min_f.to_bits(), max_f.to_bits()]`
    pub words: [u64; 4],
}

impl PreaggMeasure {
    pub const WIRE_SIZE: usize = 48;

    #[inline]
    pub const fn default_for_kind(kind: MeasKind) -> Self {
        Self {
            count_nonnull: 0,
            flags: kind.default_flags(),
            scale_or_special: 0,
            words: [0; 4],
        }
    }

    #[inline]
    pub const fn is_default(&self, kind: MeasKind) -> bool {
        self.count_nonnull == 0 && self.flags == kind.default_flags() && self.scale_or_special == 0
    }

    #[inline]
    pub const fn is_float(&self) -> bool {
        (self.flags & SIFT_PM_IS_FLOAT) != 0
    }

    #[inline]
    pub const fn sum_lo_i(&self) -> i64 {
        self.words[0] as i64
    }

    #[inline]
    pub const fn sum_hi_i(&self) -> i64 {
        self.words[1] as i64
    }

    #[inline]
    pub const fn min_i(&self) -> i64 {
        self.words[2] as i64
    }

    #[inline]
    pub const fn max_i(&self) -> i64 {
        self.words[3] as i64
    }

    #[inline]
    pub const fn set_int_parts(&mut self, sum_lo: i64, sum_hi: i64, min_i: i64, max_i: i64) {
        self.words = [sum_lo as u64, sum_hi as u64, min_i as u64, max_i as u64];
    }

    #[inline]
    pub const fn sum_i128(&self) -> i128 {
        ((self.words[1] as i128) << 64) | (self.words[0] as u128 as i128)
    }

    #[inline]
    pub const fn sum_hi_f(&self) -> f64 {
        f64::from_bits(self.words[0])
    }

    #[inline]
    pub const fn sum_lo_f(&self) -> f64 {
        f64::from_bits(self.words[1])
    }

    #[inline]
    pub const fn min_f(&self) -> f64 {
        f64::from_bits(self.words[2])
    }

    #[inline]
    pub const fn max_f(&self) -> f64 {
        f64::from_bits(self.words[3])
    }

    #[inline]
    pub const fn set_float_parts(&mut self, sum_hi: f64, sum_lo: f64, min_f: f64, max_f: f64) {
        self.words = [
            sum_hi.to_bits(),
            sum_lo.to_bits(),
            min_f.to_bits(),
            max_f.to_bits(),
        ];
    }

    #[inline]
    pub const fn extreme_count(&self, shift: u32) -> u32 {
        (self.flags >> shift) & SIFT_PM_COUNT_MASK
    }

    #[inline]
    pub fn set_extreme_count(&mut self, shift: u32, count: u32) {
        let clamped = count.min(SIFT_PM_COUNT_MASK);
        self.flags = (self.flags & !(SIFT_PM_COUNT_MASK << shift)) | (clamped << shift);
    }

    fn merge_extreme_count(&mut self, shift: u32, count: u32, better: bool, equal: bool) {
        if better {
            self.set_extreme_count(shift, count);
        } else if equal {
            let cur = self.extreme_count(shift);
            self.set_extreme_count(shift, cur.saturating_add(count));
        }
    }

    pub fn add_i64(&mut self, v: i64) {
        let first = self.count_nonnull == 0;
        let cur_min = self.min_i();
        let cur_max = self.max_i();
        self.merge_extreme_count(
            SIFT_PM_COUNT_SHIFT_MIN,
            1,
            first || v < cur_min,
            !first && v == cur_min,
        );
        self.merge_extreme_count(
            SIFT_PM_COUNT_SHIFT_MAX,
            1,
            first || v > cur_max,
            !first && v == cur_max,
        );
        let new_min = if first { v } else { cur_min.min(v) };
        let new_max = if first { v } else { cur_max.max(v) };
        let prev_lo = self.words[0];
        let new_lo = prev_lo.wrapping_add(v as u64);
        let carry = i64::from(new_lo < prev_lo);
        let sign_ext = if v < 0 { -1i64 } else { 0i64 };
        let new_hi = self.sum_hi_i().wrapping_add(carry).wrapping_add(sign_ext);
        self.set_int_parts(new_lo as i64, new_hi, new_min, new_max);
        self.count_nonnull += 1;
    }

    fn add_finite_f8(&mut self, v: f64) {
        if (self.flags & SIFT_PM_HAS_NAN) != 0 {
            return;
        }
        let prev = self.sum_hi_f();
        let sum = prev + v;
        let comp = if prev.abs() >= v.abs() {
            (prev - sum) + v
        } else {
            (v - sum) + prev
        };
        let new_lo = self.sum_lo_f() + comp;
        self.words[0] = sum.to_bits();
        self.words[1] = new_lo.to_bits();
        if !sum.is_finite() || !new_lo.is_finite() {
            self.flags |= SIFT_PM_SUM_OVERFLOW;
        }
    }

    fn extend_f8(&mut self, min_v: f64, max_v: f64, nmin: u32, nmax: u32) {
        let first = (self.flags & SIFT_PM_HAS_NONNAN) == 0;
        let has_nan = (self.flags & SIFT_PM_HAS_NAN) != 0;
        let same_min = min_v.to_bits() == self.words[2];
        let same_max = max_v.to_bits() == self.words[3];
        let new_min = first || (!same_min && f8_takes(min_v, self.min_f(), true));
        let new_max = first || (!same_max && f8_takes(max_v, self.max_f(), false));
        self.merge_extreme_count(SIFT_PM_COUNT_SHIFT_MIN, nmin, new_min, !first && same_min);
        if !has_nan {
            self.merge_extreme_count(SIFT_PM_COUNT_SHIFT_MAX, nmax, new_max, !first && same_max);
        }
        if new_min {
            self.words[2] = min_v.to_bits();
        }
        if new_max && !has_nan {
            self.words[3] = max_v.to_bits();
        }
        self.flags |= SIFT_PM_HAS_NONNAN;
    }

    pub fn add_f8(&mut self, v: f64, track_sum: bool) {
        let is_neg_zero = v == 0.0 && v.is_sign_negative();
        let neg_zero =
            is_neg_zero && (self.count_nonnull == 0 || (self.flags & SIFT_PM_SUM_NEG_ZERO) != 0);
        if v.is_nan() {
            let quiet = f8_quiet(v);
            if (self.flags & SIFT_PM_HAS_NAN) != 0 {
                self.words[1] = quiet.to_bits();
                self.words[3] = quiet.to_bits();
            } else {
                self.words[1] = v.to_bits();
                self.words[3] = v.to_bits();
            }
            self.words[0] = v.to_bits();
            self.flags = if neg_zero {
                self.flags | SIFT_PM_SUM_NEG_ZERO
            } else {
                self.flags & !SIFT_PM_SUM_NEG_ZERO
            };
            self.count_nonnull += 1;
            self.flags |= SIFT_PM_IS_FLOAT | SIFT_PM_HAS_NAN;
            self.scale_or_special = self.scale_or_special.saturating_add(1);
            return;
        }
        self.flags = if neg_zero {
            self.flags | SIFT_PM_SUM_NEG_ZERO
        } else {
            self.flags & !SIFT_PM_SUM_NEG_ZERO
        };
        self.count_nonnull += 1;
        self.flags |= SIFT_PM_IS_FLOAT;
        if !v.is_finite() || is_neg_zero {
            self.scale_or_special = self.scale_or_special.saturating_add(1);
        }
        if v.is_infinite() {
            self.flags |= if v > 0.0 {
                SIFT_PM_HAS_PINF
            } else {
                SIFT_PM_HAS_NINF
            };
        } else if track_sum {
            self.add_finite_f8(v);
        }
        self.extend_f8(v, v, 1, 1);
    }

    /// Retracts a single finite float value (`sift_preagg_sub_f8`).
    pub fn sub_f8(&mut self, v: f64, track_sum: bool) -> bool {
        let eq_min = v.to_bits() == self.words[2];
        let eq_max = v.to_bits() == self.words[3];
        let min_c = self.extreme_count(SIFT_PM_COUNT_SHIFT_MIN);
        let max_c = self.extreme_count(SIFT_PM_COUNT_SHIFT_MAX);
        if self.count_nonnull == 0 || (self.flags & SIFT_PM_HAS_NAN) != 0 || !v.is_finite() {
            return false;
        }
        if self.count_nonnull == 1 {
            if !eq_min || !eq_max {
                return false;
            }
            *self = Self::default_for_kind(MeasKind::F8);
            return true;
        }
        if track_sum && (self.flags & SIFT_PM_SUM_OVERFLOW) != 0 {
            return false;
        }
        if eq_min && (min_c <= 1 || min_c >= SIFT_PM_COUNT_MASK) {
            return false;
        }
        if eq_max && (max_c <= 1 || max_c >= SIFT_PM_COUNT_MASK) {
            return false;
        }
        let is_neg_zero = v == 0.0 && v.is_sign_negative();
        if is_neg_zero && self.scale_or_special == 0 {
            return false;
        }
        if eq_min {
            self.set_extreme_count(SIFT_PM_COUNT_SHIFT_MIN, min_c - 1);
        }
        if eq_max {
            self.set_extreme_count(SIFT_PM_COUNT_SHIFT_MAX, max_c - 1);
        }
        if track_sum {
            self.add_finite_f8(-v);
            if (self.flags & SIFT_PM_SUM_OVERFLOW) != 0 {
                return false;
            }
        }
        self.count_nonnull -= 1;
        if is_neg_zero {
            self.scale_or_special -= 1;
        }
        true
    }

    /// Merges `src` into `self` (`sift_preagg_measure_merge`).
    pub fn merge(&mut self, src: &Self) -> bool {
        if self.count_nonnull == 0 {
            *self = *src;
            return true;
        }
        if src.count_nonnull == 0 {
            return true;
        }
        let kind_mask = SIFT_PM_IS_NUM64 | SIFT_PM_IS_FLOAT;
        if (self.flags & kind_mask) != (src.flags & kind_mask)
            || ((self.flags & SIFT_PM_IS_NUM64) != 0
                && self.scale_or_special != src.scale_or_special)
            || u64::MAX - self.count_nonnull < src.count_nonnull
        {
            return false;
        }
        if self.is_float() {
            if u32::MAX - self.scale_or_special < src.scale_or_special {
                return false;
            }
            self.scale_or_special += src.scale_or_special;
            self.merge_sum_f8(src);
            if (src.flags & SIFT_PM_HAS_NONNAN) != 0 {
                self.extend_f8(
                    src.min_f(),
                    src.max_f(),
                    src.extreme_count(SIFT_PM_COUNT_SHIFT_MIN),
                    src.extreme_count(SIFT_PM_COUNT_SHIFT_MAX),
                );
            }
        } else {
            let dlo = self.words[0];
            let slo = src.words[0];
            let (lo, carry) = dlo.overflowing_add(slo);
            let dhi = self.sum_hi_i();
            let shi = src.sum_hi_i();
            let hi = (dhi as u64)
                .wrapping_add(shi as u64)
                .wrapping_add(u64::from(carry)) as i64;
            if (dhi < 0) == (shi < 0) && (hi < 0) != (dhi < 0) {
                return false;
            }
            let dmin = self.min_i();
            let smin = src.min_i();
            let dmax = self.max_i();
            let smax = src.max_i();
            self.merge_extreme_count(
                SIFT_PM_COUNT_SHIFT_MIN,
                src.extreme_count(SIFT_PM_COUNT_SHIFT_MIN),
                smin < dmin,
                smin == dmin,
            );
            self.merge_extreme_count(
                SIFT_PM_COUNT_SHIFT_MAX,
                src.extreme_count(SIFT_PM_COUNT_SHIFT_MAX),
                smax > dmax,
                smax == dmax,
            );
            self.set_int_parts(lo as i64, hi, dmin.min(smin), dmax.max(smax));
        }
        self.count_nonnull += src.count_nonnull;
        let kept_neg_zero = self.flags & src.flags & SIFT_PM_SUM_NEG_ZERO;
        self.flags = ((self.flags | (src.flags & !SIFT_PM_EXTREMA_MASK)) & !SIFT_PM_SUM_NEG_ZERO)
            | kept_neg_zero;
        true
    }

    fn merge_sum_f8(&mut self, src: &Self) {
        if (src.flags & SIFT_PM_HAS_NAN) != 0 {
            let nan = f8_quiet(if src.sum_hi_f().is_nan() {
                src.sum_hi_f()
            } else {
                f64::NAN
            });
            self.words[1] = nan.to_bits();
            self.words[3] = nan.to_bits();
            self.words[0] = nan.to_bits();
            self.flags |= SIFT_PM_HAS_NAN;
        } else if (self.flags & SIFT_PM_HAS_NAN) != 0 {
            // NaN absorbs subsequent sums.
        } else if (src.flags & SIFT_PM_SUM_OVERFLOW) != 0 {
            if (self.flags & SIFT_PM_SUM_OVERFLOW) == 0 {
                self.words[0] = src.words[0];
                self.words[1] = src.words[1];
            } else if self.sum_hi_f().is_sign_negative() != src.sum_hi_f().is_sign_negative() {
                self.words[1] = f64::NAN.to_bits();
            }
        } else if (self.flags & SIFT_PM_SUM_OVERFLOW) == 0 {
            self.add_finite_f8(src.sum_hi_f());
            self.add_finite_f8(src.sum_lo_f());
        }
    }

    /// Exact integer/num64 subtraction (`subtract_measure_i64` in `merge.c`).
    pub fn subtract_i64(&mut self, rm: &Self) -> bool {
        if self.is_float() || rm.is_float() {
            return false;
        }
        if self.count_nonnull < rm.count_nonnull
            || (self.flags & SIFT_PM_SUM_OVERFLOW) != 0
            || (rm.flags & SIFT_PM_SUM_OVERFLOW) != 0
        {
            return false;
        }
        let plo = self.words[0];
        let rlo = rm.words[0];
        let borrow = i64::from(plo < rlo);
        let new_lo = plo.wrapping_sub(rlo);
        let new_hi = self
            .sum_hi_i()
            .wrapping_sub(rm.sum_hi_i())
            .wrapping_sub(borrow);
        self.count_nonnull -= rm.count_nonnull;
        self.words[0] = new_lo;
        self.words[1] = new_hi as u64;
        if self.count_nonnull == 0 {
            self.words[2] = 0;
            self.words[3] = 0;
            self.flags &= !SIFT_PM_EXTREMA_MASK;
            return true;
        }
        if rm.count_nonnull == 0 {
            return true;
        }
        if rm.min_i() < self.min_i() || rm.max_i() > self.max_i() {
            return false;
        }
        if rm.min_i() == self.min_i() {
            let pmin = self.extreme_count(SIFT_PM_COUNT_SHIFT_MIN);
            let rmin = rm.extreme_count(SIFT_PM_COUNT_SHIFT_MIN);
            if pmin == 0 || rmin == 0 || pmin == SIFT_PM_COUNT_MASK || pmin <= rmin {
                return false;
            }
            self.set_extreme_count(SIFT_PM_COUNT_SHIFT_MIN, pmin - rmin);
        }
        if rm.max_i() == self.max_i() {
            let pmax = self.extreme_count(SIFT_PM_COUNT_SHIFT_MAX);
            let rmax = rm.extreme_count(SIFT_PM_COUNT_SHIFT_MAX);
            if pmax == 0 || rmax == 0 || pmax == SIFT_PM_COUNT_MASK || pmax <= rmax {
                return false;
            }
            self.set_extreme_count(SIFT_PM_COUNT_SHIFT_MAX, pmax - rmax);
        }
        true
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        let mut sp = Span::new(bytes);
        let count_nonnull = sp.read_u64_le().ok_or_else(|| corrupt("measure"))?;
        let flags = sp.read_u32_le().ok_or_else(|| corrupt("measure"))?;
        let scale_or_special = sp.read_u32_le().ok_or_else(|| corrupt("measure"))?;
        let w0 = sp.read_u64_le().ok_or_else(|| corrupt("measure"))?;
        let w1 = sp.read_u64_le().ok_or_else(|| corrupt("measure"))?;
        let w2 = sp.read_u64_le().ok_or_else(|| corrupt("measure"))?;
        let w3 = sp.read_u64_le().ok_or_else(|| corrupt("measure"))?;
        Ok(Self {
            count_nonnull,
            flags,
            scale_or_special,
            words: [w0, w1, w2, w3],
        })
    }

    pub fn encode_into(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.count_nonnull.to_le_bytes());
        out.extend_from_slice(&self.flags.to_le_bytes());
        out.extend_from_slice(&self.scale_or_special.to_le_bytes());
        for &w in &self.words {
            out.extend_from_slice(&w.to_le_bytes());
        }
    }
}

#[inline]
fn f8_quiet(v: f64) -> f64 {
    if v.is_nan() {
        f64::from_bits(v.to_bits() | (1u64 << 51))
    } else {
        v
    }
}

#[inline]
fn f8_takes(cand: f64, cur: f64, is_min: bool) -> bool {
    if is_min {
        cand < cur || (cand == cur && cand.to_bits() != cur.to_bits())
    } else {
        cand > cur || (cand == cur && cand.to_bits() != cur.to_bits())
    }
}
