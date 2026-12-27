//! Hash-counted `mode() WITHIN GROUP (ORDER BY x)` state (`ModeState`).
//!
//! Mirrors `src/agg/osa/mode.{h,c}`: counts value multiplicities in a canonical
//! map and picks the highest-frequency value, breaking ties by PostgreSQL's
//! `ORDER BY` direction (`ASC` = smallest wins, `DESC` = largest wins).

use std::cmp::Ordering;
use std::collections::HashMap;

use sift_ht::canon_f64_bits;

use crate::spec::GroupVal;

/// Canonical hashable key for exact frequency counting in `mode()`.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
enum ModeKey {
    Bool(bool),
    I64(i64),
    I128(i128),
    F64Bits(u64),
    Nan,
    Bytes(Vec<u8>),
}

impl ModeKey {
    fn from_val(v: &GroupVal) -> Option<Self> {
        match v {
            GroupVal::Bool(b) => Some(Self::Bool(*b)),
            GroupVal::I32(x) => Some(Self::I64(i64::from(*x))),
            GroupVal::I64(x) => Some(Self::I64(*x)),
            GroupVal::I128 { val, .. } => Some(Self::I128(*val)),
            GroupVal::F64(x) => Some(Self::F64Bits(canon_f64_bits(*x))),
            GroupVal::Nan => Some(Self::Nan),
            GroupVal::Bytes(b) => Some(Self::Bytes(b.clone())),
            _ => None,
        }
    }
}

/// Per-group `mode() WITHIN GROUP (ORDER BY x [ASC|DESC])` accumulator.
#[derive(Clone, Debug)]
pub struct ModeState {
    desc: bool,
    counts: HashMap<ModeKey, (GroupVal, u64)>,
}

impl ModeState {
    pub fn new(desc: bool) -> Self {
        Self {
            desc,
            counts: HashMap::new(),
        }
    }

    /// Offers a single observation (NULLs are ignored per SQL `mode()` semantics).
    pub fn offer(&mut self, val: GroupVal) {
        self.offer_count(val, 1);
    }

    /// Offers `count` copies of `val`.
    pub(crate) fn offer_count(&mut self, val: GroupVal, count: u64) {
        if count == 0 {
            return;
        }
        let Some(key) = ModeKey::from_val(&val) else {
            return;
        };
        self.counts
            .entry(key)
            .and_modify(|(_, c)| *c = c.saturating_add(count))
            .or_insert((val, count));
    }

    /// Merges another `ModeState` into `self` (for spill/parallel combine).
    pub fn merge(&mut self, other: &Self) {
        for (k, (v, c)) in &other.counts {
            self.counts
                .entry(k.clone())
                .and_modify(|(_, dc)| *dc = dc.saturating_add(*c))
                .or_insert_with(|| (v.clone(), *c));
        }
    }

    /// Returns the winning mode value, breaking ties by `ORDER BY` direction
    /// (first value in sort order wins, matching PG `mode_final`).
    pub fn finalize(&self) -> GroupVal {
        let mut best: Option<(&GroupVal, u64)> = None;
        for (val, cnt) in self.counts.values() {
            let take = match best {
                None => true,
                Some((bval, bcnt)) => {
                    if *cnt != bcnt {
                        *cnt > bcnt
                    } else {
                        let ord = val.cmp_non_null(bval);
                        if self.desc {
                            ord == Ordering::Greater
                        } else {
                            ord == Ordering::Less
                        }
                    }
                }
            };
            if take {
                best = Some((val, *cnt));
            }
        }
        best.map_or(GroupVal::Null, |(v, _)| v.clone())
    }
}
