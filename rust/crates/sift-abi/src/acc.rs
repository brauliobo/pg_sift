//! The state of one aggregate of one group, and how rows and other states go into it.

use crate::float::{NanRule, f8_quiet, f8_takes};

const WIDE_NAN: i64 = i64::MIN;

const FSUM_BITS: i32 = 26;
const FSUM_MASK: u128 = (1 << FSUM_BITS) - 1;
const FSUM_COUNT_MASK: u64 = (1 << 48) - 1;
const FSUM_TOP_SHIFT: u32 = 48;
const FSUM_FLAG_SHIFT: u32 = 56;
const FSUM_NAN: u64 = 1;
const FSUM_PINF: u64 = 2;
const FSUM_NINF: u64 = 4;
const FSUM_POS_ZERO: u64 = 8;
const FSUM_FLAG_MASK: u64 = 15 << FSUM_FLAG_SHIFT;

/// What `v0`, `v1` and `aux` hold depends on the [`AccOp`]; `n` counts the rows folded in.
///
/// C-ABI mirror of `AggAcc` (`src/agg/ffi.h`), whose fields the vector kernels read as well.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct Acc {
    pub n: i64,
    pub v0: u64,
    pub v1: i64,
    pub aux: i64,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum FoldErr {
    FloatOverflow,
    WideOverflow,
}

/// How two states of an aggregate become one.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum AccOp {
    None,
    Count,
    /// A finished `COUNT(DISTINCT)` of a part of the values that no other part has.
    CountPiece,
    /// 128 bits in `v0` and `v1`; `aux` counts the `NaN` rows.
    SumInt,
    /// 192 bits in `v0`, `v1` and `aux`.
    SumWide,
    /// The same digits for every order of the rows.
    SumF64,
    /// Added in the order of the rows.
    SumF64Row,
    MinInt,
    MaxInt,
    MinF64,
    MaxF64,
    /// `v0` orders the rows, `v1` is the value of the best one and `aux` tells that it is NULL.
    ArgMax,
    ArgMin,
}

/// The bin of the grid that holds the top bits of a finite number.
#[inline]
const fn fsum_bin(x: f64) -> i32 {
    (float_position(x) + 52) / FSUM_BITS
}

/// The position of the lowest mantissa bit, from 0 for the smallest number there is.
#[inline]
const fn float_position(x: f64) -> i32 {
    let exponent = ((x.to_bits() >> 52) & 0x7ff) as i32;
    if exponent == 0 { 0 } else { exponent - 1 }
}

/// A finite number as three bins of the grid, the highest one being `top`.
#[inline]
const fn fsum_split(x: f64, top: i32) -> [i64; 3] {
    let bits = x.to_bits();
    let implicit = if (bits >> 52) & 0x7ff == 0 { 0 } else { 1 << 52 };
    let mantissa = (bits & ((1 << 52) - 1)) | implicit;
    let shift = float_position(x) - FSUM_BITS * (top - 2);
    let aligned = if shift >= 0 {
        (mantissa as u128) << shift
    } else if shift > -64 {
        (mantissa >> -shift) as u128
    } else {
        0
    };
    let high = (aligned >> (2 * FSUM_BITS)) as i64;
    let middle = ((aligned >> FSUM_BITS) & FSUM_MASK) as i64;
    let low = (aligned & FSUM_MASK) as i64;
    if bits >> 63 == 0 { [high, middle, low] } else { [-high, -middle, -low] }
}

fn scale_by_power_of_two(mut x: f64, mut exponent: i32) -> f64 {
    if x == 0.0 {
        return x;
    }
    while exponent > 1023 {
        x *= f64::from_bits(2046 << 52);
        exponent -= 1023;
    }
    while exponent < -1022 {
        x *= f64::MIN_POSITIVE;
        exponent += 1022;
    }
    x * f64::from_bits(((exponent + 1023) as u64) << 52)
}

impl Acc {
    #[inline]
    pub const fn f64(&self) -> f64 {
        f64::from_bits(self.v0)
    }

    #[inline]
    pub const fn set_f64(&mut self, x: f64) {
        self.v0 = x.to_bits();
    }

