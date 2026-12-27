//! ClickHouse-style two-level 256-bucket hash table (`TwoLevelHt`).
//!
//! Mirrors `src/agg/planning.h` and `src/agg/ht/twolevel.c`:
//! - Starts as a single flat `SaltedHt` for cache-optimal low-cardinality aggregation.
//! - Automatically escalates to 256 independent bucket `SaltedHt`s routed by top 8 hash bits
//!   (`hash >> 56`) at `TWOLEVEL_THRESHOLD` (`98,304` groups, or custom threshold).
//! - Supports LRU coldest-bucket eviction into `GroupSpill` (`spilled_mask: [u64; 4]`) and
//!   zero-copy per-bucket merging for parallel workers.

use sift_host::SiftError;

use crate::hash::hash_radix;
use crate::salted::{AggSlot64, HT_MIN_SLOTS, HtConfig, InlineKey16, SaltedHt, UpsertOutcome};

/// Number of radix bits selecting the two-level bucket (`hash >> 56`).
pub(crate) const TWOLEVEL_BITS: u32 = 8;
/// Total number of buckets in two-level mode (`256`).
pub(crate) const TWOLEVEL_BUCKETS: usize = 1 << TWOLEVEL_BITS;
/// Default automatic single-level -> two-level escalation threshold (`~100K` groups).
pub const TWOLEVEL_THRESHOLD: usize = 98_304;

/// Location of a slot inside a `TwoLevelHt`.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum TwoLevelLoc {
    Single(usize),
    Bucket { bucket: usize, slot: usize },
}

/// Result of an upsert into `TwoLevelHt`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum TwoLevelUpsert {
    Found(TwoLevelLoc),
    Inserted(TwoLevelLoc),
    Locked,
}

impl TwoLevelUpsert {}

/// ClickHouse-style adaptive single-level -> 256-bucket hash table.
#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct TwoLevelHt {
    config: HtConfig,
    threshold: usize,
    two_level: bool,
    single: Option<SaltedHt>,
    buckets: Vec<Option<SaltedHt>>,
    bucket_epoch: [u64; TWOLEVEL_BUCKETS],
    spilled_mask: [u64; TWOLEVEL_BUCKETS / 64],
    epoch: u64,
    count: usize,
    evictions: u32,
}

impl TwoLevelHt {
    /// Returns the bucket index (`0..256`) for a 64-bit hash (`hash >> 56`).
    #[inline]
    pub(crate) const fn bucket_of(hash: u64) -> usize {
        hash_radix(hash, TWOLEVEL_BITS)
    }

    /// Creates a new `TwoLevelHt` starting in single-level mode with default escalation threshold.
    pub fn new(config: HtConfig) -> Result<Self, SiftError> {
        Self::with_threshold(config, TWOLEVEL_THRESHOLD)
    }

