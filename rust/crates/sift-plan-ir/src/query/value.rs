//! Constant values.

use std::sync::Arc;

/// A constant, compared by its bytes as PostgreSQL's `datumIsEqual` does.
#[derive(Clone, Eq, PartialEq, Hash, Debug)]
pub enum Value {
    Null,
    /// A value passed by value. Narrow integers are sign-extended.
    Word(i64),
    /// The payload of a value passed by reference, without its length header, decompressed.
    Bytes(Arc<[u8]>),
}

impl Value {
    pub const fn word(&self) -> Option<i64> {
        match self {
            Self::Word(word) => Some(*word),
            Self::Null | Self::Bytes(_) => None,
        }
    }

    pub fn bytes(&self) -> Option<&[u8]> {
        match self {
            Self::Bytes(bytes) => Some(bytes),
            Self::Null | Self::Word(_) => None,
        }
    }

    pub const fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }
}

/// A finite `interval`.
#[derive(Copy, Clone, Default, Eq, PartialEq, Hash, Debug)]
pub struct Interval {
    pub months: i32,
    pub days: i32,
    pub micros: i64,
}

impl Interval {
    /// Reads the stored form: microseconds, days, months in native byte order. `None` for an infinite interval.
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let (micros, rest) = bytes.split_first_chunk::<8>()?;
        let (days, rest) = rest.split_first_chunk::<4>()?;
        let months = rest.first_chunk::<4>()?;
        let value = Self {
            months: i32::from_ne_bytes(*months),
            days: i32::from_ne_bytes(*days),
            micros: i64::from_ne_bytes(*micros),
        };
        let infinite = [(i32::MIN, i64::MIN), (i32::MAX, i64::MAX)]
            .iter()
            .any(|&(narrow, wide)| value.months == narrow && value.days == narrow && value.micros == wide);
        (!infinite).then_some(value)
    }

    pub const fn negated(self) -> Option<Self> {
        match (self.months.checked_neg(), self.days.checked_neg(), self.micros.checked_neg()) {
            (Some(months), Some(days), Some(micros)) => Some(Self { months, days, micros }),
            _ => None,
        }
    }
}

/// A range of dates or timestamps. An end is `None` when it is unbounded, else its value and whether it belongs.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum TimeRange {
    Empty,
    Bounds { lo: Option<(i64, bool)>, hi: Option<(i64, bool)> },
}

const RANGE_IS_EMPTY: u8 = 0x01;
const RANGE_LO_INCLUSIVE: u8 = 0x02;
const RANGE_HI_INCLUSIVE: u8 = 0x04;
const RANGE_LO_INFINITE: u8 = 0x08;
const RANGE_HI_INFINITE: u8 = 0x10;

impl TimeRange {
    /// Reads the stored form of a range of `date` (`narrow`) or timestamps: type, bounds that exist, flags.
    pub fn from_bytes(bytes: &[u8], narrow: bool) -> Option<Self> {
        let (_, rest) = bytes.split_first_chunk::<4>()?;
        let (&flags, mut rest) = rest.split_last()?;
        if flags & RANGE_IS_EMPTY != 0 {
            return Some(Self::Empty);
        }
        let mut bound = |infinite: u8, inclusive: u8| {
            if flags & infinite != 0 {
                return Some(None);
            }
            let (value, tail) = if narrow {
                let (value, tail) = rest.split_first_chunk::<4>()?;
                (i64::from(i32::from_ne_bytes(*value)), tail)
            } else {
                let (value, tail) = rest.split_first_chunk::<8>()?;
                (i64::from_ne_bytes(*value), tail)
            };
            rest = tail;
            Some(Some((value, flags & inclusive != 0)))
        };
        let lo = bound(RANGE_LO_INFINITE, RANGE_LO_INCLUSIVE)?;
        let hi = bound(RANGE_HI_INFINITE, RANGE_HI_INCLUSIVE)?;
        Some(Self::Bounds { lo, hi })
    }
}
