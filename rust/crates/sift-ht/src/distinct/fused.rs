//! 64-arm fused distinct (`FusedDistinct`) and flat `u64` distinct set (`DistinctU64`).
//!
//! Mirrors `src/agg/distinct/fused.{h,c}`, `src/agg/distinct/buckets.h`, and `src/agg/distinct/u64.{h,c}`:
//! - `FusedDistinct` maps `(gid: u32, val: u64) -> mask: u64` for up to 64 `COUNT(DISTINCT col)
//!   FILTER (WHERE ...)` arms sharing one target column.
//! - Starts as an open-addressed table (70% load factor) and automatically escalates to 64 radix
//!   buckets (`hash >> 58`) at `radix_cap` (default `65,536`) to stay L2/L3 cache-resident.
//! - Strictly enforces `budget_bytes`: `add` / `add_batch` stop cleanly before exceeding budget.

use core::mem::size_of;
use std::collections::HashMap;

use crate::hash::{du64_mix, du64_pair_hash};

/// Maximum number of `COUNT(DISTINCT) FILTER (...)` arms fused into one `FusedDistinct` bitmask.
pub const FUSED_MAX_ARMS: usize = 64;

const FUSED_FIRST_CAP: usize = 64;
const FUSED_DEFAULT_RADIX_CAP: usize = 1 << 16;
const BUCKET_BITS: u32 = 6;
const BUCKETS: usize = 1 << BUCKET_BITS;
const BUCKET_FIRST_CAP: usize = 256;

/// Flat open-addressed `u64` distinct set for ungrouped `COUNT(DISTINCT int)` (`SiftDistinctU64`).
#[derive(Clone, Debug)]
pub struct DistinctU64 {
    budget: usize,
    tab: Vec<u64>,
    count: usize,
    has_zero: bool,
}

#[inline(always)]
pub(super) fn rehash_u64_table(old: &[u64], new_cap: usize) -> Vec<u64> {
    let mut next = vec![0u64; new_cap];
    let mask = new_cap - 1;
    for &v in old {
        if v == 0 {
            continue;
        }
        let mut pos = (du64_mix(v) as usize) & mask;
        while next[pos] != 0 {
            pos = (pos + 1) & mask;
        }
        next[pos] = v;
    }
    next
}

impl DistinctU64 {
    pub fn new(budget_bytes: usize) -> Self {
        Self {
            budget: budget_bytes.max(FUSED_FIRST_CAP * size_of::<u64>()),
            tab: vec![0; FUSED_FIRST_CAP],
            count: 0,
            has_zero: false,
        }
    }

    #[inline]
    pub fn len(&self) -> u64 {
        (self.count + usize::from(self.has_zero)) as u64
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.count == 0 && !self.has_zero
    }

    #[inline]
    pub fn memory_bytes(&self) -> usize {
        self.tab.len().saturating_mul(size_of::<u64>())
    }

    fn try_grow(&mut self) -> bool {
        let new_cap = self.tab.len().saturating_mul(2);
        let next_bytes = new_cap.saturating_mul(size_of::<u64>());
        if self.memory_bytes().saturating_add(next_bytes) > self.budget {
            return false;
        }
        self.tab = rehash_u64_table(&self.tab, new_cap);
        true
    }

    /// Adds a single `u64` value; returns `false` if inserting would exceed `budget`.
    pub fn add(&mut self, v: u64) -> bool {
        if v == 0 {
            self.has_zero = true;
            return true;
        }
        let mask = self.tab.len() - 1;
        let mut pos = (du64_mix(v) as usize) & mask;
        while self.tab[pos] != 0 {
            if self.tab[pos] == v {
                return true;
            }
            pos = (pos + 1) & mask;
        }
        if (self.count + 1) * 10 > self.tab.len() * 7 {
            if !self.try_grow() {
                return false;
            }
            let mask2 = self.tab.len() - 1;
            pos = (du64_mix(v) as usize) & mask2;
            while self.tab[pos] != 0 {
                pos = (pos + 1) & mask2;
            }
        }
        self.tab[pos] = v;
        self.count += 1;
        true
    }

    /// Adds a slice of `u64` values; returns the index of the first value that did not fit `budget`,
    /// or `vals.len()` if all values fit.
    pub fn add_batch(&mut self, vals: &[u64]) -> usize {
        for (i, &v) in vals.iter().enumerate() {
            if !self.add(v) {
                return i;
            }
        }
        vals.len()
    }

    /// Visits every distinct `u64` value currently in the set.
    pub fn for_each<F: FnMut(u64)>(&self, mut f: F) {
        if self.has_zero {
            f(0);
        }
        for &v in &self.tab {
            if v != 0 {
                f(v);
            }
        }
    }
}

