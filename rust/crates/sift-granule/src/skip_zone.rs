//! Auxiliary skip-index budget (`AuxBudget`) and per-granule `MinMaxZone`
//! summary pruner (`col/f2/aux_budget.h`).

use sift_codec::f8_key;

use crate::filter::{ColOp, ColPred, PredVal};
use crate::skip::SkipVerdict;

const AUX_SKIP_COMP_PERMILLE: u64 = 5;
const AUX_SKIP_MIN_ROWS: u32 = 16_384;
const AUX_BLOOM_MIN_NDV: u64 = 65;
const AUX_TRIGRAM_MIN_AVG: u64 = 12;

/// Budget controlling automatic skip-index construction (`SiftAuxBudget`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct AuxBudget {
    pub d_comp: u64,
    pub nrows: u32,
    pub ng: u32,
    pub level: u32,
    pub explicit_budget: Option<u64>,
}

impl AuxBudget {
    pub const fn new(d_comp: u64, nrows: u32, ng: u32, level: u32) -> Self {
        Self {
            d_comp,
            nrows,
            ng,
            level,
            explicit_budget: None,
        }
    }

    pub const fn with_budget(mut self, bytes: u64) -> Self {
        self.explicit_budget = Some(bytes);
        self
    }

    #[inline]
    pub const fn skip_budget(&self) -> u64 {
        if let Some(b) = self.explicit_budget {
            return b;
        }
        if self.level == 0 || self.nrows < AUX_SKIP_MIN_ROWS {
            return 0;
        }
        self.d_comp * AUX_SKIP_COMP_PERMILLE / 1000
    }

    #[inline]
    pub const fn bloom_ok(&self, ndv: u64) -> bool {
        self.ng > 1 && ndv >= AUX_BLOOM_MIN_NDV
    }

    #[inline]
    pub const fn trigram_ok(&self, avg_len: u64) -> bool {
        self.ng > 1 && avg_len >= AUX_TRIGRAM_MIN_AVG
    }
}

/// Per-granule min/max zone map summary for O(1) range/eq/null pruning.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct MinMaxZone {
    pub nrows: u32,
    pub nnull: u32,
    pub min_i64: i64,
    pub max_i64: i64,
    pub min_str: Vec<u8>,
    pub max_str: Vec<u8>,
}

impl MinMaxZone {
    fn from_key_iter<T: Copy>(
        vals: &[T],
        isnull: Option<&[bool]>,
        to_key: impl Fn(T) -> i64,
    ) -> Self {
        let mut nnull = 0u32;
        let mut lo = i64::MAX;
        let mut hi = i64::MIN;
        for (i, &v) in vals.iter().enumerate() {
            if isnull.is_some_and(|n| n[i]) {
                nnull += 1;
            } else {
                let k = to_key(v);
                lo = lo.min(k);
                hi = hi.max(k);
            }
        }
        Self {
            nrows: vals.len() as u32,
            nnull,
            min_i64: lo,
            max_i64: hi,
            min_str: Vec::new(),
            max_str: Vec::new(),
        }
    }

    pub fn from_ints(vals: &[i64], isnull: Option<&[bool]>) -> Self {
        Self::from_key_iter(vals, isnull, |v| v)
    }

    pub fn from_floats(vals: &[f64], isnull: Option<&[bool]>) -> Self {
        Self::from_key_iter(vals, isnull, f8_key)
    }

    pub fn from_strs(vals: &[&[u8]], isnull: Option<&[bool]>) -> Self {
        let mut nnull = 0u32;
        let mut lo: Option<&[u8]> = None;
        let mut hi: Option<&[u8]> = None;
        for (i, &s) in vals.iter().enumerate() {
            if isnull.is_some_and(|n| n[i]) {
                nnull += 1;
            } else {
                lo = Some(lo.map_or(s, |cur| cur.min(s)));
                hi = Some(hi.map_or(s, |cur| cur.max(s)));
            }
        }
        Self {
            nrows: vals.len() as u32,
            nnull,
            min_i64: 0,
            max_i64: 0,
            min_str: lo.unwrap_or(&[]).to_vec(),
            max_str: hi.unwrap_or(&[]).to_vec(),
        }
    }

    #[inline]
    pub const fn all_null(&self) -> bool {
        self.nnull == self.nrows
    }

    #[inline]
    pub const fn no_nulls(&self) -> bool {
        self.nnull == 0
    }

    /// O(1) minmax pruning for integer/float-key predicates.
    pub fn prune_key(&self, op: ColOp, lo: i64, hi: i64) -> SkipVerdict {
        match op {
            ColOp::IsNull => {
                if self.nnull == 0 {
                    SkipVerdict::Prune
                } else if self.all_null() {
                    SkipVerdict::AllMatch
                } else {
                    SkipVerdict::MayMatch
                }
            }
            ColOp::IsNotNull => {
                if self.all_null() {
                    SkipVerdict::Prune
                } else if self.no_nulls() {
                    SkipVerdict::AllMatch
                } else {
                    SkipVerdict::MayMatch
                }
            }
            _ => {
                if self.all_null() || lo > hi {
                    return SkipVerdict::Prune;
                }
                if self.max_i64 < lo || self.min_i64 > hi {
                    SkipVerdict::Prune
                } else if self.min_i64 >= lo && self.max_i64 <= hi && self.no_nulls() {
                    SkipVerdict::AllMatch
                } else {
                    SkipVerdict::MayMatch
                }
            }
        }
    }

    /// O(1) minmax pruning for string equality/range/prefix predicates.
    pub fn prune_str(&self, p: &ColPred) -> SkipVerdict {
        if self.all_null() {
            return if p.op == ColOp::IsNull {
                SkipVerdict::AllMatch
            } else {
                SkipVerdict::Prune
            };
        }
        let Some(v) = p.vals.first().and_then(PredVal::as_bytes) else {
            return SkipVerdict::MayMatch;
        };
        let min = self.min_str.as_slice();
        let max = self.max_str.as_slice();
        match p.op {
            ColOp::Eq => {
                if v < min || v > max {
                    SkipVerdict::Prune
                } else if min == max && min == v && self.no_nulls() {
                    SkipVerdict::AllMatch
                } else {
                    SkipVerdict::MayMatch
                }
            }
            ColOp::Lt => {
                if min >= v {
                    SkipVerdict::Prune
                } else if max < v && self.no_nulls() {
                    SkipVerdict::AllMatch
                } else {
                    SkipVerdict::MayMatch
                }
            }
            ColOp::Le => {
                if min > v {
                    SkipVerdict::Prune
                } else if max <= v && self.no_nulls() {
                    SkipVerdict::AllMatch
                } else {
                    SkipVerdict::MayMatch
                }
            }
            ColOp::Gt => {
                if max <= v {
                    SkipVerdict::Prune
                } else if min > v && self.no_nulls() {
                    SkipVerdict::AllMatch
                } else {
                    SkipVerdict::MayMatch
                }
            }
            ColOp::Ge => {
                if max < v {
                    SkipVerdict::Prune
                } else if min >= v && self.no_nulls() {
                    SkipVerdict::AllMatch
                } else {
                    SkipVerdict::MayMatch
                }
            }
            ColOp::Prefix => {
                if max < v || (min > v && !min.starts_with(v)) {
                    SkipVerdict::Prune
                } else {
                    SkipVerdict::MayMatch
                }
            }
            _ => SkipVerdict::MayMatch,
        }
    }
}
