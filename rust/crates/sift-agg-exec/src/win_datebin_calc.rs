//! Pure-Rust date-binning timestamp/calendar conversion and stride validation
//! (`#![forbid(unsafe_code)]`).

use sift_agg_vexpr::{END_TS_US, MIN_TS_US, USECS_PER_DAY};

pub const SDB_OK_CODE: u32 = 0;
pub const SDB_ORIGIN_RANGE: u32 = 1;
pub const SDB_STRIDE_MONTHS: u32 = 2;
pub const SDB_INTERVAL_RANGE: u32 = 3;
pub const SDB_STRIDE_NOT_POSITIVE: u32 = 4;
pub const SDB_TS_RANGE: u32 = 5;

#[inline]
pub const fn ts_finite(t: i64) -> bool {
    t != i64::MIN && t != i64::MAX
}

#[inline]
pub fn calendar_date_timestamp(day: i64) -> Option<i64> {
    if day == i64::from(i32::MIN) {
        Some(i64::MIN)
    } else if day == i64::from(i32::MAX) {
        Some(i64::MAX)
    } else if !(MIN_TS_US / USECS_PER_DAY..END_TS_US / USECS_PER_DAY).contains(&day) {
        None
    } else {
        Some(day * USECS_PER_DAY)
    }
}

/// Validate a date_bin stride (`month`, `day`, `time_us`) against an `origin`
/// timestamp, returning `(status_code, stride_us)`.
#[inline]
pub fn validate_datebin_stride(origin: i64, month: i32, day: i32, time_us: i64) -> (u32, i64) {
    if !ts_finite(origin) {
        (SDB_ORIGIN_RANGE, 0)
    } else if month != 0 {
        (SDB_STRIDE_MONTHS, 0)
    } else {
        match i64::from(day)
            .checked_mul(USECS_PER_DAY)
            .and_then(|d| d.checked_add(time_us))
        {
            None => (SDB_INTERVAL_RANGE, 0),
            Some(us) if us <= 0 => (SDB_STRIDE_NOT_POSITIVE, 0),
            Some(us) => (SDB_OK_CODE, us),
        }
    }
}

/// Convert a binned timestamp back to a PG calendar date when `out_date` is set.
#[inline]
pub const fn timestamp_to_calendar_date(res: i64) -> i64 {
    if ts_finite(res) {
        let q = res / USECS_PER_DAY;
        (if res % USECS_PER_DAY < 0 { q - 1 } else { q }) as i32 as i64
    } else if res == i64::MIN {
        i32::MIN as i64
    } else {
        i32::MAX as i64
    }
}