#[derive(Copy, Clone, Debug, Default)]
struct FusedEntry {
    val: u64,
    mask: u64,
    gid1: u32, // gid + 1; 0 = empty
    h32: u32,
}

#[inline]
fn pack_h32(h: u64) -> u32 {
    let top = ((h >> (64 - BUCKET_BITS)) as u32) << (32 - BUCKET_BITS);
    let low = (h as u32) & ((1u32 << (32 - BUCKET_BITS)) - 1);
    top | low
}

#[inline]
fn bucket_idx_of_h(h: u64) -> usize {
    (h >> (64 - BUCKET_BITS)) as usize
}

#[inline]
fn bucket_idx_of_h32(h32: u32) -> usize {
    (h32 >> (32 - BUCKET_BITS)) as usize
}

/// Fuses up to 64 `COUNT(DISTINCT col) FILTER (...)` arms into one `(gid, val) -> u64 mask` set.
#[derive(Clone, Debug)]
pub struct FusedDistinct {
    budget: usize,
    radix_cap: usize,
    tab: Vec<FusedEntry>,
    count: usize,
    buckets: Option<Vec<Vec<FusedEntry>>>,
    kept: usize,
    fresh: usize,
    scratch: Vec<u32>,
}

impl FusedDistinct {
    /// Creates a `FusedDistinct` with default radix escalation threshold (`65,536` slots).
    pub fn new(budget_bytes: usize) -> Self {
        Self::with_radix_cap(budget_bytes, FUSED_DEFAULT_RADIX_CAP)
    }

    /// Creates a `FusedDistinct` with a custom radix escalation threshold (power of 2 >= 64).
    pub fn with_radix_cap(budget_bytes: usize, radix_cap: usize) -> Self {
        let min_bytes = FUSED_FIRST_CAP * size_of::<FusedEntry>();
        Self {
            budget: budget_bytes.max(min_bytes),
            radix_cap: radix_cap.next_power_of_two().max(FUSED_FIRST_CAP),
            tab: vec![FusedEntry::default(); FUSED_FIRST_CAP],
            count: 0,
            buckets: None,
            kept: 0,
            fresh: 0,
            scratch: Vec::new(),
        }
    }

    #[inline]
    pub fn set_budget(&mut self, budget_bytes: usize) {
        self.budget = budget_bytes;
    }

    #[inline]
    pub const fn is_radix_mode(&self) -> bool {
        self.buckets.is_some()
    }

    /// Resident heap bytes held by table/buckets and scratch buffer.
    pub fn memory_bytes(&self) -> usize {
        let tab_bytes = self.tab.capacity().saturating_mul(size_of::<FusedEntry>());
        let bk_bytes = self.buckets.as_ref().map_or(0, |bks| {
            bks.iter()
                .map(|b| b.capacity().saturating_mul(size_of::<FusedEntry>()))
                .sum()
        });
        let scratch_bytes = self.scratch.capacity().saturating_mul(size_of::<u32>());
        tab_bytes
            .saturating_add(bk_bytes)
            .saturating_add(scratch_bytes)
    }

    fn try_grow_table(&mut self) -> bool {
        let new_cap = self.tab.len().saturating_mul(2);
        let projected = self
            .memory_bytes()
            .saturating_add(new_cap.saturating_mul(size_of::<FusedEntry>()));
        if projected > self.budget {
            return false;
        }
        let mut next = vec![FusedEntry::default(); new_cap];
        let mask = new_cap - 1;
        for &e in &self.tab {
            if e.gid1 == 0 {
                continue;
            }
            let h = du64_pair_hash(e.val, e.gid1 - 1);
            let mut pos = (h as usize) & mask;
            while next[pos].gid1 != 0 {
                pos = (pos + 1) & mask;
            }
            next[pos] = e;
        }
        self.tab = next;
        true
    }

    fn escalate_to_buckets(&mut self) -> bool {
        let mut counts = [0usize; BUCKETS];
        for &e in &self.tab {
            if e.gid1 != 0 {
                counts[bucket_idx_of_h32(e.h32)] += 1;
            }
        }
        let mut new_bytes = 0usize;
        let mut caps = [0usize; BUCKETS];
        for i in 0..BUCKETS {
            if counts[i] > 0 {
                caps[i] = counts[i].max(BUCKET_FIRST_CAP).next_power_of_two();
                new_bytes =
                    new_bytes.saturating_add(caps[i].saturating_mul(size_of::<FusedEntry>()));
            }
        }
        if self.memory_bytes().saturating_add(new_bytes) > self.budget {
            return false;
        }
        let mut bks: Vec<Vec<FusedEntry>> = (0..BUCKETS)
            .map(|i| {
                if caps[i] > 0 {
                    Vec::with_capacity(caps[i])
                } else {
                    Vec::new()
                }
            })
            .collect();
        for &e in &self.tab {
            if e.gid1 != 0 {
                bks[bucket_idx_of_h32(e.h32)].push(e);
            }
        }
        self.kept = self.count;
        self.fresh = 0;
        self.tab = Vec::new();
        self.buckets = Some(bks);
        true
    }

