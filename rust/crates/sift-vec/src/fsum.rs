//! Floating-point summation accumulators (`FSumState`, `NeumaierSum`, `FloatSumAcc`)
//! and ABI-compatible 32-byte `RawAcc32`.
//!
//! Mirrors `src/agg/accumulator.h` and `src/agg/ffi.h`.

use sift_host::SiftError;
use sift_simd::agg as simd_agg;

use crate::float_ord::{NanFoldTable, NanOp, f8_add, f8_inf_nan, f8_quiet, ldexp_f64};

/// 32-byte ABI-compatible raw accumulator slot (`AggAcc` in `src/agg/ffi.h`).
#[repr(C, align(8))]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RawAcc32 {
    pub n: i64,
    pub v0: u64,
    pub v1: i64,
    pub aux: i64,
}

const _: () = assert!(core::mem::size_of::<RawAcc32>() == 32);

const FSUM_BITS: i32 = 26;
const FSUM_MASK: u128 = (1u128 << FSUM_BITS) - 1;
const FSUM_COUNT_MASK: u64 = (1u64 << 48) - 1;
const FSUM_TOP_SHIFT: u32 = 48;
const FSUM_FLAG_SHIFT: u32 = 56;
const FSUM_FLAG_NAN: u8 = 1;
const FSUM_FLAG_PINF: u8 = 2;
const FSUM_FLAG_NINF: u8 = 4;
const FSUM_FLAG_POS_ZERO: u8 = 8;
const FSUM_F8_SAFE_TOP: i32 = 79;
const FSUM_F4_SAFE_TOP: i32 = 44;

/// Top bin index for a finite non-zero IEEE-754 `f64` value in the 26-bit fixed grid.
#[inline]
pub fn fsum_top_of(x: f64) -> i32 {
    let u = x.to_bits();
    let e = ((u >> 52) & 0x7FF) as i32;
    let pos = if e != 0 { e - 1 } else { 0 };
    (pos + 52) / FSUM_BITS
}

/// Decomposes finite non-zero `x` into signed 3-bin deltas aligned to `top`.
#[inline]
pub fn fsum_split_cols(x: f64, top: i32) -> [i64; 3] {
    let u = x.to_bits();
    let e = ((u >> 52) & 0x7FF) as i32;
    let m = (u & ((1u64 << 52) - 1)) | if e != 0 { 1u64 << 52 } else { 0 };
    let pos = if e != 0 { e - 1 } else { 0 };
    let s = pos - FSUM_BITS * (top - 2);
    let t: u128 = if s >= 0 {
        u128::from(m) << (s as u32)
    } else if -s < 64 {
        u128::from(m >> ((-s) as u32))
    } else {
        0
    };
    let d0 = (t >> (2 * FSUM_BITS as u32)) as i64;
    let d1 = ((t >> (FSUM_BITS as u32)) & FSUM_MASK) as i64;
    let d2 = (t & FSUM_MASK) as i64;
    if (u >> 63) != 0 {
        [-d0, -d1, -d2]
    } else {
        [d0, d1, d2]
    }
}

/// Floating-point summation strategy for `AggAcc::SumF64` / `AvgAcc::F64`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum FloatSumMode {
    /// Order-independent 3-bin 26-bit fixed-grid accumulator (`src/agg/accumulator.h`).
    #[default]
    FSumGrid,
    /// Neumaier compensated summation (`sum + compensation`).
    Neumaier,
    /// Strict PostgreSQL row-order `float8pl` summation (`sift.agg_exact_float`).
    ExactRowOrder,
    /// Fixed 8-lane SIMD reduction tree (`sift_simd::agg::sum_f64`).
    FastTree,
}

/// 3-bin 26-bit fixed-grid order-independent float8 sum (`src/agg/accumulator.h`).
#[derive(Clone, Copy, Debug)]
pub struct FSumState {
    count: u64,
    top: i32,
    flags: u8,
    cols: [i64; 3],
    nan_bits: u64,
}

