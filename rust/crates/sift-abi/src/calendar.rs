//! Proleptic Gregorian calendar over the PostgreSQL epoch (`src/core/calendar.h`).
//!
//! A month id counts months from January 2000.

/// Days from 1970-01-01 to 2000-01-01.
pub const DAYS_1970_TO_2000: i64 = 10_957;

/// Days from 0000-03-01 to 1970-01-01.
const DAYS_TO_1970: i64 = 719_468;

/// Quotient rounded toward negative infinity (`sift_pag_floor_div`).
#[inline]
pub const fn floor_div(a: i64, b: i64) -> i64 {
    let q = a / b;
    if a % b != 0 && (a < 0) != (b < 0) {
        q - 1
    } else {
        q
    }
}

/// `(year, month 1..=12, day 1..=31)` of a day count since 1970-01-01.
#[inline]
pub const fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + DAYS_TO_1970;
    let era = floor_div(z, 146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + (month <= 2) as i64, month, day)
}

/// Day count since 1970-01-01 of a civil date.
#[inline]
pub const fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - (month <= 2) as i64;
    let era = floor_div(y, 400);
    let yoe = y - era * 400;
    let mp = if month > 2 { month - 3 } else { month + 9 } as i64;
    let doy = (153 * mp + 2) / 5 + day as i64 - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - DAYS_TO_1970
}

/// Month id of a PostgreSQL `date` (`sift_pag_date_month`).
#[inline]
pub const fn date_month(pg_day: i32) -> i32 {
    let (y, m, _) = civil_from_days(pg_day as i64 + DAYS_1970_TO_2000);
    ((y - 2000) * 12 + m as i64 - 1) as i32
}

/// PostgreSQL `date` of the first day of a month id (`sift_pag_month_first_day`).
#[inline]
pub const fn month_first_day(month_id: i32) -> i32 {
    let years = floor_div(month_id as i64, 12);
    let month = (month_id as i64 - years * 12) as u32 + 1;
    (days_from_civil(2000 + years, month, 1) - DAYS_1970_TO_2000) as i32
}

/// Month id of a PostgreSQL `timestamp`.
#[inline]
pub const fn timestamp_month(ts: i64) -> i32 {
    date_month(floor_div(ts, crate::pg::USECS_PER_DAY) as i32)
}
