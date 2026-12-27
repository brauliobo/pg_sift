//! `date_bin()` vector kernel with `BinSpan` fast caching, exact 128-bit Lemire
//! remainder, `date_trunc('month')` calendar path, and exact 128-bit numeric average.
//!
//! Mirrors `src/agg/win/datebin.h`, `src/agg/win/datebin.c`, and `src/agg/tseries_fast.c`.

use sift_agg_vexpr::{END_TS_US, MIN_TS_US, TS_NEG_INF, TS_POS_INF, VxUnit, vcal_date_trunc};
use sift_vec::BitMask2048;

/// Sentinel negative stride indicating `date_trunc('month')` calendar binning.
pub(crate) const DATEBIN_MONTH_STRIDE: i64 = -1;

/// Status returned by `date_bin()` matching PostgreSQL's exact error ordering.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum DateBinStatus {
    #[default]
    Ok = 0,
    OriginRange = 1,
    StrideMonths = 2,
    IntervalRange = 3,
    StrideNotPositive = 4,
    TsRange = 5,
}

impl DateBinStatus {
    pub(crate) const fn message(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::OriginRange => "origin out of range",
            Self::StrideMonths => {
                "timestamps cannot be binned into intervals containing months or years"
            }
            Self::IntervalRange => "interval out of range",
            Self::StrideNotPositive => "stride must be greater than zero",
            Self::TsRange => "timestamp out of range",
        }
    }
}

#[inline]
pub(crate) const fn ts_is_finite(ts: i64) -> bool {
    ts != TS_NEG_INF && ts != TS_POS_INF
}

/// Exact `a % d` for `d > 1` using Lemire's 128-bit reciprocal direct remainder.
#[inline]
const fn fast_mod64(a: u64, recip: u128, d: u64) -> u64 {
    let low = recip.wrapping_mul(a as u128);
    let bottom = ((low as u64 as u128) * (d as u128)) >> 64;
    let top = ((low >> 64) as u64 as u128) * (d as u128);
    ((bottom + top) >> 64) as u64
}

/// Prepared `date_bin(stride, source, origin)` specification (`SiftDateBin`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DateBin {
    pub stride_us: i64,
    pub origin: i64,
    pub stride_status: DateBinStatus,
    recip: u128,
}

impl DateBin {
    /// Evaluates `date_bin` for a single timestamp `ts`.
    pub(crate) fn eval_one(&self, ts: i64) -> Result<i64, DateBinStatus> {
        if !ts_is_finite(ts) {
            return Ok(ts);
        }
        if self.stride_status != DateBinStatus::Ok {
            return Err(self.stride_status);
        }
        datebin_row(ts, self.origin, self.stride_us, self.recip)
    }
}

/// Evaluates `date_bin` (or `date_trunc('month')` when `stride == DATEBIN_MONTH_STRIDE`)
/// for a single timestamp.
pub fn datebin_row(ts: i64, origin: i64, stride: i64, recip: u128) -> Result<i64, DateBinStatus> {
    if !ts_is_finite(ts) {
        return Ok(ts);
    }
    if stride == DATEBIN_MONTH_STRIDE {
        return trunc_month_utc(ts);
    }
    let Some(diff) = ts.checked_sub(origin) else {
        return Err(DateBinStatus::IntervalRange);
    };
    let rem = if recip != 0 && diff >= 0 {
        fast_mod64(diff as u64, recip, stride as u64) as i64
    } else {
        diff % stride
    };
    let mut res = origin.wrapping_add(diff - rem);
    if rem < 0 {
        let Some(adj) = res.checked_sub(stride) else {
            return Err(DateBinStatus::TsRange);
        };
        if !(MIN_TS_US..END_TS_US).contains(&adj) {
            return Err(DateBinStatus::TsRange);
        }
        res = adj;
    }
    Ok(res)
}

fn trunc_month_utc(ts: i64) -> Result<i64, DateBinStatus> {
    let input = [ts];
    let mut out = [0i64];
    let active = BitMask2048::all_set(1);
    if vcal_date_trunc(&input, 1, VxUnit::Month, None, &active, &mut out).is_some() {
        return Err(DateBinStatus::TsRange);
    }
    Ok(out[0])
}

/// Exact 128-bit numeric average (`sift_numavg_exact`), avoiding `f64` drift.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NumAvgExact {
    pub neg: bool,
    pub mag: u128,
    pub scale: i32,
}

fn u128_digits(mut v: u128) -> i32 {
    let mut d = 0i32;
    loop {
        d += 1;
        v /= 10;
        if v == 0 {
            break;
        }
    }
    d
}

fn u128_pow10(e: i32) -> u128 {
    let mut p = 1u128;
    for _ in 0..e {
        p *= 10;
    }
    p
}

fn numvar_lead(m: u128, scale: i32) -> (i32, i32) {
    if m == 0 {
        return (0, 0);
    }
    let e10 = u128_digits(m) - 1 - scale;
    let w = if e10 >= 0 { e10 / 4 } else { -((-e10 + 3) / 4) };
    let sh = scale + 4 * w;
    let first = if sh >= 0 {
        (m / u128_pow10(sh)) as i32
    } else {
        (m * u128_pow10(-sh)) as i32
    };
    (w, first)
}

fn select_div_scale(m: u128, sum_scale: i32, count: u64) -> i32 {
    let (w1, f1) = numvar_lead(m, sum_scale);
    let (w2, f2) = numvar_lead(u128::from(count), 0);
    let mut qweight = w1 - w2;
    if f1 <= f2 {
        qweight -= 1;
    }
    let rscale = (16 - qweight * 4).max(sum_scale).max(0);
    rscale.min(1000)
}

/// Exact 128-bit numeric average matching PostgreSQL's `select_div_scale`
/// and half-away-from-zero rounding (`sift_numavg_exact`).
/// Returns `(scale, Some(NumAvgExact))` when it fits 128 bits, or `(scale, None)` on overflow.
pub fn numavg_exact_pg(sum: i128, count: u64, sum_scale: i32) -> (i32, Option<NumAvgExact>) {
    let neg = sum < 0;
    let m = sum.unsigned_abs();
    let rscale = select_div_scale(m, sum_scale, count);
    if count == 0 {
        return (rscale, None);
    }
    let d_cnt = u128::from(count);
    let mut q = m / d_cnt;
    let mut r = m % d_cnt;
    for _ in sum_scale..rscale {
        r *= 10;
        let d = r / d_cnt;
        r %= d_cnt;
        if q > (u128::MAX - d) / 10 {
            return (rscale, None);
        }
        q = q * 10 + d;
    }
    if r * 2 >= d_cnt {
        if q == u128::MAX {
            return (rscale, None);
        }
        q += 1;
    }
    (
        rscale,
        Some(NumAvgExact {
            neg: neg && q != 0,
            mag: q,
            scale: rscale,
        }),
    )
}