    fn dedup_bucket_ordered(b: &mut Vec<FusedEntry>) {
        if b.len() <= 1 {
            return;
        }
        b.sort_unstable_by(|a, c| a.gid1.cmp(&c.gid1).then_with(|| a.val.cmp(&c.val)));
        let mut out = 1usize;
        for i in 1..b.len() {
            let e = b[i];
            let prev = &mut b[out - 1];
            if prev.gid1 == e.gid1 && prev.val == e.val {
                prev.mask |= e.mask;
            } else {
                b[out] = e;
                out += 1;
            }
        }
        b.truncate(out);
    }

    fn dedup_bucket_hash(b: &mut Vec<FusedEntry>, scratch: &mut Vec<u32>, cap: usize) {
        if scratch.len() < cap {
            scratch.resize(cap, 0);
        }
        let (out, _) = dedup_fused_slice(b, &mut scratch[..cap]);
        b.truncate(out);
    }

    fn dedup_one_bucket(&mut self, idx: usize, final_pass: bool) -> bool {
        let len = match self.buckets.as_ref() {
            Some(bks) => bks[idx].len(),
            None => return true,
        };
        if len <= 1 {
            return true;
        }
        let cap = (len.saturating_mul(2)).max(64).next_power_of_two();
        let extra_scratch = if cap > self.scratch.capacity() {
            cap.saturating_sub(self.scratch.capacity())
                .saturating_mul(size_of::<u32>())
        } else {
            0
        };
        if extra_scratch > 0 && self.memory_bytes().saturating_add(extra_scratch) > self.budget {
            if !final_pass {
                return false;
            }
            if let Some(bks) = self.buckets.as_mut() {
                Self::dedup_bucket_ordered(&mut bks[idx]);
            }
            return true;
        }
        if let Some(bks) = self.buckets.as_mut() {
            Self::dedup_bucket_hash(&mut bks[idx], &mut self.scratch, cap);
        }
        true
    }

    fn reduce_all_buckets(&mut self, final_pass: bool) -> bool {
        for i in 0..BUCKETS {
            if !self.dedup_one_bucket(i, final_pass) {
                return false;
            }
        }
        if let Some(bks) = self.buckets.as_ref() {
            self.kept = bks.iter().map(Vec::len).sum();
        }
        self.fresh = 0;
        true
    }

    fn put_bucket(&mut self, gid: u32, val: u64, mask: u64, h: u64) -> bool {
        let trigger = self.radix_cap.saturating_mul(2).max(self.kept);
        if self.fresh >= trigger && !self.reduce_all_buckets(false) {
            return false;
        }
        let bidx = bucket_idx_of_h(h);
        let (len, cap) = match self.buckets.as_ref() {
            Some(bks) => (bks[bidx].len(), bks[bidx].capacity()),
            None => return false,
        };
        if len == cap {
            let next_cap = cap.saturating_mul(2).max(BUCKET_FIRST_CAP);
            let add_bytes = next_cap
                .saturating_sub(cap)
                .saturating_mul(size_of::<FusedEntry>());
            if self.memory_bytes().saturating_add(add_bytes) <= self.budget {
                if let Some(bks) = self.buckets.as_mut() {
                    bks[bidx].reserve_exact(next_cap - len);
                }
            } else {
                if cap == 0 || !self.dedup_one_bucket(bidx, false) {
                    return false;
                }
                let after = self.buckets.as_ref().map_or(cap, |bks| bks[bidx].len());
                if after > cap - cap / 4 {
                    return false;
                }
            }
        }
        if let Some(bks) = self.buckets.as_mut() {
            bks[bidx].push(FusedEntry {
                val,
                mask,
                gid1: gid.saturating_add(1),
                h32: pack_h32(h),
            });
            self.fresh += 1;
            true
        } else {
            false
        }
    }

    fn put_table(&mut self, gid: u32, val: u64, mask: u64, h: u64) -> bool {
        let gid1 = gid.saturating_add(1);
        let tmask = self.tab.len() - 1;
        let mut pos = (h as usize) & tmask;
        while self.tab[pos].gid1 != 0 {
            if self.tab[pos].val == val && self.tab[pos].gid1 == gid1 {
                self.tab[pos].mask |= mask;
                return true;
            }
            pos = (pos + 1) & tmask;
        }
        if (self.count + 1) * 10 > self.tab.len() * 7 {
            if self.tab.len() >= self.radix_cap {
                return self.escalate_to_buckets() && self.put_bucket(gid, val, mask, h);
            }
            if !self.try_grow_table() {
                return false;
            }
            let tmask2 = self.tab.len() - 1;
            pos = (h as usize) & tmask2;
            while self.tab[pos].gid1 != 0 {
                pos = (pos + 1) & tmask2;
            }
        }
        self.tab[pos] = FusedEntry {
            val,
            mask,
            gid1,
            h32: pack_h32(h),
        };
        self.count += 1;
        true
    }

