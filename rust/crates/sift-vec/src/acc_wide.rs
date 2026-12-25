//! 192-bit wide numeric accumulator (`AccWide`) and Welford / Youngs-Cramer
//! variance & stddev accumulator (`WelfordAcc`).
//!
//! Mirrors `src/agg/acc_wide.h` and `SiftMom` in `src/agg/group/ext.h`.

use sift_host::SiftError;

use crate::float_ord::{PgWireDigits, wide_to_pg_digits};
use crate::fsum::RawAcc32;
use crate::vec::Num256;

/// Sentinel top limb marking a 192-bit `AccWide` sum as `NaN` (`AGGW_NAN = PG_INT64_MIN`).
pub const AGGW_NAN: i64 = i64::MIN;

/// Exact 192-bit two's complement signed accumulator for derived numeric products
/// (`AGGA_SUM_WIDE`, `src/agg/acc_wide.h`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AccWide {
    pub count: i64,
    pub l0: u64,
    pub l1: u64,
    pub l2: i64,
}

impl AccWide {
    pub const ZERO: Self = Self {
        count: 0,
        l0: 0,
        l1: 0,
        l2: 0,
    };

    #[inline]
    pub const fn is_nan(&self) -> bool {
        self.l2 == AGGW_NAN
    }

    #[inline]
    pub fn set_nan(&mut self) {
        self.l2 = AGGW_NAN;
    }

    #[inline]
    pub fn add_nan(&mut self) {
        self.count += 1;
        self.l2 = AGGW_NAN;
    }

    /// Adds a signed 192-bit two's complement integer `(l0, l1, l2)` to the running sum.
    pub fn add_raw(&mut self, l0: u64, l1: u64, l2: i64) -> Result<(), SiftError> {
        if self.is_nan() {
            return Ok(());
        }
        let lo_a = (u128::from(self.l1) << 64) | u128::from(self.l0);
        let lo_b = (u128::from(l1) << 64) | u128::from(l0);
        let (sum, carry) = lo_a.overflowing_add(lo_b);
        let top = self
            .l2
            .checked_add(l2)
            .and_then(|t| t.checked_add(i64::from(carry)))
            .ok_or_else(wide_overflow_err)?;
        if top == AGGW_NAN {
            return Err(wide_overflow_err());
        }
        self.l0 = sum as u64;
        self.l1 = (sum >> 64) as u64;
        self.l2 = top;
        Ok(())
    }

    #[inline]
    pub fn add_i64(&mut self, x: i64) -> Result<(), SiftError> {
        let sign = x >> 63;
        self.add_raw(x as u64, sign as u64, sign)?;
        self.count += 1;
        Ok(())
    }

    #[inline]
    pub fn add_i128(&mut self, x: i128) -> Result<(), SiftError> {
        let lo = x as u64;
        let hi = (x >> 64) as i64;
        self.add_raw(lo, hi as u64, hi >> 63)?;
        self.count += 1;
        Ok(())
    }

    #[inline]
    pub fn add_num256(&mut self, x: &Num256) -> Result<(), SiftError> {
        self.add_raw(x.0[0], x.0[1], x.0[2] as i64)?;
        self.count += 1;
        Ok(())
    }

    pub fn combine(&mut self, other: &Self) -> Result<(), SiftError> {
        self.count += other.count;
        if other.is_nan() {
            self.set_nan();
            Ok(())
        } else {
            self.add_raw(other.l0, other.l1, other.l2)
        }
    }

    #[inline]
    pub const fn fits_i128(&self) -> bool {
        !self.is_nan() && self.l2 == ((self.l1 as i64) >> 63)
    }

    #[inline]
    pub const fn to_i128(&self) -> Option<i128> {
        if self.fits_i128() {
            Some((((self.l1 as u128) << 64) | (self.l0 as u128)) as i128)
        } else {
            None
        }
    }

    pub fn to_pg_digits(&self, scale: u16) -> PgWireDigits {
        if self.is_nan() {
            PgWireDigits::nan()
        } else {
            wide_to_pg_digits(self.l0, self.l1, self.l2, scale)
        }
    }

    pub const fn to_raw32(&self) -> RawAcc32 {
        RawAcc32 {
            n: self.count,
            v0: self.l0,
            v1: self.l1 as i64,
            aux: self.l2,
        }
    }

