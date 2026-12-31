//! N-epoch `time_slice` partitioning, calendar/interval epoch mapping,
//! hot/cold tier cut classification, and per-epoch output bucket state
//! matching `src/col/f2/compact/epoch.{h,c}`.

pub use crate::compact_exec::SIFT_EPOCH_JOIN_MAX;
use sift_f2_manifest::{
    SIFT_CDLA_DIRTY_TIME0, SIFT_CDLA_DIRTY_TIME1, SIFT_PART_FLAG_HAS_TIME0, SIFT_PART_FLAG_HAS_TIME1,
    SIFT_PART_FLAG_TIME_HOT, SiftPartDesc, part_has_time,
};
use sift_f2_wire::tags::SIFT_PART_FLAG_TIME_COLD;
use sift_host::SiftError;
use std::collections::HashMap;

pub(crate) const SIFT_EPOCH_USECS_PER_DAY: i64 = 86_400_000_000;
pub(crate) const SIFT_EPOCH_DAYS_1970_2000: i64 = 10_957;
pub(crate) const SIFT_EPOCH_MAX_MULT: u32 = 10_000;

pub const SIFT_EPOCH_NULL: i64 = i64::MIN;
pub const SIFT_EPOCH_NEG_INF: i64 = i64::MIN + 1;
pub const SIFT_EPOCH_POS_INF: i64 = i64::MAX;

/// Calendar/interval `time_slice` unit (`SiftEpochKind`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum EpochKind {
    #[default]
    None,
    Day,
    Week,
    Month,
    Quarter,
    Year,
}

impl EpochKind {
    /// The kind with this number in a `SiftEpochKind` of C.
    pub const fn from_code(code: u32) -> Self {
        match code {
            1 => Self::Day,
            2 => Self::Week,
            3 => Self::Month,
            4 => Self::Quarter,
            5 => Self::Year,
            _ => Self::None,
        }
    }
}

/// Time-column partitioning cut (`SiftCompactCut`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct CompactCut {
    /// Manifest time slot (`0` or `1`).
    pub slot: usize,
    /// Cut threshold in time-column units (`i64::MIN` = no cut).
    pub at: i64,
    /// When `true`, emit `SIFT_PART_FLAG_TIME_HOT` / `SIFT_PART_FLAG_TIME_COLD`.
    pub tier: bool,
    pub epoch_kind: EpochKind,
    pub epoch_mult: u32,
    /// Microseconds per time-column unit (`1` for timestamp/timestamptz, `86_400_000_000` for date).
    pub time_unit: i64,
}

impl Default for CompactCut {
    fn default() -> Self {
        Self::none()
    }
}

impl CompactCut {
    #[inline]
    pub const fn none() -> Self {
        Self { slot: 0, at: i64::MIN, tier: false, epoch_kind: EpochKind::None, epoch_mult: 1, time_unit: 0 }
    }

    #[inline]
    pub(crate) const fn has_epochs(&self) -> bool {
        !matches!(self.epoch_kind, EpochKind::None) && self.time_unit != 0
    }
}

#[inline]
const fn has_time_flag(slot: usize) -> u16 {
    if slot == 0 { SIFT_PART_FLAG_HAS_TIME0 as u16 } else { SIFT_PART_FLAG_HAS_TIME1 as u16 }
}

#[inline]
const fn dirty_time_flag(slot: usize) -> u16 {
    if slot == 0 { SIFT_CDLA_DIRTY_TIME0 } else { SIFT_CDLA_DIRTY_TIME1 }
}

/// Howard Hinnant's civil-from-days: proleptic Gregorian `(year, month)` from days since 1970-01-01.
#[inline]
fn civil_ym_from_days(days_since_1970: i64) -> (i64, i32) {
    let z = days_since_1970 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as i32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m)
}