    /// Offers `(gid, val)` with a 64-bit arm bitmask `mask`.
    ///
    /// Returns `true` if accepted (or `mask == 0`), `false` if `budget` is exhausted.
    #[inline]
    pub fn add(&mut self, gid: u32, val: u64, mask: u64) -> bool {
        if mask == 0 {
            return true;
        }
        let h = du64_pair_hash(val, gid);
        if self.buckets.is_some() {
            self.put_bucket(gid, val, mask, h)
        } else {
            self.put_table(gid, val, mask, h)
        }
    }

    /// Batch insert of `(gids[i], vals[i], masks[i])`.
    ///
    /// Returns the number of entries accepted before hitting `budget` (or `n` if all fit).
    pub fn add_batch(&mut self, gids: &[u32], vals: &[u64], masks: &[u64]) -> usize {
        let n = gids.len().min(vals.len()).min(masks.len());
        for i in 0..n {
            if !self.add(gids[i], vals[i], masks[i]) {
                return i;
            }
        }
        n
    }

    /// Deduplicates all entries and visits each unique `(gid, val, combined_mask)` once.
    pub fn for_each<F: FnMut(u32, u64, u64)>(&mut self, mut f: F) {
        if self.buckets.is_none() {
            for &e in &self.tab {
                if e.gid1 != 0 {
                    f(e.gid1 - 1, e.val, e.mask);
                }
            }
            return;
        }
        let _ = self.reduce_all_buckets(true);
        if let Some(bks) = self.buckets.as_ref() {
            for b in bks {
                for &e in b {
                    f(e.gid1 - 1, e.val, e.mask);
                }
            }
        }
    }

    /// Incrementally deduplicates and drains every bucket, freeing memory as it goes.
    pub fn drain<F: FnMut(u32, u64, u64)>(mut self, mut f: F) {
        self.scratch = Vec::new();
        if let Some(mut bks) = self.buckets.take() {
            for mut b in bks.drain(..) {
                Self::dedup_bucket_ordered(&mut b);
                for e in b {
                    f(e.gid1 - 1, e.val, e.mask);
                }
            }
            return;
        }
        for e in self.tab {
            if e.gid1 != 0 {
                f(e.gid1 - 1, e.val, e.mask);
            }
        }
    }

    /// Computes exact per-group 64-arm `COUNT(DISTINCT)` totals across all fused entries.
    pub fn arm_counts(&mut self) -> HashMap<u32, [u64; FUSED_MAX_ARMS]> {
        let mut out: HashMap<u32, [u64; FUSED_MAX_ARMS]> = HashMap::new();
        self.for_each(|gid, _val, mut mask| {
            let entry = out.entry(gid).or_insert([0u64; FUSED_MAX_ARMS]);
            while mask != 0 {
                let arm = mask.trailing_zeros() as usize;
                entry[arm] += 1;
                mask &= mask - 1;
            }
        });
        out
    }
}

/// Generic linear-probing in-place deduplicator over a power-of-two `slots` table.
/// Returns `(unique_count, probes)`.
pub fn dedup_hash_table<T: Copy>(
    entries: &mut [T],
    slots: &mut [u32],
    mut hash_of: impl FnMut(&T) -> u32,
    mut same_merge: impl FnMut(&mut T, &T) -> bool,
) -> (usize, u64) {
    slots.fill(0);
    let mask = slots.len() - 1;
    let mut out = 0usize;
    let mut probes = 0u64;
    for i in 0..entries.len() {
        let e = entries[i];
        let mut pos = (hash_of(&e) as usize) & mask;
        loop {
            probes += 1;
            let s = slots[pos];
            if s == 0 {
                entries[out] = e;
                out += 1;
                slots[pos] = out as u32;
                break;
            }
            let prev = &mut entries[(s - 1) as usize];
            if same_merge(prev, &e) {
                break;
            }
            pos = (pos + 1) & mask;
        }
    }
    (out, probes)
}

/// Deduplicates `entries` in place using linear-probing `slots` (power-of-two length).
/// Returns `(unique_count, probes)`.
fn dedup_fused_slice(entries: &mut [FusedEntry], slots: &mut [u32]) -> (usize, u64) {
    dedup_hash_table(
        entries,
        slots,
        |e| e.h32,
        |prev, e| {
            if prev.gid1 == e.gid1 && prev.val == e.val {
                prev.mask |= e.mask;
                true
            } else {
                false
            }
        },
    )
}