impl Default for FSumState {
    fn default() -> Self {
        Self::EMPTY
    }
}

impl FSumState {
    pub const EMPTY: Self = Self {
        count: 0,
        top: -1,
        flags: 0,
        cols: [0; 3],
        nan_bits: 0,
    };

    #[inline]
    pub const fn count(&self) -> i64 {
        self.count as i64
    }

    #[inline]
    pub const fn top(&self) -> i32 {
        self.top
    }

    #[inline]
    pub const fn has_nan(&self) -> bool {
        (self.flags & FSUM_FLAG_NAN) != 0
    }

    #[inline]
    pub const fn may_overflow(&self, is_float4: bool) -> bool {
        self.top
            >= if is_float4 {
                FSUM_F4_SAFE_TOP
            } else {
                FSUM_F8_SAFE_TOP
            }
    }

    fn shift_cols(c: &mut [i64; 3], delta: i32) {
        for k in (0..3).rev() {
            let ki = k as i32;
            c[k] = if ki >= delta {
                c[(ki - delta) as usize]
            } else {
                0
            };
        }
    }

    fn raise(&mut self, new_top: i32) {
        if self.top >= 0 {
            Self::shift_cols(&mut self.cols, new_top - self.top);
        }
        self.top = new_top;
    }

    fn deposit(&mut self, x: f64) {
        let top = fsum_top_of(x);
        if top > self.top {
            self.raise(top);
        }
        let [d0, d1, d2] = fsum_split_cols(x, self.top);
        self.cols[0] += d0;
        self.cols[1] += d1;
        self.cols[2] += d2;
    }

    fn set_nan(&mut self, nan: f64) {
        self.nan_bits = nan.to_bits();
        self.cols = [0; 3];
        self.top = -1;
        self.flags |= FSUM_FLAG_NAN;
    }

    fn nan_sum(&self) -> f64 {
        let nan = f64::from_bits(self.nan_bits);
        if self.count == 1 { nan } else { f8_quiet(nan) }
    }

    fn put_no_nan(&mut self, x: f64) {
        if x.is_nan() {
            self.set_nan(x);
        } else if x.is_infinite() {
            self.flags |= if x.is_sign_positive() {
                FSUM_FLAG_PINF
            } else {
                FSUM_FLAG_NINF
            };
        } else if x != 0.0 {
            self.deposit(x);
        } else if x.is_sign_positive() {
            self.flags |= FSUM_FLAG_POS_ZERO;
        }
    }

    /// Adds one float8 value into the fixed-grid accumulator and increments `count`.
    pub fn add(&mut self, x: f64, op: NanOp, table: NanFoldTable) {
        if !self.has_nan() {
            self.put_no_nan(x);
        } else if x.is_nan() {
            let folded = table.fold(op, self.nan_sum(), x);
            self.set_nan(folded);
        }
        self.count += 1;
    }

    /// Associative merge of another `FSumState` into `self`.
    pub fn combine(&mut self, other: &Self, op: NanOp, table: NanFoldTable) {
        if other.count == 0 {
            return;
        }
        let new_count = self.count + other.count;
        let combined_flags = self.flags | other.flags;
        if other.has_nan() {
            let nan = if self.has_nan() {
                table.fold(op, self.nan_sum(), other.nan_sum())
            } else {
                f64::from_bits(other.nan_bits)
            };
            self.set_nan(nan);
        } else if !self.has_nan() && other.top >= 0 {
            if other.top > self.top {
                self.raise(other.top);
            }
            let mut sc = other.cols;
            Self::shift_cols(&mut sc, self.top - other.top);
            for (dst, &src) in self.cols.iter_mut().zip(sc.iter()) {
                *dst += src;
            }
        }
        self.count = new_count;
        self.flags = combined_flags;
    }

