//! Safe vectorized `date_bin` / calendar-trunc batch kernels with reciprocal fast-mod
//! and monotonic span caching.
//!
//! Backs `agg_exec_f2_ffi::tseries_win` (`sift_datebin_batch_run`) with zero `unsafe`.

use sift_vec::{VEC_LEN, VEC_WORDS};

use crate::cal::{END_TS_US, MIN_TS_US, TS_NEG_INF, TS_POS_INF, USECS_PER_DAY};

pub const DATEBIN_MONTH: i64 = -1;
pub const DATEBIN_WEEK: i64 = -2;
pub const DATEBIN_QUARTER: i64 = -3;
pub const DATEBIN_YEAR: i64 = -4;
const MONTH_MAX_DAYS: i64 = 31;

pub const DATEBIN_TS_RANGE: u32 = 5;
pub const DATEBIN_INTERVAL_RANGE: u32 = 3;

#[inline]
pub(crate) const fn ts_is_finite(ts: i64) -> bool {
    ts != TS_NEG_INF && ts != TS_POS_INF
}

#[inline]
pub const fn recip_of(d: u64) -> u128 {
    u128::MAX / (d as u128) + 1
}

#[inline]
pub const fn fast_mod64(a: u64, recip: u128, d: u64) -> u64 {
    let low = recip.wrapping_mul(a as u128);
    let bottom = ((low as u64 as u128) * (d as u128)) >> 64;
    let top = (((low >> 64) as u64) as u128) * (d as u128);
    ((bottom + top) >> 64) as u64
}

/// Computes fixed-stride `date_bin(stride, ts, origin)` using reciprocal fast-mod when `diff >= 0`.
#[inline]
pub fn datebin_fixed_row(ts: i64, origin: i64, stride: i64, recip: u128) -> Result<i64, u32> {
    if !ts_is_finite(ts) {
        return Ok(ts);
    }
    let Some(diff) = ts.checked_sub(origin) else {
        return Err(DATEBIN_INTERVAL_RANGE);
    };
    let rem = if recip != 0 && diff >= 0 {
        fast_mod64(diff as u64, recip, stride as u64) as i64
    } else {
        diff % stride
    };
    let mut result = origin.wrapping_add(diff - rem);
    if rem < 0 {
        match result.checked_sub(stride) {
            Some(r) if (MIN_TS_US..END_TS_US).contains(&r) => result = r,
            _ => return Err(DATEBIN_TS_RANGE),
        }
    }
    Ok(result)
}

/// Iterates active rows in a batch selection (`has_sel` / `all_active` / `mask`),
/// stopping on the first `Err(status)`.
pub(crate) fn for_each_sel_row<F>(
    n_raw: u16,
    n_active: u16,
    has_sel: bool,
    all_active: bool,
    sel: &[u16],
    mask: &[u64; VEC_WORDS],
    mut f: F,
) -> Option<u32>
where
    F: FnMut(usize) -> Result<(), u32>,
{
    let nr = usize::from(n_raw).min(VEC_LEN);
    if has_sel {
        let na = usize::from(n_active).min(VEC_LEN).min(sel.len());
        for &raw in &sel[..na] {
            let r = usize::from(raw);
            if r < nr
                && let Err(st) = f(r)
            {
                return Some(st);
            }
        }
    } else if all_active {
        for r in 0..nr {
            if let Err(st) = f(r) {
                return Some(st);
            }
        }
    } else {
        let nw = nr.div_ceil(64);
        for (w, &mw) in mask.iter().enumerate().take(nw) {
            let mut bits = mw;
            while bits != 0 {
                let r = w * 64 + bits.trailing_zeros() as usize;
                bits &= bits - 1;
                if r < nr
                    && let Err(st) = f(r)
                {
                    return Some(st);
                }
            }
        }
    }
    None
}

#[inline]
fn is_valid_row(valid: Option<&[u64]>, r: usize) -> bool {
    match valid {
        None => true,
        Some(vs) => ((vs.get(r >> 6).copied().unwrap_or(0) >> (r & 63)) & 1) != 0,
    }
}