/// Parses a `time_slice` reloption string (`""`, `"off"`, `"day|week|month|quarter|year"`,
/// or `"<N> <unit>s"`), matching `sift_epoch_parse`.
pub fn parse_epoch_spec(spec: &str) -> Result<(EpochKind, u32), SiftError> {
    let trimmed = spec.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("off") {
        return Ok((EpochKind::None, 1));
    }
    let mut parts = trimmed.split_whitespace();
    let first = parts.next().unwrap_or("");
    let (mult, unit_str) = if first.bytes().all(|b| b.is_ascii_digit()) {
        let n: u64 =
            first.parse().map_err(|_| SiftError::invalid("time_slice multiplier must be between 1 and 10000"))?;
        if n == 0 {
            return Err(SiftError::invalid("time_slice multiplier must be at least 1"));
        }
        if n > u64::from(SIFT_EPOCH_MAX_MULT) {
            return Err(SiftError::invalid("time_slice multiplier must be between 1 and 10000"));
        }
        let Some(u) = parts.next() else {
            return Err(SiftError::invalid("time_slice must be 'off' or '[N] day|week|month|quarter|year'"));
        };
        if parts.next().is_some() {
            return Err(SiftError::invalid("time_slice must be 'off' or '[N] day|week|month|quarter|year'"));
        }
        (n as u32, u)
    } else {
        if parts.next().is_some() {
            return Err(SiftError::invalid("time_slice must be 'off' or '[N] day|week|month|quarter|year'"));
        }
        (1u32, first)
    };

    let kind = match unit_str.to_ascii_lowercase().as_str() {
        "day" | "days" => EpochKind::Day,
        "week" | "weeks" => EpochKind::Week,
        "month" | "months" => EpochKind::Month,
        "quarter" | "quarters" => EpochKind::Quarter,
        "year" | "years" => EpochKind::Year,
        _ => {
            return Err(SiftError::invalid("time_slice must be 'off' or '[N] day|week|month|quarter|year'"));
        }
    };
    Ok((kind, mult))
}

/// Deterministic epoch ID for a non-NULL date/timestamp value (`sift_epoch_of`).
pub fn epoch_of(cut: &CompactCut, val: i64) -> i64 {
    if matches!(cut.epoch_kind, EpochKind::None) {
        return i64::from(cut.at != i64::MIN && val < cut.at);
    }
    let days = if cut.time_unit == SIFT_EPOCH_USECS_PER_DAY {
        if val <= i64::from(i32::MIN) {
            return SIFT_EPOCH_NEG_INF;
        }
        if val >= i64::from(i32::MAX) {
            return SIFT_EPOCH_POS_INF;
        }
        val
    } else {
        if val == i64::MIN {
            return SIFT_EPOCH_NEG_INF;
        }
        if val == i64::MAX {
            return SIFT_EPOCH_POS_INF;
        }
        val.div_euclid(SIFT_EPOCH_USECS_PER_DAY)
    };
    let mult = i64::from(cut.epoch_mult.max(1));
    match cut.epoch_kind {
        EpochKind::None => 0,
        EpochKind::Day => days.div_euclid(mult),
        EpochKind::Week => (days + 5).div_euclid(7 * mult),
        EpochKind::Month => {
            let (y, m) = civil_ym_from_days(days + SIFT_EPOCH_DAYS_1970_2000);
            ((y - 2000) * 12 + i64::from(m - 1)).div_euclid(mult)
        }
        EpochKind::Quarter => {
            let (y, m) = civil_ym_from_days(days + SIFT_EPOCH_DAYS_1970_2000);
            ((y - 2000) * 4 + i64::from((m - 1) / 3)).div_euclid(mult)
        }
        EpochKind::Year => {
            let (y, _) = civil_ym_from_days(days + SIFT_EPOCH_DAYS_1970_2000);
            (y - 2000).div_euclid(mult)
        }
    }
}

/// The epoch of a row by its time, which is `None` for NULL.
pub fn epoch_of_time(cut: &CompactCut, time: Option<i64>) -> i64 {
    match (time, cut.epoch_kind) {
        (Some(time), _) => epoch_of(cut, time),
        (None, EpochKind::None) => 0,
        (None, _) => SIFT_EPOCH_NULL,
    }
}

/// The epoch of all rows of a granule, or `None` when they may be of several. `bounds` is `None` when the zone has none.
pub fn epoch_of_granule(cut: &CompactCut, bounds: Option<(i64, i64)>, nnull: u32, nrows: u16) -> Option<i64> {
    if matches!(cut.epoch_kind, EpochKind::None) && cut.at == i64::MIN {
        return Some(0);
    }
    let null = epoch_of_time(cut, None);
    let Some((min, max)) = bounds else {
        return (nnull == u32::from(nrows)).then_some(null);
    };
    let (lo, hi) = (epoch_of(cut, min), epoch_of(cut, max));
    (lo == hi && (nnull == 0 || lo == null)).then_some(lo)
}

/// The rows of a run by their epoch.
#[derive(Debug)]
pub enum EpochRows {
    /// All rows are of this epoch.
    One(i64),
    Many(EpochTable<Vec<i32>>),
}

/// Sorts `nrows` rows, at least one, into their epochs.
pub fn split_rows(nrows: usize, epoch_of_row: impl Fn(usize) -> i64) -> EpochRows {
    let first = epoch_of_row(0);
    if (1..nrows).all(|r| epoch_of_row(r) == first) {
        return EpochRows::One(first);
    }
    let mut table = EpochTable::<Vec<i32>>::default();
    for r in 0..nrows {
        table.ensure(epoch_of_row(r)).push(r as i32);
    }
    EpochRows::Many(table)
}