    /// Creates a new `TwoLevelHt` with an explicit escalation threshold.
    pub fn with_threshold(config: HtConfig, threshold: usize) -> Result<Self, SiftError> {
        let single_cfg = HtConfig {
            max_bytes: None, // TwoLevelHt enforces aggregate max_bytes across all buckets.
            ..config
        };
        let single = SaltedHt::with_config(single_cfg)?;
        if let Some(limit) = config.max_bytes
            && single.memory_bytes() > limit
        {
            return Err(SiftError::WorkMem {
                msg: format!(
                    "TwoLevelHt initial allocation ({} B) exceeds work_mem ({limit} B)",
                    single.memory_bytes()
                ),
            });
        }
        Ok(Self {
            config,
            threshold: threshold.max(1),
            two_level: false,
            single: Some(single),
            buckets: Vec::new(),
            bucket_epoch: [0; TWOLEVEL_BUCKETS],
            spilled_mask: [0; TWOLEVEL_BUCKETS / 64],
            epoch: 0,
            count: 0,
            evictions: 0,
        })
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.count
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Total resident memory across single-level or all active buckets.
    pub fn memory_bytes(&self) -> usize {
        if !self.two_level {
            return self.single.as_ref().map_or(0, SaltedHt::memory_bytes);
        }
        self.buckets
            .iter()
            .filter_map(|b| b.as_ref())
            .map(SaltedHt::memory_bytes)
            .sum()
    }

    fn bucket_config(&self, min_slots: usize) -> HtConfig {
        HtConfig {
            min_slots: min_slots.max(HT_MIN_SLOTS),
            wide_key: self.config.wide_key,
            ext_stride: self.config.ext_stride,
            inline_ext: self.config.inline_ext,
            max_bytes: None,
            lock_at: None,
        }
    }

    fn ensure_bucket(
        &mut self,
        bucket: usize,
        min_slots: usize,
    ) -> Result<&mut SaltedHt, SiftError> {
        if self.buckets[bucket].is_none() {
            let bht = SaltedHt::with_config(self.bucket_config(min_slots))?;
            self.buckets[bucket] = Some(bht);
        }
        self.buckets[bucket]
            .as_mut()
            .ok_or_else(|| SiftError::Invariant {
                msg: format!("TwoLevelHt bucket {bucket} missing after init"),
            })
    }

    /// Converts from single-level mode into 256 independent bucket tables.
    pub(crate) fn convert_to_two_level(&mut self) -> Result<(), SiftError> {
        if self.two_level {
            return Ok(());
        }
        let Some(src) = self.single.take() else {
            self.two_level = true;
            self.buckets = (0..TWOLEVEL_BUCKETS).map(|_| None).collect();
            return Ok(());
        };
        let mut per_bucket = [0usize; TWOLEVEL_BUCKETS];
        for (_, s) in src.iter() {
            per_bucket[Self::bucket_of(s.hash64)] += 1;
        }
        self.buckets = (0..TWOLEVEL_BUCKETS).map(|_| None).collect();
        self.epoch = self.epoch.wrapping_add(1);
        let cur_epoch = self.epoch;

        for (slot_idx, s) in src.iter() {
            let b = Self::bucket_of(s.hash64);
            let want = ((per_bucket[b] * 8) / 7 + 1).max(HT_MIN_SLOTS);
            let bht = self.ensure_bucket(b, want)?;
            bht.absorb_slot(&src, slot_idx, |_, _, _, _| {})?;
            self.bucket_epoch[b] = cur_epoch;
        }
        self.count = src.len();
        self.two_level = true;
        Ok(())
    }

    fn check_aggregate_budget(&self) -> Result<(), SiftError> {
        if let Some(limit) = self.config.max_bytes {
            let cur = self.memory_bytes();
            if cur > limit {
                return Err(SiftError::WorkMem {
                    msg: format!("TwoLevelHt memory ({cur} B) exceeds work_mem ({limit} B)"),
                });
            }
        }
        Ok(())
    }

    /// Accesses a slot by its `TwoLevelLoc`.
    #[inline]
    pub fn slot(&self, loc: TwoLevelLoc) -> Option<&AggSlot64> {
        match loc {
            TwoLevelLoc::Single(idx) => self.single.as_ref().map(|ht| ht.slot(idx)),
            TwoLevelLoc::Bucket { bucket, slot } => self
                .buckets
                .get(bucket)
                .and_then(|b| b.as_ref())
                .map(|ht| ht.slot(slot)),
        }
    }

    /// Mutably accesses a slot by its `TwoLevelLoc`.
    #[inline]
    pub fn slot_mut(&mut self, loc: TwoLevelLoc) -> Option<&mut AggSlot64> {
        match loc {
            TwoLevelLoc::Single(idx) => self.single.as_mut().map(|ht| ht.slot_mut(idx)),
            TwoLevelLoc::Bucket { bucket, slot } => self
                .buckets
                .get_mut(bucket)
                .and_then(|b| b.as_mut())
                .map(|ht| ht.slot_mut(slot)),
        }
    }

    /// Reads extended state bytes for `loc`.
    #[inline]
    pub fn ext_bytes(&self, loc: TwoLevelLoc) -> &[u8] {
        match loc {
            TwoLevelLoc::Single(idx) => self.single.as_ref().map_or(&[], |ht| ht.ext_bytes(idx)),
            TwoLevelLoc::Bucket { bucket, slot } => self
                .buckets
                .get(bucket)
                .and_then(|b| b.as_ref())
                .map_or(&[], |ht| ht.ext_bytes(slot)),
        }
    }

    /// Mutably reads extended state bytes for `loc`.
    #[inline]
    pub fn ext_bytes_mut(&mut self, loc: TwoLevelLoc) -> &mut [u8] {
        match loc {
            TwoLevelLoc::Single(idx) => self
                .single
                .as_mut()
                .map_or(&mut [], |ht| ht.ext_bytes_mut(idx)),
            TwoLevelLoc::Bucket { bucket, slot } => self
                .buckets
                .get_mut(bucket)
                .and_then(|b| b.as_mut())
                .map_or(&mut [], |ht| ht.ext_bytes_mut(slot)),
        }
    }

    /// Looks up an inline 16-byte key without mutating the table.
    #[inline]
    pub fn find(&self, hash: u64, key: InlineKey16) -> Option<TwoLevelLoc> {
        if !self.two_level {
            return self
                .single
                .as_ref()
                .and_then(|ht| ht.find(hash, key))
                .map(TwoLevelLoc::Single);
        }
        let b = Self::bucket_of(hash);
        self.buckets[b]
            .as_ref()
            .and_then(|ht| ht.find(hash, key))
            .map(|slot| TwoLevelLoc::Bucket { bucket: b, slot })
    }

    /// Looks up a wide key `(bytes, nulls)` without mutating the table.
    #[inline]
    pub fn find_wide(&self, hash: u64, bytes: &[u8], nulls: u64) -> Option<TwoLevelLoc> {
        if !self.two_level {
            return self
                .single
                .as_ref()
                .and_then(|ht| ht.find_wide(hash, bytes, nulls))
                .map(TwoLevelLoc::Single);
        }
        let b = Self::bucket_of(hash);
        self.buckets[b]
            .as_ref()
            .and_then(|ht| ht.find_wide(hash, bytes, nulls))
            .map(|slot| TwoLevelLoc::Bucket { bucket: b, slot })
    }

    fn upsert_impl(
        &mut self,
        hash: u64,
        op: impl FnOnce(&mut SaltedHt) -> Result<UpsertOutcome, SiftError>,
        find_locked: Option<impl FnOnce(&Self) -> Option<TwoLevelLoc>>,
    ) -> Result<TwoLevelUpsert, SiftError> {
        if !self.two_level && self.count >= self.threshold {
            self.convert_to_two_level()?;
        }
        let res = if !self.two_level {
            let Some(single) = self.single.as_mut() else {
                return Err(SiftError::Invariant {
                    msg: "TwoLevelHt single table missing in single-level mode".to_owned(),
                });
            };
            match op(single)? {
                UpsertOutcome::Found(idx) => TwoLevelUpsert::Found(TwoLevelLoc::Single(idx)),
                UpsertOutcome::Inserted(idx) => {
                    self.count += 1;
                    TwoLevelUpsert::Inserted(TwoLevelLoc::Single(idx))
                }
                UpsertOutcome::Locked => TwoLevelUpsert::Locked,
            }
        } else {
            if let Some(lock) = self.config.lock_at
                && self.count >= lock
                && let Some(find) = find_locked
            {
                return Ok(match find(self) {
                    Some(loc) => TwoLevelUpsert::Found(loc),
                    None => TwoLevelUpsert::Locked,
                });
            }
            let b = Self::bucket_of(hash);
            let bht = self.ensure_bucket(b, HT_MIN_SLOTS)?;
            let out = op(bht)?;
            self.epoch = self.epoch.wrapping_add(1);
            self.bucket_epoch[b] = self.epoch;
            match out {
                UpsertOutcome::Found(slot) => {
                    TwoLevelUpsert::Found(TwoLevelLoc::Bucket { bucket: b, slot })
                }
                UpsertOutcome::Inserted(slot) => {
                    self.count += 1;
                    TwoLevelUpsert::Inserted(TwoLevelLoc::Bucket { bucket: b, slot })
                }
                UpsertOutcome::Locked => TwoLevelUpsert::Locked,
            }
        };
        self.check_aggregate_budget()?;
        Ok(res)
    }

    /// Upserts an inline 16-byte key, escalating automatically at `threshold`.
    pub fn upsert(&mut self, hash: u64, key: InlineKey16) -> Result<TwoLevelUpsert, SiftError> {
        self.upsert_impl(
            hash,
            |ht| ht.upsert(hash, key),
            Some(|this: &Self| this.find(hash, key)),
        )
    }

    /// Upserts a wide key `(bytes, nulls)`, escalating automatically at `threshold`.
    pub fn upsert_wide(
        &mut self,
        hash: u64,
        bytes: &[u8],
        nulls: u64,
    ) -> Result<TwoLevelUpsert, SiftError> {
        self.upsert_impl(
            hash,
            |ht| ht.upsert_wide(hash, bytes, nulls),
            None::<fn(&Self) -> Option<TwoLevelLoc>>,
        )
    }

    /// Batch upsert of inline 16-byte keys, refreshing indices if a bucket rehashes mid-batch.
    pub fn upsert_batch(
        &mut self,
        hashes: &[u64],
        keys: &[InlineKey16],
        out: &mut [Option<TwoLevelLoc>],
    ) -> Result<usize, SiftError> {
        let n = hashes.len().min(keys.len()).min(out.len());
        if !self.two_level && self.count.saturating_add(n) >= self.threshold {
            self.convert_to_two_level()?;
        }
        let before = self.count;
        if !self.two_level {
            let Some(single) = self.single.as_mut() else {
                return Err(SiftError::Invariant {
                    msg: "TwoLevelHt single table missing in single-level mode".to_owned(),
                });
            };
            let mut tmp = vec![None; n];
            let added = single.upsert_batch(&hashes[..n], &keys[..n], &mut tmp)?;
            for i in 0..n {
                out[i] = tmp[i].map(TwoLevelLoc::Single);
            }
            self.count = single.len();
            self.check_aggregate_budget()?;
            return Ok(added);
        }
        self.epoch = self.epoch.wrapping_add(1);
        let cur_epoch = self.epoch;
        for i in 0..n {
            let b = Self::bucket_of(hashes[i]);
            let bht = self.ensure_bucket(b, HT_MIN_SLOTS)?;
            let gen_before = bht.gen_id();
            let res = bht.upsert(hashes[i], keys[i])?;
            out[i] = res
                .index()
                .map(|slot| TwoLevelLoc::Bucket { bucket: b, slot });
            if bht.gen_id() != gen_before {
                for j in 0..i {
                    if Self::bucket_of(hashes[j]) == b && out[j].is_some() {
                        out[j] = bht
                            .find(hashes[j], keys[j])
                            .map(|slot| TwoLevelLoc::Bucket { bucket: b, slot });
                    }
                }
            }
            if res.is_inserted() {
                self.count += 1;
            }
            self.bucket_epoch[b] = cur_epoch;
        }
        self.check_aggregate_budget()?;
        Ok(self.count - before)
    }

    /// Removes an inline 16-byte key.
    pub fn remove(&mut self, hash: u64, key: InlineKey16) -> Option<AggSlot64> {
        if !self.two_level {
            let removed = self.single.as_mut()?.remove(hash, key)?;
            self.count -= 1;
            return Some(removed);
        }
        let b = Self::bucket_of(hash);
        let removed = self.buckets[b].as_mut()?.remove(hash, key)?;
        self.count -= 1;
        Some(removed)
    }
}