    /// Computes the nearest IEEE-754 `f64` without overflow error check (`fsum_value_unchecked`).
    pub fn value_unchecked(&self) -> f64 {
        if (self.flags & FSUM_FLAG_NAN) != 0 {
            return self.nan_sum();
        }
        let both_inf = FSUM_FLAG_PINF | FSUM_FLAG_NINF;
        if (self.flags & both_inf) == both_inf {
            return f8_inf_nan();
        }
        if (self.flags & both_inf) != 0 {
            return if (self.flags & FSUM_FLAG_PINF) != 0 {
                f64::INFINITY
            } else {
                f64::NEG_INFINITY
            };
        }
        if self.top < 0 {
            return if (self.flags & FSUM_FLAG_POS_ZERO) != 0 {
                0.0
            } else {
                -0.0
            };
        }
        let t: i128 = (i128::from(self.cols[0]) << (2 * FSUM_BITS))
            + (i128::from(self.cols[1]) << FSUM_BITS)
            + i128::from(self.cols[2]);
        ldexp_f64(t as f64, FSUM_BITS * (self.top - 2) - 1074)
    }

    /// Computes the finalized `f64` sum, raising `Range` on finite overflow (`fsum_value`).
    pub fn value(&self) -> Result<f64, SiftError> {
        let s = self.value_unchecked();
        if s.is_infinite() && (self.flags & (FSUM_FLAG_PINF | FSUM_FLAG_NINF)) == 0 {
            return Err(SiftError::Range {
                msg: "value out of range: overflow".to_owned(),
            });
        }
        Ok(s)
    }

    /// Packs into the exact 32-byte `RawAcc32` bit layout of `src/agg/accumulator.h`.
    pub const fn to_raw32(&self) -> RawAcc32 {
        let top_enc = ((self.top + 1) as u64) & 0xFF;
        let n = (self.count & FSUM_COUNT_MASK)
            | (top_enc << FSUM_TOP_SHIFT)
            | ((self.flags as u64) << FSUM_FLAG_SHIFT);
        let (v0, v1, aux) = if self.has_nan() {
            (self.nan_bits, 0, 0)
        } else {
            (self.cols[0] as u64, self.cols[1], self.cols[2])
        };
        RawAcc32 {
            n: n as i64,
            v0,
            v1,
            aux,
        }
    }

    /// Unpacks from a 32-byte `RawAcc32` slot.
    pub const fn from_raw32(raw: RawAcc32) -> Self {
        let nu = raw.n as u64;
        let count = nu & FSUM_COUNT_MASK;
        let top = (((nu >> FSUM_TOP_SHIFT) & 0xFF) as i32) - 1;
        let flags = (nu >> FSUM_FLAG_SHIFT) as u8;
        let (cols, nan_bits) = if (flags & FSUM_FLAG_NAN) != 0 {
            ([0; 3], raw.v0)
        } else {
            ([raw.v0 as i64, raw.v1, raw.aux], 0)
        };
        Self {
            count,
            top,
            flags,
            cols,
            nan_bits,
        }
    }
}

/// Neumaier compensated floating-point summation with exact special-value handling.
#[derive(Clone, Copy, Debug)]
pub struct NeumaierSum {
    pub count: i64,
    sum: f64,
    comp: f64,
    flags: u8,
    nan_bits: u64,
}

impl Default for NeumaierSum {
    fn default() -> Self {
        Self::EMPTY
    }
}

impl NeumaierSum {
    pub const EMPTY: Self = Self {
        count: 0,
        sum: 0.0,
        comp: 0.0,
        flags: 0,
        nan_bits: 0,
    };

