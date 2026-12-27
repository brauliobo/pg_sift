//! Branchless proleptic Gregorian calendar kernels (`date_trunc`, `EXTRACT`,
//! `date -> timestamp[tz]`) and piecewise `ZoneOff` timezone offset tables.
//!
//! Exact safe port of `src/core/zoneoff.c` and `src/agg/vexpr/cal.c`, using
//! Howard Hinnant's 400-year era algorithms and `±Infinity` PostgreSQL sentinels.

use sift_vec::{BitMask2048, VEC_LEN, vec_word_count};

/// Microseconds per day (`USECS_PER_DAY`).
pub use sift_abi::pg::USECS_PER_DAY;

/// Microseconds per hour.
pub use sift_abi::pg::USECS_PER_HOUR;
/// Microseconds per minute.
pub(crate) const USECS_PER_MINUTE: i64 = 60_000_000;
/// Microseconds per second.
pub(crate) const USECS_PER_SECOND: i64 = 1_000_000;
/// Minimum valid PostgreSQL timestamp (`4713-01-01 BC` in us since `2000-01-01`).
pub const MIN_TS_US: i64 = -211_813_488_000_000_000;
/// Exclusive upper bound of valid PostgreSQL timestamps (`294277-01-01 AD`).
pub const END_TS_US: i64 = 9_223_371_331_200_000_000;
/// Offset from Unix epoch (1970-01-01) to PostgreSQL epoch (2000-01-01) in microseconds.
pub(crate) const PG_EPOCH_UNIX_US: i64 = 946_684_800_000_000;
/// Offset from Unix epoch (1970-01-01) to PostgreSQL epoch (2000-01-01) in seconds.
pub(crate) const PG_EPOCH_UNIX_S: i64 = 946_684_800;
/// Minimum date (days since 2000-01-01) convertible to a valid PostgreSQL timestamp.
pub(crate) const DATE_TS_FIRST: i32 = -2_451_545;
/// Exclusive upper bound of dates convertible to a valid PostgreSQL timestamp.
pub(crate) const DATE_TS_END: i32 = 106_751_983;

/// PostgreSQL `-Infinity` timestamp sentinel.
pub const TS_NEG_INF: i64 = i64::MIN;
/// PostgreSQL `+Infinity` timestamp sentinel.
pub const TS_POS_INF: i64 = i64::MAX;
/// PostgreSQL `-Infinity` date sentinel.
pub(crate) const DATE_NEG_INF: i32 = i32::MIN;
/// PostgreSQL `+Infinity` date sentinel.
pub(crate) const DATE_POS_INF: i32 = i32::MAX;

const DAYS_TO_0000_03_01: i32 = 730_425;
const BIAS_LIMIT: u64 = 300_000_000_000_000_000;
const MONDAY_US: u64 = 2 * (USECS_PER_DAY as u64);

const PERIOD_US: [u64; 5] = [
    1_000_000,
    60_000_000,
    3_600_000_000,
    86_400_000_000,
    604_800_000_000,
];

/// Truncation granularity for `date_trunc` (`SiftVxUnit`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum VxUnit {
    Second = 0,
    Minute = 1,
    Hour = 2,
    Day = 3,
    Week = 4,
    Month = 5,
    Quarter = 6,
    Year = 7,
}

/// Extracted calendar field for `EXTRACT(field FROM ...)` (`SiftVxField`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum VxField {
    Year = 0,
    Quarter = 1,
    Month = 2,
    Day = 3,
    Dow = 4,
    IsoDow = 5,
    Doy = 6,
    Hour = 7,
    Minute = 8,
    Epoch = 9,
}

impl VxField {
    #[inline]
    pub const fn is_wide(self, is_date: bool) -> bool {
        matches!(self, Self::Epoch) && !is_date
    }

    #[inline]
    pub const fn scale(self, is_date: bool) -> i16 {
        if matches!(self, Self::Epoch) && !is_date {
            6
        } else {
            0
        }
    }