    /// The sum of [`AccOp::SumF64Row`]; `-0.0` for no rows, which is what leaves the first one as it is.
    #[inline]
    pub const fn row_sum(&self) -> f64 {
        if self.n == 0 { -0.0 } else { self.f64() }
    }

    #[inline]
    pub const fn add_int(&mut self, x: i128) {
        let sum = (((self.v1 as u64 as u128) << 64) | self.v0 as u128).wrapping_add(x as u128);
        self.v0 = sum as u64;
        self.v1 = (sum >> 64) as i64;
    }

    /// Adds a 192-bit number, lowest limb first.
    #[inline]
    pub const fn add_wide(&mut self, limbs: [u64; 3]) -> Result<(), FoldErr> {
        if self.aux == WIDE_NAN {
            return Ok(());
        }
        let own = ((self.v1 as u64 as u128) << 64) | self.v0 as u128;
        let (sum, carry) = own.overflowing_add(((limbs[1] as u128) << 64) | limbs[0] as u128);
        let (top, overflow) = self.aux.overflowing_add(limbs[2] as i64);
        let (top, carry_overflow) = top.overflowing_add(carry as i64);
        if overflow || carry_overflow || top == WIDE_NAN {
            return Err(FoldErr::WideOverflow);
        }
        self.v0 = sum as u64;
        self.v1 = (sum >> 64) as i64;
        self.aux = top;
        Ok(())
    }

    #[inline]
    pub const fn add_wide_int(&mut self, x: i128) -> Result<(), FoldErr> {
        self.add_wide([x as u64, (x >> 64) as u64, (x >> 127) as u64])
    }

    /// Notes rows that are `NaN`, which PostgreSQL's `numeric` has and an integer has not.
    #[inline]
    pub const fn add_nan_rows(&mut self, wide: bool, rows: u64) {
        if rows == 0 {
            return;
        }
        self.aux = if wide { WIDE_NAN } else { self.aux + rows as i64 };
    }

    /// Offers a row to [`AccOp::ArgMax`] or [`AccOp::ArgMin`]; the first of equal rows stays.
    #[inline]
    pub const fn offer(&mut self, is_max: bool, order: u64, value: i64, value_null: bool) {
        self.keep_best(is_max, &Self { n: 1, v0: order, v1: value, aux: value_null as i64 });
    }

    #[inline]
    const fn keep_best(&mut self, is_max: bool, other: &Self) {
        if other.n == 0 {
            return;
        }
        let better = if is_max { other.v0 > self.v0 } else { other.v0 < self.v0 };
        let n = self.n + other.n;
        if self.n == 0 || better {
            *self = *other;
        }
        self.n = n;
    }

    /// The number of rows of an [`AccOp::SumF64`], whose `n` also holds the grid position and the flags.
    #[inline]
    pub const fn fsum_rows(&self) -> i64 {
        (self.n as u64 & FSUM_COUNT_MASK) as i64
    }

    #[inline]
    pub const fn fsum_top(&self) -> i32 {
        ((self.n as u64 >> FSUM_TOP_SHIFT) & 0xff) as i32 - 1
    }

    #[inline]
    const fn fsum_set_top(&mut self, top: i32) {
        self.n = (self.n as u64 & !(0xff << FSUM_TOP_SHIFT) | ((top + 1) as u64) << FSUM_TOP_SHIFT) as i64;
    }

    #[inline]
    const fn fsum_set_flag(&mut self, flag: u64) {
        self.n |= (flag << FSUM_FLAG_SHIFT) as i64;
    }

    #[inline]
    pub const fn fsum_has_nan(&self) -> bool {
        (self.n as u64 >> FSUM_FLAG_SHIFT) & FSUM_NAN != 0
    }

    #[inline]
    const fn fsum_set_nan(&mut self, nan: f64) {
        (self.v0, self.v1, self.aux) = (nan.to_bits(), 0, 0);
        self.fsum_set_top(-1);
        self.fsum_set_flag(FSUM_NAN);
    }

    #[inline]
    const fn fsum_nan(&self) -> f64 {
        if self.fsum_rows() == 1 { self.f64() } else { f8_quiet(self.f64()) }
    }

