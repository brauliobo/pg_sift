//! `LIMIT K` without `ORDER BY` / `HAVING` / `DISTINCT` group-lock fast path (`LockSet`).
//!
//! Mirrors `src/agg/group/lock.{h,c}`: once the group table reaches `K` groups,
//! new groups are rejected and rows whose first integer key is outside the locked
//! key set are pruned before probing or reading aggregate inputs.

use sift_abi::bytes::i32_at;
use sift_abi::bytes::i64_at;
use sift_ht::SaltedHt;
use sift_vec::{BitMask2048, ColVec, VEC_LEN};

use crate::pack::PackSpec;

/// Maximum distinct first-key values held in `LockSet` (`SIFT_LOCK_SET_MAX`).
pub const LOCK_SET_MAX: usize = 255;

/// Locked first-key pre-filter built once a `LIMIT K` table fills to `K` groups.
#[derive(Clone, Debug, Default)]
pub struct LockSet {
    built: bool,
    usable: bool,
    vals: Vec<i64>,
}

impl LockSet {
    pub const fn new() -> Self {
        Self {
            built: false,
            usable: false,
            vals: Vec::new(),
        }
    }

    #[inline]
    pub const fn is_built(&self) -> bool {
        self.built
    }

    #[inline]
    pub const fn is_usable(&self) -> bool {
        self.usable
    }

    #[inline]
    pub fn values(&self) -> &[i64] {
        &self.vals
    }

    fn push_unique(&mut self, v: i64) -> bool {
        if self.vals.contains(&v) {
            return true;
        }
        if self.vals.len() >= LOCK_SET_MAX {
            self.vals.clear();
            return false;
        }
        self.vals.push(v);
        true
    }

    fn finish_build(&mut self) {
        self.vals.sort_unstable();
        self.usable = !self.vals.is_empty();
    }

    /// Builds `LockSet` from the locked keys in `ht` (`sift_lock_set_build`).
    ///
    /// Marks `usable = false` if any group has a NULL first key, if `key0` is not
    /// an integer, or if distinct first-key values exceed [`LOCK_SET_MAX`].
    pub fn build_from_ht(&mut self, ht: &SaltedHt, pack: Option<&PackSpec>, int_key0: bool) {
        self.built = true;
        self.usable = false;
        self.vals.clear();
        if !int_key0 || ht.is_empty() {
            return;
        }
        for (slot_idx, slot) in ht.iter() {
            let k0 = if let Some(ps) = pack {
                let Some(v) = ps.unpack_key(slot.key, 0) else {
                    self.vals.clear();
                    return;
                };
                v
            } else if ht.is_wide() {
                if (slot.wide_nulls() & 1) != 0 {
                    self.vals.clear();
                    return;
                }
                let wb = ht.wide_key_bytes(slot_idx);
                if wb.len() >= 9 && wb[0] == 1 {
                    i64_at(wb, 1)
                } else if wb.len() >= 4 {
                    i64::from(i32_at(wb, 0))
                } else {
                    self.vals.clear();
                    return;
                }
            } else {
                slot.key.words[0] as i64
            };
            if !self.push_unique(k0) {
                return;
            }
        }
        self.finish_build();
    }

    /// Builds `LockSet` directly from a slice of locked first-key values.
    pub fn build_from_values(&mut self, keys: &[Option<i64>]) {
        self.built = true;
        self.usable = false;
        self.vals.clear();
        for &k in keys {
            let Some(v) = k else {
                self.vals.clear();
                return;
            };
            if !self.push_unique(v) {
                return;
            }
        }
        self.finish_build();
    }

    /// Filters `active` rows to only those whose `key0` value is in `self`
    /// (`sift_lock_set_rows`). Returns `(filtered_mask, count)`.
    pub fn filter_rows(
        &self,
        key0: &ColVec<'_>,
        active: &BitMask2048,
        n_raw: u16,
    ) -> (BitMask2048, u16) {
        let n = n_raw.min(VEC_LEN as u16);
        if !self.usable {
            let mut copy = *active;
            copy.mask_tail(n);
            let cnt = copy.popcount_prefix(n);
            return (copy, cnt);
        }
        let mut out = BitMask2048::ZERO;
        let mut count = 0u16;
        let lo = self.vals[0];
        let hi = self.vals[self.vals.len() - 1];

        for r in active.iter_ones(n) {
            let idx = usize::from(r);
            if let Some(v) = key0.int_at(idx)
                && v >= lo
                && v <= hi
                && self.vals.binary_search(&v).is_ok()
            {
                out.set(idx);
                count += 1;
            }
        }
        (out, count)
    }
}