    pub const fn from_raw32(raw: RawAcc32) -> Self {
        Self {
            count: raw.n,
            l0: raw.v0,
            l1: raw.v1 as u64,
            l2: raw.aux,
        }
    }
}

fn wide_overflow_err() -> SiftError {
    SiftError::Range {
        msg: "a sum of a numeric expression is out of the range the aggregate scan computes"
            .to_owned(),
    }
}

/// Finalizer kind for variance / standard deviation (`SiftMomFinal`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum MomKind {
    VarPop = 0,
    VarSamp = 1,
    StddevPop = 2,
    StddevSamp = 3,
}

/// PostgreSQL `float8_accum` / `float8_combine` Welford/Youngs-Cramer state (`SiftMom`, 32 bytes).
#[repr(C, align(8))]
#[derive(Clone, Copy, Debug, Default)]
pub struct WelfordAcc {
    pub n: i64,
    pub sx: f64,
    pub sxx: f64,
    pub flags: i64,
}

const _: () = assert!(core::mem::size_of::<WelfordAcc>() == 32);

const MOM_OVERFLOW: i64 = 1;

impl WelfordAcc {
    pub const EMPTY: Self = Self {
        n: 0,
        sx: 0.0,
        sxx: 0.0,
        flags: 0,
    };

    #[inline]
    pub const fn overflowed(&self) -> bool {
        (self.flags & MOM_OVERFLOW) != 0
    }

    /// Incorporates one `f64` observation matching PostgreSQL `float8_accum` (`sift_mom_add`).
    ///
    /// Uses separate multiply and subtract (`(x * n) - sx`) to preserve
    /// `-ffp-contract=off` float determinism across x86-64 and AArch64.
    pub fn add(&mut self, x: f64) {
        let n0 = self.n as f64;
        let n = n0 + 1.0;
        let sx = self.sx + x;
        if self.n > 0 {
            let tmp = (x * n) - sx;
            self.sxx += (tmp * tmp) / (n * n0);
            if sx.is_infinite() || self.sxx.is_infinite() {
                if !self.sx.is_infinite() && !x.is_infinite() {
                    self.flags |= MOM_OVERFLOW;
                }
                self.sxx = f64::NAN;
            }
        } else if x.is_nan() || x.is_infinite() {
            self.sxx = f64::NAN;
        }
        self.sx = sx;
        self.n += 1;
    }

    /// Parallel-safe Chan/PostgreSQL `float8_combine` merge (`sift_mom_merge`).
    pub fn merge(&mut self, other: &Self) {
        if other.n == 0 {
            return;
        }
        if self.n == 0 {
            *self = *other;
            return;
        }
        let n1 = self.n as f64;
        let n2 = other.n as f64;
        let sx = self.sx + other.sx;
        let tmp = self.sx / n1 - other.sx / n2;
        let scale = (n1 / (n1 + n2)) * n2;
        let sxx = self.sxx + other.sxx + tmp * scale * tmp;
        if (sx.is_infinite() && !self.sx.is_infinite() && !other.sx.is_infinite())
            || (sxx.is_infinite() && !self.sxx.is_infinite() && !other.sxx.is_infinite())
        {
            self.flags |= MOM_OVERFLOW;
        }
        self.flags |= other.flags;
        self.n += other.n;
        self.sx = sx;
        self.sxx = sxx;
    }

    /// Returns `true` when `Sx` or `Sxx` has overflowed or could overflow upon merging.
    pub fn may_overflow(&self) -> bool {
        self.overflowed() || !(self.sx.abs() < 2.0f64.powi(400) && self.sxx < 2.0f64.powi(800))
    }

    /// Computes final variance or stddev (`sift_mom_final`), returning `Ok(None)` for SQL NULL.
    pub fn finalize(&self, kind: MomKind) -> Result<Option<f64>, SiftError> {
        if self.overflowed() {
            return Err(SiftError::Range {
                msg: "value out of range: overflow".to_owned(),
            });
        }
        let is_samp = matches!(kind, MomKind::VarSamp | MomKind::StddevSamp);
        if self.n == 0 || (is_samp && self.n == 1) {
            return Ok(None);
        }
        let denom = if is_samp {
            (self.n as f64) - 1.0
        } else {
            self.n as f64
        };
        let v = self.sxx / denom;
        let out = match kind {
            MomKind::StddevPop | MomKind::StddevSamp => v.sqrt(),
            MomKind::VarPop | MomKind::VarSamp => v,
        };
        Ok(Some(out))
    }
}