    pub fn add(&mut self, x: f64, op: NanOp, table: NanFoldTable) {
        if x.is_nan() {
            if (self.flags & FSUM_FLAG_NAN) == 0 {
                self.nan_bits = x.to_bits();
                self.flags |= FSUM_FLAG_NAN;
            } else {
                let prev = if self.count == 1 {
                    f64::from_bits(self.nan_bits)
                } else {
                    f8_quiet(f64::from_bits(self.nan_bits))
                };
                self.nan_bits = table.fold(op, prev, x).to_bits();
            }
            self.count += 1;
            return;
        }
        if (self.flags & FSUM_FLAG_NAN) != 0 {
            self.count += 1;
            return;
        }
        if x.is_infinite() {
            self.flags |= if x.is_sign_positive() {
                FSUM_FLAG_PINF
            } else {
                FSUM_FLAG_NINF
            };
            self.count += 1;
            return;
        }
        if x == 0.0 && x.is_sign_positive() {
            self.flags |= FSUM_FLAG_POS_ZERO;
        }
        let t = self.sum + x;
        if self.sum.abs() >= x.abs() {
            self.comp += (self.sum - t) + x;
        } else {
            self.comp += (x - t) + self.sum;
        }
        self.sum = t;
        self.count += 1;
    }

    pub fn combine(&mut self, other: &Self, op: NanOp, table: NanFoldTable) {
        if other.count == 0 {
            return;
        }
        let prev_count = self.count;
        let combined_flags = self.flags | other.flags;
        if (other.flags & FSUM_FLAG_NAN) != 0 {
            let onan = if other.count == 1 {
                f64::from_bits(other.nan_bits)
            } else {
                f8_quiet(f64::from_bits(other.nan_bits))
            };
            if (self.flags & FSUM_FLAG_NAN) != 0 {
                let snan = if prev_count == 1 {
                    f64::from_bits(self.nan_bits)
                } else {
                    f8_quiet(f64::from_bits(self.nan_bits))
                };
                self.nan_bits = table.fold(op, snan, onan).to_bits();
            } else {
                self.nan_bits = onan.to_bits();
            }
            self.flags = combined_flags;
            self.count = prev_count + other.count;
            return;
        }
        if (self.flags & FSUM_FLAG_NAN) != 0 {
            self.flags = combined_flags;
            self.count = prev_count + other.count;
            return;
        }
        self.flags = combined_flags;
        if (combined_flags & (FSUM_FLAG_PINF | FSUM_FLAG_NINF)) == 0 {
            let mut tmp = *self;
            tmp.add(other.sum, op, table);
            tmp.add(other.comp, op, table);
            self.sum = tmp.sum;
            self.comp = tmp.comp;
        }
        self.count = prev_count + other.count;
    }

    pub fn value(&self) -> Result<f64, SiftError> {
        if (self.flags & FSUM_FLAG_NAN) != 0 {
            let nan = f64::from_bits(self.nan_bits);
            return Ok(if self.count == 1 { nan } else { f8_quiet(nan) });
        }
        let both_inf = FSUM_FLAG_PINF | FSUM_FLAG_NINF;
        if (self.flags & both_inf) == both_inf {
            return Ok(f8_inf_nan());
        }
        if (self.flags & both_inf) != 0 {
            return Ok(if (self.flags & FSUM_FLAG_PINF) != 0 {
                f64::INFINITY
            } else {
                f64::NEG_INFINITY
            });
        }
        let v = self.sum + self.comp;
        if v.is_infinite() {
            return Err(SiftError::Range {
                msg: "value out of range: overflow".to_owned(),
            });
        }
        if v == 0.0 && (self.flags & FSUM_FLAG_POS_ZERO) == 0 && self.sum == 0.0 && self.comp == 0.0
        {
            return Ok(-0.0);
        }
        Ok(v)
    }
}

/// Unified floating-point sum accumulator supporting all 4 `FloatSumMode`s.
#[derive(Clone, Copy, Debug)]
pub struct FloatSumAcc {
    pub mode: FloatSumMode,
    pub nan_op: NanOp,
    pub nan_table: NanFoldTable,
    pub count: i64,
    fsum: FSumState,
    neumaier: NeumaierSum,
    running: f64,
    overflowed: bool,
}

