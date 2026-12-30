//! Normalized predicate IR, JSONB qual extraction, optional-parameter OR
//! matching, and time-window bounds (`prednorm.c`, `agg/qual/*`).

/// Time-window grain (`agg/qual/grain.c`).
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub enum TimeGrain {
    Second,
    Minute,
    Hour,
    Day,
    Week,
    Month,
    Quarter,
    Year,
}

impl TimeGrain {
    pub fn from_name(name: &str) -> Option<Self> {
        match name.to_ascii_lowercase().as_str() {
            "second" | "seconds" => Some(Self::Second),
            "minute" | "minutes" => Some(Self::Minute),
            "hour" | "hours" => Some(Self::Hour),
            "day" | "days" => Some(Self::Day),
            "week" | "weeks" => Some(Self::Week),
            "month" | "months" => Some(Self::Month),
            "quarter" | "quarters" => Some(Self::Quarter),
            "year" | "years" => Some(Self::Year),
            _ => None,
        }
    }
}

/// Inclusive integer-encoded time window `[lo, hi]` on one column (`agg/qual/time_bounds.c`).
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub struct TimeWindow {
    pub rti: u32,
    pub attno: i16,
    pub has_lo: bool,
    pub has_hi: bool,
    pub lo: i64,
    pub hi: i64,
}

impl TimeWindow {
    pub const fn closed(rti: u32, attno: i16, lo: i64, hi: i64) -> Self {
        Self { rti, attno, has_lo: true, has_hi: true, lo, hi }
    }

    pub const fn is_empty(&self) -> bool {
        self.has_lo && self.has_hi && self.lo > self.hi
    }

    pub(crate) const fn is_bounded(&self) -> bool {
        self.has_lo && self.has_hi
    }

    pub(crate) fn tighten_lo(&mut self, lo: i64) {
        if !self.has_lo || lo > self.lo {
            self.lo = lo;
            self.has_lo = true;
        }
    }

    pub(crate) fn tighten_hi(&mut self, hi: i64) {
        if !self.has_hi || hi < self.hi {
            self.hi = hi;
            self.has_hi = true;
        }
    }

    /// Intersects two windows on the same `(rti, attno)`.
    pub fn intersect(&self, other: &Self) -> Option<Self> {
        if self.rti != other.rti || self.attno != other.attno {
            return None;
        }
        let mut out = *self;
        if other.has_lo {
            out.tighten_lo(other.lo);
        }
        if other.has_hi {
            out.tighten_hi(other.hi);
        }
        Some(out)
    }

    /// Unions two bounded windows if the merged width stays within `1 + max_gap_frac`
    /// of the sum of their individual widths (e.g. `max_gap_frac = 0.25` for `fuse`).
    pub fn union_within_gap(&self, other: &Self, max_gap_frac: f64) -> Option<Self> {
        if self.rti != other.rti
            || self.attno != other.attno
            || !self.is_bounded()
            || !other.is_bounded()
            || self.is_empty()
            || other.is_empty()
        {
            return None;
        }
        let lo = self.lo.min(other.lo);
        let hi = self.hi.max(other.hi);
        let wa = (self.hi as f64) - (self.lo as f64) + 1.0;
        let wb = (other.hi as f64) - (other.lo as f64) + 1.0;
        let wu = (hi as f64) - (lo as f64) + 1.0;
        if wu > (1.0 + max_gap_frac) * (wa + wb) {
            return None;
        }
        Some(Self::closed(self.rti, self.attno, lo, hi))
    }
}