/// What a part says about the times of its rows.
#[derive(Copy, Clone, Debug, Default)]
pub struct PartTimes {
    pub flags: u16,
    pub min: [i64; 2],
    pub max: [i64; 2],
}

impl From<&SiftPartDesc> for PartTimes {
    fn from(d: &SiftPartDesc) -> Self {
        Self { flags: d.flags, min: d.time_min, max: d.time_max }
    }
}

/// Returns `Some(epoch_id)` if every row of `part` belongs to one epoch.
pub fn epoch_of_part(part: impl Into<PartTimes>, cut: &CompactCut, bounds_ok: bool) -> Option<i64> {
    let part = part.into();
    let flat = matches!(cut.epoch_kind, EpochKind::None);
    if flat && cut.at == i64::MIN && cut.slot < part.min.len() {
        return Some(0);
    }
    let (min, max) = (*part.min.get(cut.slot)?, *part.max.get(cut.slot)?);
    if !bounds_ok || (part.flags & has_time_flag(cut.slot)) == 0 {
        return None;
    }
    if min > max {
        return Some(epoch_of_time(cut, None));
    }
    let (lo, hi) = (epoch_of(cut, min), epoch_of(cut, max));
    (lo == hi).then_some(lo)
}

/// Returns `true` when `epoch_id` falls in the cold tier.
pub(crate) fn epoch_is_cold(cut: &CompactCut, epoch_id: i64) -> bool {
    if matches!(cut.epoch_kind, EpochKind::None) {
        return epoch_id != 0;
    }
    if cut.at == i64::MIN || epoch_id == SIFT_EPOCH_NULL || epoch_id == SIFT_EPOCH_NEG_INF {
        return true;
    }
    if epoch_id == SIFT_EPOCH_POS_INF {
        return false;
    }
    epoch_id < epoch_of(cut, cut.at)
}

/// Returns `true` when hot part `part` has aged past `cut.at`.
pub fn part_aged(part: &SiftPartDesc, cut: &CompactCut, bounds_ok: bool) -> bool {
    if !cut.tier
        || cut.at == i64::MIN
        || !bounds_ok
        || cut.slot >= part.time_max.len()
        || (part.flags & (SIFT_PART_FLAG_TIME_HOT as u16)) == 0
        || (part.flags & has_time_flag(cut.slot)) == 0
    {
        return false;
    }
    if !part_has_time(part, cut.slot) {
        return !matches!(cut.epoch_kind, EpochKind::None);
    }
    if matches!(cut.epoch_kind, EpochKind::None) {
        return part.time_max[cut.slot] < cut.at;
    }
    epoch_of(cut, part.time_max[cut.slot]) < epoch_of(cut, cut.at)
}

/// Returns `true` when column-delta `dirty_time` does not invalidate `cut`'s time bounds.
#[inline]
pub const fn bounds_hold(cut: Option<&CompactCut>, dirty_time: u16) -> bool {
    match cut {
        None => true,
        Some(c) => (dirty_time & dirty_time_flag(c.slot)) == 0,
    }
}

/// Returns the part tier flag (`SIFT_PART_FLAG_TIME_HOT`, `SIFT_PART_FLAG_TIME_COLD`, or `0`).
pub fn part_flag(cut: &CompactCut, epoch_id: i64) -> u16 {
    if !cut.tier || cut.at == i64::MIN {
        return 0;
    }
    if epoch_is_cold(cut, epoch_id) { SIFT_PART_FLAG_TIME_COLD as u16 } else { SIFT_PART_FLAG_TIME_HOT as u16 }
}

/// One value for each epoch, in the order in which the epochs appeared.
#[derive(Debug, Default)]
pub struct EpochTable<T> {
    items: Vec<(i64, T)>,
    index: HashMap<i64, usize>,
    last: usize,
}

impl<T: Default> EpochTable<T> {
    /// The value of `epoch`, made when the epoch is new.
    pub fn ensure(&mut self, epoch: i64) -> &mut T {
        if self.items.get(self.last).is_none_or(|&(e, _)| e != epoch) {
            self.last = *self.index.entry(epoch).or_insert(self.items.len());
            if self.last == self.items.len() {
                self.items.push((epoch, T::default()));
            }
        }
        &mut self.items[self.last].1
    }
}

impl<T> EpochTable<T> {
    pub const fn len(&self) -> usize {
        self.items.len()
    }
    pub const fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
    pub fn values(&self) -> impl Iterator<Item = &T> {
        self.items.iter().map(|(_, v)| v)
    }
    pub fn iter_mut(&mut self) -> impl Iterator<Item = (i64, &mut T)> {
        self.items.iter_mut().map(|(e, v)| (*e, v))
    }
}