    /// Moves the grid up, so that a number with the bin `top` fits; the lowest bins fall off.
    #[inline]
    pub const fn fsum_raise(&mut self, top: i32) {
        let current = self.fsum_top();
        if current >= 0 {
            let bins = Self::fsum_shift([self.v0 as i64, self.v1, self.aux], top - current);
            (self.v0, self.v1, self.aux) = (bins[0] as u64, bins[1], bins[2]);
        }
        self.fsum_set_top(top);
    }

    #[inline]
    const fn fsum_shift(bins: [i64; 3], by: i32) -> [i64; 3] {
        match by {
            0 => bins,
            1 => [0, bins[0], bins[1]],
            2 => [0, 0, bins[0]],
            _ => [0; 3],
        }
    }

    #[inline]
    const fn fsum_add_bins(&mut self, bins: [i64; 3]) {
        self.v0 = (self.v0 as i64 + bins[0]) as u64;
        self.v1 += bins[1];
        self.aux += bins[2];
    }

    /// Adds one number to an [`AccOp::SumF64`]. The caller counts the row in `n`.
    #[inline]
    pub fn add_f64(&mut self, x: f64, nan: NanRule) {
        if self.fsum_has_nan() {
            if x.is_nan() {
                self.fsum_set_nan(nan.fold(self.fsum_nan(), x));
            }
        } else {
            self.fsum_put(x);
        }
    }

    /// Like [`Self::add_f64`], for a sum that has no `NaN` yet.
    #[inline]
    pub const fn fsum_put(&mut self, x: f64) {
        if x.is_nan() {
            self.fsum_set_nan(x);
        } else if x.is_infinite() {
            self.fsum_set_flag(if x > 0.0 { FSUM_PINF } else { FSUM_NINF });
        } else if x != 0.0 {
            let top = fsum_bin(x);
            if top > self.fsum_top() {
                self.fsum_raise(top);
            }
            self.fsum_add_bins(fsum_split(x, self.fsum_top()));
        } else if x.is_sign_positive() {
            self.fsum_set_flag(FSUM_POS_ZERO);
        }
    }

    /// Adds the sum of `rows` numbers without a `NaN` that are all multiples of the unit of `bin`.
    #[inline]
    pub const fn fsum_add_bin(&mut self, sum: f64, bin: i32, positive_zero: bool, rows: i64) {
        if positive_zero {
            self.fsum_set_flag(FSUM_POS_ZERO);
        }
        if bin >= 0 && sum != 0.0 {
            if bin > self.fsum_top() {
                self.fsum_raise(bin);
            }
            let unit = f64::from_bits(((1023 + 1074 - bin * FSUM_BITS) as u64) << 52);
            self.fsum_add_bins(Self::fsum_shift([(sum * unit) as i64, 0, 0], self.fsum_top() - bin));
        }
        self.n += rows;
    }

    /// The rounded sum. It is infinite, too, when the finite numbers add up to more than a `float8` holds.
    pub fn fsum_total(&self) -> f64 {
        let flags = self.n as u64 >> FSUM_FLAG_SHIFT;
        if flags & FSUM_NAN != 0 {
            return self.fsum_nan();
        }
        match (flags & FSUM_PINF != 0, flags & FSUM_NINF != 0) {
            (true, true) => return f64::INFINITY - f64::INFINITY,
            (true, false) => return f64::INFINITY,
            (false, true) => return f64::NEG_INFINITY,
            (false, false) => {}
        }
        let top = self.fsum_top();
        if top < 0 {
            return if flags & FSUM_POS_ZERO != 0 { 0.0 } else { -0.0 };
        }
        let high = i128::from(self.v0 as i64) << (2 * FSUM_BITS);
        let digits = high + (i128::from(self.v1) << FSUM_BITS) + i128::from(self.aux);
        scale_by_power_of_two(digits as f64, FSUM_BITS * (top - 2) - 1074)
    }

    pub fn fsum_value(&self) -> Result<f64, FoldErr> {
        let total = self.fsum_total();
        let infinite_rows = self.n as u64 >> FSUM_FLAG_SHIFT & (FSUM_PINF | FSUM_NINF) != 0;
        if total.is_infinite() && !infinite_rows { Err(FoldErr::FloatOverflow) } else { Ok(total) }
    }

    pub const fn words(&self) -> [u64; 4] {
        [self.n as u64, self.v0, self.v1 as u64, self.aux as u64]
    }

