#![forbid(unsafe_code)]

//! Safe LRU + memoization state machine for Format 2 pending-delete and
//! column-delta log chain caches.

use std::collections::{HashMap, VecDeque};

pub(crate) const CHAIN_BLCKSZ: u64 = 8192;
pub const CHAIN_INVALID_BLOCK: u32 = 0xFFFF_FFFF;
pub(crate) const SIFT_CDLA_INDEXED_DIR: u16 = 0x10;
pub(crate) const SIFT_CDDIR_FLAT_PAGES: u16 = 4;
pub(crate) const CHAIN_LOG_ROWS_PER_PAGE: u64 = CHAIN_BLCKSZ / 3;
pub(crate) const CHAIN_LOG_BYTES_PER_ROW: u64 = 100;
pub(crate) const CHAIN_LOG_BYTES_PER_PAGE: u64 =
    CHAIN_BLCKSZ + CHAIN_LOG_ROWS_PER_PAGE * CHAIN_LOG_BYTES_PER_ROW;

/// Format-agnostic relation file locator triple `(spc_oid, db_oid, rel_number)`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct CacheRelLocator {
    pub spc_oid: u32,
    pub db_oid: u32,
    pub rel_number: u32,
}

/// Page-level validity stamp matching `CPageStamp`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ChainPageStamp {
    pub blk: u32,
    pub page_gen: u64,
    pub lsn: u64,
    pub used: u16,
    pub crc: u32,
}

/// Lookup key for one cached pending-delete or column-delta chain.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct ChainKey {
    pub part_id: u64,
    pub loc: CacheRelLocator,
    pub head: u32,
}

/// Metadata for one cached (or uncached) chain slot holding opaque host handles.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ChainSlot<Cx, Log> {
    pub key: ChainKey,
    pub cx: Cx,
    pub log: Log,
    pub is_probe: bool,
    pub ready: bool,
    pub relhash: u32,
    pub manifest_gen: u64,
    pub tail_seq: u64,
    pub stamp: ChainPageStamp,
    pub appends: u64,
    pub checked_epoch: u64,
    pub tick: u64,
}

/// Direct-mapped 64-entry memo of tail-backed `pd_head` block numbers.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PdHeadMemo {
    pub loc: CacheRelLocator,
    pub part_id: u64,
    pub manifest_gen: u64,
    pub appends: u64,
    pub relhash: u32,
    pub tail_blk: u32,
    pub pd_head: u32,
    pub valid: bool,
}

/// 4-entry FIFO memo of `sift_col_delta_log_fits` budget evaluations.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct FitsMemo {
    pub loc: CacheRelLocator,
    pub part_id: u64,
    pub head_blk: u32,
    pub npages: u32,
    pub appends: u64,
    pub budget: u64,
    pub fits: bool,
    pub valid: bool,
}

/// Fast-path decision for `sift_col_delta_log_fits` before reading the chain.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ChainFitsFast {
    Fits,
    TooLarge,
    NeedRowCount,
}

/// Evaluates whether a column-delta chain fits `budget` without scanning rows.
#[must_use]
pub const fn eval_chain_fits_fast(npages: u16, flags: u16, budget: u64) -> ChainFitsFast {
    let np = npages as u64;
    if budget == 0 || np * CHAIN_BLCKSZ > budget {
        return ChainFitsFast::TooLarge;
    }
    if np <= budget / CHAIN_LOG_BYTES_PER_PAGE {
        return ChainFitsFast::Fits;
    }
    if (flags & SIFT_CDLA_INDEXED_DIR) == 0 && npages > SIFT_CDDIR_FLAT_PAGES {
        return ChainFitsFast::TooLarge;
    }
    ChainFitsFast::NeedRowCount
}

/// Evaluates exact chain byte footprint against `budget` after counting rows.
#[must_use]
pub const fn eval_chain_fits_rows(npages: u16, rows: u64, budget: u64) -> bool {
    (npages as u64) * CHAIN_BLCKSZ + rows.saturating_mul(CHAIN_LOG_BYTES_PER_ROW) <= budget
}