    #[inline]
    pub(crate) const fn keeps_infinity(self) -> bool {
        matches!(self, Self::Year | Self::Epoch)
    }
}

/// One constant-offset interval of a timezone: active for UTC instants `>= from_us`.
///
/// `local_us = instant_us + offset_us` (so UTC-5 has `offset_us = -5 * USECS_PER_HOUR`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ZonePiece {
    pub from_us: i64,
    pub offset_us: i64,
}

/// Piecewise constant-offset timezone table (`ZoneOff` in `src/core/ffi.h`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ZoneOff {
    pieces: Vec<ZonePiece>,
}

impl ZoneOff {
    /// UTC zone (constant offset 0).
    pub(crate) fn utc() -> Self {
        Self::fixed_secs(0)
    }

    /// Fixed-offset zone (positive east of UTC, e.g. `+3600` for UTC+1, `-18000` for UTC-5).
    pub(crate) fn fixed_secs(offset_secs: i64) -> Self {
        Self {
            pieces: vec![ZonePiece {
                from_us: i64::MIN,
                offset_us: offset_secs.saturating_mul(USECS_PER_SECOND),
            }],
        }
    }

    /// Builds a piecewise timezone table from transitions sorted by ascending `from_us`.
    pub fn from_pieces(mut pieces: Vec<ZonePiece>) -> Self {
        sift_host::sort::sort_by_key(&mut pieces[..], |p| p.from_us);
        if pieces.is_empty() {
            return Self::utc();
        }
        Self { pieces }
    }