    pub const fn from_words([n, v0, v1, aux]: [u64; 4]) -> Self {
        Self { n: n as i64, v0, v1: v1 as i64, aux: aux as i64 }
    }

    /// Lets a row replace the minimum or maximum. The caller counts the row in `n` afterwards.
    #[inline]
    pub fn offer_f64(&mut self, is_min: bool, x: f64) {
        if self.n == 0 || f8_takes(x, self.f64(), is_min) {
            self.set_f64(x);
        }
    }

    /// See [`Self::offer_f64`].
    #[inline]
    pub const fn offer_int(&mut self, is_min: bool, x: i64) {
        let current = self.v0 as i64;
        if self.n == 0 || if is_min { x < current } else { x > current } {
            self.v0 = x as u64;
        }
    }

    /// The [`AccOp::SumF64`] of `rows` rows of which only the sum is known.
    pub const fn of_f64_sum(sum: f64, rows: i64) -> Self {
        let mut acc = Self { n: rows, v0: 0, v1: 0, aux: 0 };
        if rows > 0 {
            acc.fsum_put(sum);
        }
        acc
    }

    /// [`Self::merge`] for [`AccOp::SumF64`], which cannot fail.
    #[inline]
    pub fn fsum_merge(&mut self, other: &Self, nan: NanRule) {
        let rows = self.fsum_rows() + other.fsum_rows();
        let flags = (self.n | other.n) as u64 & FSUM_FLAG_MASK;
        let top = other.fsum_top();
        if other.fsum_has_nan() {
            let folded = if self.fsum_has_nan() { nan.fold(self.fsum_nan(), other.fsum_nan()) } else { other.f64() };
            self.fsum_set_nan(folded);
        } else if !self.fsum_has_nan() && top >= 0 {
            if top > self.fsum_top() {
                self.fsum_raise(top);
            }
            let bins = [other.v0 as i64, other.v1, other.aux];
            self.fsum_add_bins(Self::fsum_shift(bins, self.fsum_top() - top));
        }
        self.n = (self.n as u64 & !(FSUM_COUNT_MASK | FSUM_FLAG_MASK) | rows as u64 | flags) as i64;
    }

    /// [`Self::merge`] for [`AccOp::SumInt`], which cannot fail.
    #[inline]
    pub const fn merge_int(&mut self, other: &Self) {
        self.add_int((other.v1 as i128) << 64 | other.v0 as i128);
        self.count(other);
    }

    /// Adds the rows that `other` stands for.
    #[inline]
    pub fn merge(&mut self, op: AccOp, nan: NanRule, other: &Self) -> Result<(), FoldErr> {
        match op {
            AccOp::None => {}
            AccOp::Count => self.count(other),
            AccOp::CountPiece => {
                self.v0 = self.v0.wrapping_add(other.v0);
                self.aux |= other.aux;
            }
            AccOp::SumInt => self.merge_int(other),
            AccOp::SumWide => {
                self.n += other.n;
                if other.aux == WIDE_NAN {
                    self.aux = WIDE_NAN;
                } else {
                    self.add_wide([other.v0, other.v1 as u64, other.aux as u64])?;
                }
            }
            AccOp::SumF64 => self.fsum_merge(other, nan),
            AccOp::SumF64Row => {
                self.set_f64(nan.add(self.row_sum(), other.row_sum()).ok_or(FoldErr::FloatOverflow)?);
                self.count(other);
            }
            AccOp::MinInt => self.replace(other, (other.v0 as i64) < self.v0 as i64),
            AccOp::MaxInt => self.replace(other, other.v0 as i64 > self.v0 as i64),
            AccOp::MinF64 => self.replace(other, f8_takes(other.f64(), self.f64(), true)),
            AccOp::MaxF64 => self.replace(other, f8_takes(other.f64(), self.f64(), false)),
            AccOp::ArgMax => self.keep_best(true, other),
            AccOp::ArgMin => self.keep_best(false, other),
        }
        Ok(())
    }

    #[inline]
    const fn count(&mut self, other: &Self) {
        self.n += other.n;
        self.aux += other.aux;
    }

    #[inline]
    const fn replace(&mut self, other: &Self, takes: bool) {
        if other.n != 0 && (self.n == 0 || takes) {
            self.v0 = other.v0;
        }
        self.count(other);
    }
}