impl FloatSumAcc {
    pub const fn new(mode: FloatSumMode, nan_op: NanOp) -> Self {
        Self {
            mode,
            nan_op,
            nan_table: NanFoldTable::DEFAULT,
            count: 0,
            fsum: FSumState::EMPTY,
            neumaier: NeumaierSum::EMPTY,
            running: -0.0,
            overflowed: false,
        }
    }

    pub fn add(&mut self, x: f64) -> Result<(), SiftError> {
        match self.mode {
            FloatSumMode::FSumGrid => {
                self.fsum.add(x, self.nan_op, self.nan_table);
                self.count = self.fsum.count();
                Ok(())
            }
            FloatSumMode::Neumaier => {
                self.neumaier.add(x, self.nan_op, self.nan_table);
                self.count = self.neumaier.count;
                Ok(())
            }
            FloatSumMode::ExactRowOrder => {
                if self.count == 0 {
                    self.running = x;
                } else {
                    self.running = f8_add(self.nan_op, self.nan_table, self.running, x)?;
                }
                self.count += 1;
                Ok(())
            }
            FloatSumMode::FastTree => {
                if self.count == 0 {
                    self.running = x;
                } else {
                    self.running += x;
                }
                self.count += 1;
                Ok(())
            }
        }
    }

    /// Vectorized batch fold using `sift_simd::agg::sum_f64` for `FastTree`, or
    /// exact per-row fold for compensated / row-order modes.
    pub fn fold_slice(
        &mut self,
        vals: &[f64],
        mask: Option<&[u64]>,
        active_count: i64,
    ) -> Result<(), SiftError> {
        if active_count == 0 {
            return Ok(());
        }
        if self.mode == FloatSumMode::FastTree {
            let init = if self.count == 0 { 0.0 } else { self.running };
            self.running = simd_agg::sum_f64(vals, mask, init);
            self.count += active_count;
            return Ok(());
        }
        for (i, &x) in vals.iter().enumerate() {
            let selected = match mask {
                None => true,
                Some(m) => ((m[i >> 6] >> (i & 63)) & 1) != 0,
            };
            if selected {
                self.add(x)?;
            }
        }
        Ok(())
    }

    pub fn combine(&mut self, other: &Self) -> Result<(), SiftError> {
        if other.count == 0 {
            return Ok(());
        }
        if self.mode != other.mode {
            return Err(SiftError::Invariant {
                msg: format!(
                    "cannot combine FloatSumAcc of differing modes ({:?} vs {:?})",
                    self.mode, other.mode
                ),
            });
        }
        match self.mode {
            FloatSumMode::FSumGrid => {
                self.fsum.combine(&other.fsum, self.nan_op, self.nan_table);
                self.count = self.fsum.count();
            }
            FloatSumMode::Neumaier => {
                self.neumaier
                    .combine(&other.neumaier, self.nan_op, self.nan_table);
                self.count = self.neumaier.count;
            }
            FloatSumMode::ExactRowOrder => {
                let a = if self.count == 0 { -0.0 } else { self.running };
                let b = other.running;
                self.running = f8_add(self.nan_op, self.nan_table, a, b)?;
                self.count += other.count;
            }
            FloatSumMode::FastTree => {
                self.running = if self.count == 0 {
                    other.running
                } else {
                    self.running + other.running
                };
                self.count += other.count;
            }
        }
        self.overflowed |= other.overflowed;
        Ok(())
    }

    pub fn value(&self) -> Result<Option<f64>, SiftError> {
        if self.count == 0 {
            return Ok(None);
        }
        match self.mode {
            FloatSumMode::FSumGrid => self.fsum.value().map(Some),
            FloatSumMode::Neumaier => self.neumaier.value().map(Some),
            FloatSumMode::ExactRowOrder | FloatSumMode::FastTree => Ok(Some(self.running)),
        }
    }
}