    /// Index of the piece containing UTC instant `t` (clamped to first/last piece).
    fn piece_index(&self, t: i64) -> usize {
        let mut lo = 0usize;
        let mut hi = self.pieces.len() - 1;
        while lo < hi {
            let mid = (lo + hi + 1) >> 1;
            if self.pieces[mid].from_us <= t {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        lo
    }

    /// Offset in microseconds at UTC instant `instant_us` (`zone_offset_at`).
    #[inline]
    pub(crate) fn offset_at(&self, instant_us: i64) -> i64 {
        self.pieces[self.piece_index(instant_us)].offset_us
    }

    /// Offset in microseconds for local wall-clock time `local_us` (`zone_local_offset`).
    ///
    /// Mirrors PostgreSQL `DetermineTimeZoneOffset`:
    /// - Fall-back overlap (local time names two instants): picks the later piece.
    /// - Spring-forward gap (local time names no instant): picks the offset before the change.
    pub(crate) fn local_offset(&self, local_us: i64) -> i64 {
        let n = self.pieces.len();
        let near = self.piece_index(local_us);
        let first = near.saturating_sub(2);
        let last = (near + 2).min(n - 1);
        let mut gap = near;

        for i in (first..=last).rev() {
            let off = self.pieces[i].offset_us;
            let t = local_us.wrapping_sub(off);
            let after_start = t >= self.pieces[i].from_us;
            let before_next = i + 1 == n || t < self.pieces[i + 1].from_us;
            if after_start && before_next {
                return off;
            }
            if i + 1 < n
                && t >= self.pieces[i + 1].from_us
                && local_us.wrapping_sub(self.pieces[i + 1].offset_us) < self.pieces[i + 1].from_us
            {
                gap = i;
            }
        }
        self.pieces[gap].offset_us
    }
}

#[inline]
pub(crate) const fn is_special_ts(v: i64) -> bool {
    v == TS_NEG_INF || v == TS_POS_INF
}

#[inline]
pub(crate) const fn is_special_date(v: i32) -> bool {
    v == DATE_NEG_INF || v == DATE_POS_INF
}

#[inline]
pub(crate) const fn is_valid_timestamp(ts: i64) -> bool {
    ts >= MIN_TS_US && ts < END_TS_US
}

/// Branchless Howard Hinnant civil date `(year, month 1..=12, day 1..=31)` from
/// PostgreSQL days since `2000-01-01` (`civil_from_days` in `src/agg/vexpr/cal.c`).
///
/// Astronomical year numbering is returned (`0` = 1 BCE, `-1` = 2 BCE, `1` = 1 CE).
#[inline]
pub(crate) const fn civil_from_days(days: i32) -> (i32, i32, i32) {
    let z = days.wrapping_add(DAYS_TO_0000_03_01);
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let mm = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if mm <= 2 { 1 } else { 0 };
    let dd = doy - (153 * mp + 2) / 5 + 1;
    (y, mm, dd)
}

/// Branchless Howard Hinnant inverse: PostgreSQL days since `2000-01-01` from
/// astronomical `(year, month 1..=12, day 1..=31)` (`days_from_civil`).
#[inline]
pub(crate) const fn days_from_civil(year: i32, month: i32, day: i32) -> i32 {
    let yy = year - if month <= 2 { 1 } else { 0 };
    let era = if yy >= 0 { yy } else { yy - 399 } / 400;
    let yoe = yy - era * 400;
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - DAYS_TO_0000_03_01
}

/// Converts a local microsecond timestamp `(ts + off)` into whole days since `2000-01-01`
/// using the exact reciprocal division from `ts_days` in `src/agg/vexpr/cal.c`.
#[inline]
const fn ts_to_days_one(ts: i64, off: i64) -> i32 {
    const PER: u64 = USECS_PER_DAY as u64;
    const RECIP: u64 = u64::MAX / PER;
    const K: u64 = BIAS_LIMIT / PER + 1;
    const BIAS: u64 = K * PER;

    let u = (ts as u64).wrapping_add(off as u64).wrapping_add(BIAS);
    let mut q = (((u as u128) * (RECIP as u128)) >> 64) as u64;
    if u.wrapping_sub(q.wrapping_mul(PER)) >= PER {
        q += 1;
    }
    ((q as i64).wrapping_sub(K as i64)) as i32
}

/// Cuts a local microsecond timestamp `(ts + off)` to a multiple of `per` from `shift`.
#[inline]
const fn trunc_fixed_one(ts: i64, off: i64, per: u64, shift: u64) -> i64 {
    let recip = u64::MAX / per;
    let bias = per * (BIAS_LIMIT / per + 1);
    let u = (ts as u64)
        .wrapping_add(off as u64)
        .wrapping_sub(shift)
        .wrapping_add(bias);
    let mut q = (((u as u128) * (recip as u128)) >> 64) as u64;
    if u.wrapping_sub(q.wrapping_mul(per)) >= per {
        q += 1;
    }
    q.wrapping_mul(per).wrapping_sub(bias).wrapping_add(shift) as i64
}

/// Converts PostgreSQL dates (`i32` days since 2000-01-01) to timestamps or timestamptz.
///
/// Preserves `±Infinity` and returns the earliest row in `chk` whose date is outside
/// valid timestamp bounds (`DATE_TS_FIRST..DATE_TS_END` or shifted outside valid range).
pub fn vcal_date_to_ts(
    a: &[i32],
    n_raw: u16,
    zone: Option<&ZoneOff>,
    chk: &BitMask2048,
    out: &mut [i64],
) -> Option<u32> {
    let n = usize::from(n_raw.min(VEC_LEN as u16));
    let mut ok = *chk;
    let mut first_bad: Option<u32> = None;

    for i in 0..n {
        let v = a[i];
        let inf = is_special_date(v);
        let out_of_range = !inf && !(DATE_TS_FIRST..DATE_TS_END).contains(&v);
        out[i] = if inf {
            if v == DATE_NEG_INF {
                TS_NEG_INF
            } else {
                TS_POS_INF
            }
        } else if out_of_range {
            0
        } else {
            i64::from(v) * USECS_PER_DAY
        };
        if out_of_range && chk.get(i) {
            if first_bad.is_none() {
                first_bad = Some(i as u32);
            }
            ok.clear(i);
        }
    }

    if let Some(z) = zone {
        let mut prev: Option<(i64, i64)> = None;
        for (i, slot) in out.iter_mut().enumerate().take(n) {
            if !ok.get(i) || is_special_ts(*slot) {
                continue;
            }
            let local = *slot;
            let off = match prev {
                Some((p_local, p_off)) if p_local == local => p_off,
                _ => {
                    let o = z.local_offset(local);
                    prev = Some((local, o));
                    o
                }
            };
            let shifted = local.wrapping_sub(off);
            *slot = shifted;
            if !is_valid_timestamp(shifted) {
                let row = i as u32;
                if first_bad.is_none_or(|b| row < b) {
                    first_bad = Some(row);
                }
            }
        }
    }

    first_bad
}

/// Evaluates `date_trunc(unit, ts)` over `0..n_raw`.
///
/// Preserves `±Infinity`. Returns the earliest row in `chk` whose truncated result
/// falls below `MIN_TS_US` (`E_TSRANGE`).
pub fn vcal_date_trunc(
    a: &[i64],
    n_raw: u16,
    unit: VxUnit,
    zone: Option<&ZoneOff>,
    chk: &BitMask2048,
    out: &mut [i64],
) -> Option<u32> {
    let n = usize::from(n_raw.min(VEC_LEN as u16));
    let mut offs = vec![0i64; n];
    let mut prev_local: Option<(i64, i64)> = None;

    if let Some(z) = zone {
        for i in 0..n {
            if chk.get(i) && !is_special_ts(a[i]) {
                offs[i] = z.offset_at(a[i]);
            }
        }
    }

    let mut first_bad: Option<u32> = None;
    let is_fixed = (unit as usize) <= (VxUnit::Week as usize);

    for i in 0..n {
        let v = a[i];
        if is_special_ts(v) {
            out[i] = v;
            continue;
        }
        let local_trunc = if is_fixed {
            let per = PERIOD_US[unit as usize];
            let shift = if unit == VxUnit::Week { MONDAY_US } else { 0 };
            trunc_fixed_one(v, offs[i], per, shift)
        } else {
            let days = ts_to_days_one(v, offs[i]);
            let (y, m, _dd) = civil_from_days(days);
            let tm = match unit {
                VxUnit::Quarter => ((m - 1) / 3) * 3 + 1,
                VxUnit::Year => 1,
                _ => m,
            };
            i64::from(days_from_civil(y, tm, 1)) * USECS_PER_DAY
        };

        let final_ts = if let Some(z) = zone {
            let off_back = if (unit as u8) >= (VxUnit::Day as u8) && chk.get(i) {
                match prev_local {
                    Some((pl, po)) if pl == local_trunc => po,
                    _ => {
                        let o = z.local_offset(local_trunc);
                        prev_local = Some((local_trunc, o));
                        o
                    }
                }
            } else {
                offs[i]
            };
            local_trunc.wrapping_sub(off_back)
        } else {
            local_trunc
        };

        out[i] = final_ts;
        if chk.get(i) && final_ts < MIN_TS_US && first_bad.is_none() {
            first_bad = Some(i as u32);
        }
    }

    first_bad
}

/// Output buffer produced by [`vcal_extract_ts`] or [`vcal_extract_date`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ExtractOutput {
    /// Scale-0 numeric values in `i64` (`i64::MIN`/`i64::MAX` for `±Infinity` on `Year`/`Date Epoch`).
    I64 {
        vals: Vec<i64>,
        null_special: BitMask2048,
    },
    /// Scale-6 numeric values in `i128` for `EXTRACT(EPOCH FROM timestamp[tz])`
    /// (`i128::MIN`/`i128::MAX` for `±Infinity`).
    I128 {
        vals: Vec<i128>,
        null_special: BitMask2048,
    },
}

#[inline]
const fn epoch_us_128(ts: i64) -> i128 {
    let us = (ts as i128) + (PG_EPOCH_UNIX_US as i128);
    if ts < i64::MAX - PG_EPOCH_UNIX_US {
        us
    } else {
        ((us + 50) / 100) * 100
    }
}

#[inline]
fn map_special_i64(
    is_pos: bool,
    field: VxField,
    row: usize,
    null_special: &mut BitMask2048,
) -> i64 {
    if field.keeps_infinity() {
        if is_pos { i64::MAX } else { i64::MIN }
    } else {
        null_special.set(row);
        0
    }
}

/// Evaluates `EXTRACT(field FROM date)` over `0..n_raw`.
pub fn vcal_extract_date(a: &[i32], n_raw: u16, field: VxField) -> ExtractOutput {
    let n = usize::from(n_raw.min(VEC_LEN as u16));
    let mut null_special = BitMask2048::ZERO;
    let vals = (0..n)
        .map(|i| {
            let d = a[i];
            if is_special_date(d) {
                map_special_i64(d == DATE_POS_INF, field, i, &mut null_special)
            } else {
                extract_day_field(d, 0, field, true)
            }
        })
        .collect();
    ExtractOutput::I64 { vals, null_special }
}

/// Evaluates `EXTRACT(field FROM timestamp[tz])` over `0..n_raw`.
pub fn vcal_extract_ts(
    a: &[i64],
    n_raw: u16,
    field: VxField,
    zone: Option<&ZoneOff>,
    chk: &BitMask2048,
) -> ExtractOutput {
    let n = usize::from(n_raw.min(VEC_LEN as u16));
    let mut null_special = BitMask2048::ZERO;

    if field.is_wide(false) {
        let vals = a[..n]
            .iter()
            .map(|&ts| {
                if is_special_ts(ts) {
                    if ts == TS_POS_INF {
                        i128::MAX
                    } else {
                        i128::MIN
                    }
                } else {
                    epoch_us_128(ts)
                }
            })
            .collect();
        return ExtractOutput::I128 { vals, null_special };
    }

    let vals = (0..n)
        .map(|i| {
            let ts = a[i];
            if is_special_ts(ts) {
                return map_special_i64(ts == TS_POS_INF, field, i, &mut null_special);
            }
            let off = zone.filter(|_| chk.get(i)).map_or(0, |z| z.offset_at(ts));
            let days = ts_to_days_one(ts, off);
            let local_rem = ts
                .wrapping_add(off)
                .wrapping_sub(i64::from(days) * USECS_PER_DAY);
            extract_day_field(days, local_rem, field, false)
        })
        .collect();

    let _ = vec_word_count(n_raw);
    ExtractOutput::I64 { vals, null_special }
}

#[inline]
const fn extract_day_field(days: i32, local_rem_us: i64, field: VxField, is_date: bool) -> i64 {
    match field {
        VxField::Year => {
            let (y, _, _) = civil_from_days(days);
            let pg_year = if y > 0 { y } else { y - 1 };
            pg_year as i64
        }
        VxField::Quarter => {
            let (_, m, _) = civil_from_days(days);
            ((m - 1) / 3 + 1) as i64
        }
        VxField::Month => {
            let (_, m, _) = civil_from_days(days);
            m as i64
        }
        VxField::Day => {
            let (_, _, dd) = civil_from_days(days);
            dd as i64
        }
        VxField::Dow | VxField::IsoDow => {
            let r = (days + 6) % 7;
            let dow = if r < 0 { r + 7 } else { r };
            if matches!(field, VxField::IsoDow) && dow == 0 {
                7
            } else {
                dow as i64
            }
        }
        VxField::Doy => {
            let (y, _, _) = civil_from_days(days);
            let jan1 = days_from_civil(y, 1, 1);
            (days - jan1 + 1) as i64
        }
        VxField::Hour => {
            if is_date {
                0
            } else {
                local_rem_us / USECS_PER_HOUR
            }
        }
        VxField::Minute => {
            if is_date {
                0
            } else {
                (local_rem_us % USECS_PER_HOUR) / USECS_PER_MINUTE
            }
        }
        VxField::Epoch => (days as i64) * 86_400 + PG_EPOCH_UNIX_S,
    }
}