/// Runs calendar-granularity (`month`/`week`/`quarter`/`year`) binning across active rows.
/// Returns `Ok(())` or `Err((status, err_row))`.
pub fn datebin_batch_calendar(
    stride: i64,
    n_raw: u16,
    n_active: u16,
    has_sel: bool,
    all_active: bool,
    sel: &[u16],
    mask: &[u64; VEC_WORDS],
    xs: &[i64],
    valid: Option<&[u64]>,
    dst: &mut [i64],
    cal_trunc: impl Fn(i64, i64) -> Option<i64>,
) -> Result<(), (u32, u32)> {
    let mut span_lo = i64::MAX;
    let mut span_hi = i64::MIN;
    let mut bad_row = 0u32;
    let err = for_each_sel_row(n_raw, n_active, has_sel, all_active, sel, mask, |r| {
        if !is_valid_row(valid, r) {
            return Ok(());
        }
        let ts = xs[r];
        if ts >= span_lo && ts < span_hi {
            dst[r] = span_lo;
            return Ok(());
        }
        if !ts_is_finite(ts) {
            dst[r] = ts;
            return Ok(());
        }
        let Some(lo) = cal_trunc(ts, stride) else {
            bad_row = r as u32;
            return Err(DATEBIN_TS_RANGE);
        };
        dst[r] = lo;
        if stride == DATEBIN_MONTH
            && let Some(hi) = cal_trunc(lo.saturating_add(MONTH_MAX_DAYS * USECS_PER_DAY), stride)
        {
            span_lo = lo;
            span_hi = hi;
        }
        Ok(())
    });
    match err {
        None => Ok(()),
        Some(st) => Err((st, bad_row)),
    }
}

#[derive(Debug)]
pub struct DatebinBatchFixedArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub stride: i64,
    pub origin: i64,
    pub n_raw: u16,
    pub n_active: u16,
    pub has_sel: bool,
    pub all_active: bool,
    pub sel: &'a0 [u16],
    pub mask: &'a1 [u64; VEC_WORDS],
    pub xs: &'a2 [i64],
    pub valid: Option<&'a3 [u64]>,
    pub dst: &'a4 mut [i64],
}
/// Runs fixed-stride `date_bin` across active rows with monotonic span caching.
/// Returns `Ok(())` or `Err((status, err_row))`.
pub fn datebin_batch_fixed(
    DatebinBatchFixedArgs {
        stride,
        origin,
        n_raw,
        n_active,
        has_sel,
        all_active,
        sel,
        mask,
        xs,
        valid,
        dst,
    }: DatebinBatchFixedArgs<'_, '_, '_, '_, '_>,
) -> Result<(), (u32, u32)> {
    let reach = if origin < 0 {
        i64::MAX + origin + 1
    } else {
        i64::MAX
    };
    let recip = if stride > 1 {
        recip_of(stride as u64)
    } else {
        0
    };
    let mut span_lo = i64::MAX;
    let mut span_hi = i64::MIN;
    let mut bad_row = 0u32;
    let err = for_each_sel_row(n_raw, n_active, has_sel, all_active, sel, mask, |r| {
        if !is_valid_row(valid, r) {
            return Ok(());
        }
        let ts = xs[r];
        if ts >= span_lo && ts < span_hi {
            dst[r] = span_lo;
            return Ok(());
        }
        match datebin_fixed_row(ts, origin, stride, recip) {
            Ok(v) => {
                dst[r] = v;
                if ts_is_finite(ts) && (MIN_TS_US..END_TS_US).contains(&v) {
                    span_lo = v;
                    span_hi = v.saturating_add(stride).min(reach);
                }
                Ok(())
            }
            Err(st) => {
                bad_row = r as u32;
                Err(st)
            }
        }
    });
    match err {
        None => Ok(()),
        Some(st) => Err((st, bad_row)),
    }
}
