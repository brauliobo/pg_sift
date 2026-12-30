//! Variance and standard deviation accumulator, as PostgreSQL computes it.

use sift_host::SiftError;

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
    pub const EMPTY: Self = Self { n: 0, sx: 0.0, sxx: 0.0, flags: 0 };

    #[inline]
    pub(crate) const fn overflowed(&self) -> bool {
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

    /// Computes final variance or stddev (`sift_mom_final`), returning `Ok(None)` for SQL NULL.
    pub fn finalize(&self, kind: MomKind) -> Result<Option<f64>, SiftError> {
        if self.overflowed() {
            return Err(SiftError::range("value out of range: overflow"));
        }
        let is_samp = matches!(kind, MomKind::VarSamp | MomKind::StddevSamp);
        if self.n == 0 || (is_samp && self.n == 1) {
            return Ok(None);
        }
        let denom = if is_samp { (self.n as f64) - 1.0 } else { self.n as f64 };
        let v = self.sxx / denom;
        let out = match kind {
            MomKind::StddevPop | MomKind::StddevSamp => v.sqrt(),
            MomKind::VarPop | MomKind::VarSamp => v,
        };
        Ok(Some(out))
    }
}
