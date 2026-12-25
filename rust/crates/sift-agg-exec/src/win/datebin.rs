//! `date_bin()` vector kernel with `BinSpan` fast caching, exact 128-bit Lemire
//! remainder, `date_trunc('month')` calendar path, and exact 128-bit numeric average.
//!
//! Mirrors `src/agg/win/datebin.h`, `src/agg/win/datebin.c`, and `src/agg/tseries_fast.c`.

use sift_agg_vexpr::{
    END_TS_US, MIN_TS_US, TS_NEG_INF, TS_POS_INF, USECS_PER_DAY, VxUnit, vcal_date_trunc,
};
use sift_vec::{BatchSel, BitMask2048, ColData, ColVec, Interval16};

/// Sentinel negative stride indicating `date_trunc('month')` calendar binning.
pub const DATEBIN_MONTH_STRIDE: i64 = -1;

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
    pub const fn message(self) -> &'static str {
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

    pub const fn sqlstate(self) -> &'static str {
        match self {
            Self::Ok => "00000",
            Self::StrideMonths => "0A000",
            Self::StrideNotPositive => "22023",
            Self::OriginRange | Self::IntervalRange | Self::TsRange => "22008",
        }
    }
}

#[inline]
pub const fn ts_is_finite(ts: i64) -> bool {
    ts != TS_NEG_INF && ts != TS_POS_INF
}

#[inline]
const fn recip_of(d: u64) -> u128 {
    u128::MAX / (d as u128) + 1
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
    /// Compiles a PostgreSQL `Interval16` stride + `origin` timestamp into a [`DateBin`].
    pub fn from_interval(stride: Interval16, origin: i64) -> Self {
        if !ts_is_finite(origin) {
            return Self {
                stride_us: 0,
                origin,
                stride_status: DateBinStatus::OriginRange,
                recip: 0,
            };
        }
        if stride.month != 0 {
            return Self {
                stride_us: 0,
                origin,
                stride_status: DateBinStatus::StrideMonths,
                recip: 0,
            };
        }
        let Some(day_us) = i64::from(stride.day).checked_mul(USECS_PER_DAY) else {
            return Self {
                stride_us: 0,
                origin,
                stride_status: DateBinStatus::IntervalRange,
                recip: 0,
            };
        };
        let Some(stride_us) = stride.time.checked_add(day_us) else {
            return Self {
                stride_us: 0,
                origin,
                stride_status: DateBinStatus::IntervalRange,
                recip: 0,
            };
        };
        Self::from_checked_stride(stride_us, origin)
    }

    const fn from_checked_stride(stride_us: i64, origin: i64) -> Self {
        if stride_us <= 0 {
            return Self {
                stride_us,
                origin,
                stride_status: DateBinStatus::StrideNotPositive,
                recip: 0,
            };
        }
        let recip = if stride_us > 1 {
            recip_of(stride_us as u64)
        } else {
            0
        };
        Self {
            stride_us,
            origin,
            stride_status: DateBinStatus::Ok,
            recip,
        }
    }

    /// Creates a fixed positive microsecond stride `date_bin`.
    pub const fn fixed_us(stride_us: i64, origin: i64) -> Self {
        if !ts_is_finite(origin) {
            return Self {
                stride_us: 0,
                origin,
                stride_status: DateBinStatus::OriginRange,
                recip: 0,
            };
        }
        Self::from_checked_stride(stride_us, origin)
    }

    /// Creates a `date_trunc('month', ts)` calendar binner (`DATEBIN_MONTH_STRIDE`).
    pub const fn month() -> Self {
        Self {
            stride_us: DATEBIN_MONTH_STRIDE,
            origin: 0,
            stride_status: DateBinStatus::Ok,
            recip: 0,
        }
    }

    /// Evaluates `date_bin` for a single timestamp `ts`.
    pub fn eval_one(&self, ts: i64) -> Result<i64, DateBinStatus> {
        if !ts_is_finite(ts) {
            return Ok(ts);
        }
        if self.stride_status != DateBinStatus::Ok {
            return Err(self.stride_status);
        }
        datebin_row(ts, self.origin, self.stride_us, self.recip)
    }

    /// Evaluates `date_bin` across active non-NULL rows of `in_col`, using a `BinSpan`
    /// two-comparison fast cache for sorted/clustered time series.
    ///
    /// On error, stops immediately and returns `Err((first_failing_row, status))`.
    pub fn eval_batch(
        &self,
        bs: &BatchSel,
        in_col: &ColVec<'_>,
        out: &mut [i64],
    ) -> Result<(), (u32, DateBinStatus)> {
        let ColData::I64(xs) = in_col.data else {
            return Ok(());
        };
        let is_month = self.stride_us == DATEBIN_MONTH_STRIDE;
        let reach = if self.origin < 0 {
            i64::MAX.saturating_add(self.origin).saturating_add(1)
        } else {
            i64::MAX
        };
        let mut span_lo = i64::MAX;
        let mut span_hi = i64::MIN;

        for r in bs.iter() {
            let idx = usize::from(r);
            if !in_col.valid.is_valid(idx) {
                continue;
            }
            let ts = xs[idx];
            if ts >= span_lo && ts < span_hi {
                out[idx] = span_lo;
                continue;
            }
            if !ts_is_finite(ts) {
                out[idx] = ts;
                continue;
            }
            let binned = if is_month {
                let b = trunc_month_utc(ts).map_err(|st| (u32::from(r), st))?;
                span_lo = b;
                // Safe lower bound of a month is 28 days.
                span_hi = b.saturating_add(28 * USECS_PER_DAY);
                b
            } else {
                if self.stride_status != DateBinStatus::Ok {
                    return Err((u32::from(r), self.stride_status));
                }
                let b = datebin_row(ts, self.origin, self.stride_us, self.recip)
                    .map_err(|st| (u32::from(r), st))?;
                if (MIN_TS_US..END_TS_US).contains(&b) {
                    span_lo = b;
                    span_hi = b.saturating_add(self.stride_us).min(reach);
                }
                b
            };
            out[idx] = binned;
        }
        Ok(())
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

/// Computes PostgreSQL-style `numeric_avg(sum, count)` in 128-bit integer arithmetic
/// with half-away-from-zero rounding. Returns `None` if scaling would overflow `u128`.
pub fn numavg_exact(sum: i128, count: u64, sum_scale: i32) -> Option<NumAvgExact> {
    if count == 0 {
        return None;
    }
    let neg = sum < 0;
    let abs_sum = sum.unsigned_abs();
    // PG numeric_avg selects at least 16 fractional digits when dividing integers,
    // capped to avoid u128 overflow.
    let target_scale = sum_scale.max(16);
    let extra = target_scale.saturating_sub(sum_scale);
    let mut scaled = abs_sum;
    for _ in 0..extra {
        scaled = scaled.checked_mul(10)?;
    }
    let d = u128::from(count);
    let q = scaled / d;
    let r = scaled % d;
    // Half away from zero.
    let rounded = if r.saturating_mul(2) >= d {
        q.checked_add(1)?
    } else {
        q
    };
    Some(NumAvgExact {
        neg: neg && rounded != 0,
        mag: rounded,
        scale: target_scale,
    })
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