/// Pure safe Rust state machine for `tbl_chain_cache.rs`.
#[derive(Clone, Debug)]
pub struct ChainCacheCore<Cx, Log> {
    pub initialized: bool,
    slots: HashMap<ChainKey, ChainSlot<Cx, Log>>,
    lru: VecDeque<ChainKey>,
    pub uncached_pd: Option<ChainSlot<Cx, Log>>,
    pub uncached_cd: Option<ChainSlot<Cx, Log>>,
    pd_memo: [PdHeadMemo; 64],
    fits_memo: [FitsMemo; 4],
    fits_next: usize,
}

impl<Cx, Log> Default for ChainCacheCore<Cx, Log> {
    fn default() -> Self {
        Self::new()
    }
}

/// Result of [`ChainCacheCore::find_ready`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ChainReadyLookup<Cx, Log> {
    pub found: Option<(bool, ChainSlot<Cx, Log>)>,
    pub dropped_unready: Option<ChainSlot<Cx, Log>>,
}

impl<Cx, Log> ChainCacheCore<Cx, Log> {
    #[must_use]
    pub fn new() -> Self {
        Self {
            initialized: false,
            slots: HashMap::new(),
            lru: VecDeque::new(),
            uncached_pd: None,
            uncached_cd: None,
            pd_memo: [PdHeadMemo::default(); 64],
            fits_memo: [FitsMemo::default(); 4],
            fits_next: 0,
        }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    #[must_use]
    pub fn get(&self, key: &ChainKey) -> Option<&ChainSlot<Cx, Log>> {
        self.slots.get(key)
    }

    pub fn get_mut(&mut self, key: &ChainKey) -> Option<&mut ChainSlot<Cx, Log>> {
        self.slots.get_mut(key)
    }

    /// Removes `key` from `slots` and `lru`, returning the removed slot (if any)
    /// so the caller can free its host context outside borrow guards.
    pub fn remove_slot(&mut self, key: &ChainKey) -> Option<ChainSlot<Cx, Log>> {
        self.lru.retain(|k| k != key);
        self.slots.remove(key)
    }

    /// Inserts or replaces `slot` at the MRU end of `lru`, returning any displaced slot.
    pub fn insert_slot(&mut self, slot: ChainSlot<Cx, Log>) -> Option<ChainSlot<Cx, Log>> {
        let key = slot.key;
        let displaced = self.remove_slot(&key);
        self.slots.insert(key, slot);
        self.lru.push_back(key);
        displaced
    }

    /// Updates `tick` on `key` and moves `key` to the MRU end of `lru`.
    pub fn touch(&mut self, key: &ChainKey, tick: u64) {
        if let Some(s) = self.slots.get_mut(key) {
            s.tick = tick;
        }
        if self.lru.back() != Some(key) {
            self.lru.retain(|k| k != key);
            self.lru.push_back(*key);
        }
    }

    /// Takes the uncached PD or CD slot (if present) for cleanup.
    pub fn take_uncached(&mut self, is_cd: bool) -> Option<ChainSlot<Cx, Log>> {
        if is_cd {
            self.uncached_cd.take()
        } else {
            self.uncached_pd.take()
        }
    }

    /// Replaces the uncached PD or CD slot, returning the previously installed slot.
    pub fn replace_uncached(
        &mut self,
        is_cd: bool,
        mut slot: ChainSlot<Cx, Log>,
    ) -> Option<ChainSlot<Cx, Log>> {
        slot.ready = true;
        if is_cd {
            self.uncached_cd.replace(slot)
        } else {
            self.uncached_pd.replace(slot)
        }
    }

    /// Looks up a ready slot (cached or matching uncached). If a cached slot is
    /// found with `!ready`, removes and returns it in `dropped_unready`.
    pub fn find_ready(
        &mut self,
        key: &ChainKey,
        is_cd: bool,
        mgen_match: Option<u64>,
    ) -> ChainReadyLookup<Cx, Log>
    where
        Cx: Copy,
        Log: Copy,
    {
        if let Some(s) = self.slots.get(key).copied() {
            if !s.ready {
                let dropped = self.remove_slot(key);
                return ChainReadyLookup {
                    found: None,
                    dropped_unready: dropped,
                };
            }
            return ChainReadyLookup {
                found: Some((false, s)),
                dropped_unready: None,
            };
        }
        let uncached = if is_cd {
            self.uncached_cd
        } else {
            self.uncached_pd
        };
        if let Some(u) = uncached
            && u.ready
            && u.key == *key
            && mgen_match.is_none_or(|mg| u.manifest_gen == mg)
        {
            return ChainReadyLookup {
                found: Some((true, u)),
                dropped_unready: None,
            };
        }
        ChainReadyLookup {
            found: None,
            dropped_unready: None,
        }
    }

    /// Finds the oldest ready slot not used in the active transaction.
    pub(crate) fn oldest_evictable_key(
        &self,
        used_in_xact: impl Fn(u64) -> bool,
    ) -> Option<ChainKey> {
        for k in &self.lru {
            if let Some(s) = self.slots.get(k)
                && s.ready
                && !used_in_xact(s.tick)
            {
                return Some(*k);
            }
        }
        None
    }

    /// Returns the tick of the oldest evictable slot, or `u64::MAX` if none.
    pub fn oldest_evictable_tick(&self, used_in_xact: impl Fn(u64) -> bool) -> u64 {
        self.oldest_evictable_key(used_in_xact)
            .and_then(|k| self.slots.get(&k))
            .map_or(u64::MAX, |s| s.tick)
    }

    /// Evicts the oldest evictable slot and returns it for host cleanup.
    pub fn evict_one(&mut self, used_in_xact: impl Fn(u64) -> bool) -> Option<ChainSlot<Cx, Log>> {
        let key = self.oldest_evictable_key(used_in_xact)?;
        self.remove_slot(&key)
    }

    /// Invalidates all `pd_memo` entries and removes all cached slots matching `hits(relhash)`.
    pub fn invalidate_matching(&mut self, hits: impl Fn(u32) -> bool) -> Vec<ChainSlot<Cx, Log>> {
        for m in &mut self.pd_memo {
            if m.valid && hits(m.relhash) {
                m.valid = false;
            }
        }
        let victims: Vec<ChainKey> = self
            .slots
            .iter()
            .filter_map(|(&k, s)| hits(s.relhash).then_some(k))
            .collect();
        let mut removed = Vec::with_capacity(victims.len());
        for k in victims {
            if let Some(s) = self.remove_slot(&k) {
                removed.push(s);
            }
        }
        removed
    }

    #[inline]
    fn pd_memo_index(part_id: u64, loc: CacheRelLocator) -> usize {
        ((part_id ^ u64::from(loc.rel_number)) & 63) as usize
    }

    /// Looks up a tail-backed `pd_head` memo entry.
    #[must_use]
    pub fn pd_memo_lookup(
        &self,
        loc: CacheRelLocator,
        part_id: u64,
        tail_blk: u32,
        manifest_gen: u64,
        appends: u64,
    ) -> Option<u32> {
        let m = self.pd_memo[Self::pd_memo_index(part_id, loc)];
        if m.valid
            && m.loc == loc
            && m.part_id == part_id
            && m.tail_blk == tail_blk
            && m.manifest_gen == manifest_gen
            && m.appends == appends
        {
            Some(m.pd_head)
        } else {
            None
        }
    }

    /// Stores a tail-backed `pd_head` memo entry.
    pub fn pd_memo_store(&mut self, memo: PdHeadMemo) {
        let idx = Self::pd_memo_index(memo.part_id, memo.loc);
        self.pd_memo[idx] = memo;
    }

    /// Looks up a cached `fits` decision.
    #[must_use]
    pub fn fits_memo_lookup(
        &self,
        loc: CacheRelLocator,
        part_id: u64,
        head_blk: u32,
        npages: u32,
        appends: u64,
        budget: u64,
    ) -> Option<bool> {
        self.fits_memo.iter().find_map(|m| {
            if m.valid
                && m.loc == loc
                && m.part_id == part_id
                && m.head_blk == head_blk
                && m.npages == npages
                && m.appends == appends
                && m.budget == budget
            {
                Some(m.fits)
            } else {
                None
            }
        })
    }

    /// Records a `fits` evaluation in the 4-slot ring memo.
    pub fn fits_memo_store(&mut self, memo: FitsMemo) {
        let idx = self.fits_next & 3;
        self.fits_next = self.fits_next.wrapping_add(1);
        self.fits_memo[idx] = memo;
    }
}
