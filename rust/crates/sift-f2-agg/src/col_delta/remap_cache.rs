//! Safe Rust bounded per-backend TID remap cache (`src/col/f2/col_delta/remap_cache.c`).
//!
//! Replaces the C `HTAB`, intrusive `dlist_head lru`/`own_list`, `RemapWriters` dynamic arrays,
//! Bloom filter, and LRU eviction/invalidation state machine in `remap_cache.c`.

use std::collections::{HashMap, VecDeque};

use sift_shred::sift_fmix64;

pub const CD_REMAP_CACHE_MAX: usize = 64;

/// Computes the 2-bit Bloom signature for `tid` (`remap_cache.c:tid_bloom_bits`).
#[inline]
pub const fn tid_bloom_bits(tid: u64) -> u64 {
    let h = sift_fmix64(tid);
    (1u64 << (h & 63)) | (1u64 << ((h >> 6) & 63))
}

/// Computes `(tid_min, tid_max, tid_bloom)` from a sorted slice of `new_tid`s.
pub fn remap_tid_bounds(sorted_new_tids: &[u64]) -> (u64, u64, u64) {
    if sorted_new_tids.is_empty() {
        return (0, 0, 0);
    }
    let tid_min = sorted_new_tids[0];
    let tid_max = sorted_new_tids[sorted_new_tids.len() - 1];
    let mut bloom = 0u64;
    for &t in sorted_new_tids {
        bloom |= tid_bloom_bits(t);
    }
    (tid_min, tid_max, bloom)
}

/// Tracks open concurrent writers observed while building one partition's remap map.
#[derive(Clone, Debug, Default)]
pub struct RemapWriters {
    pub xids: Vec<(u32, bool)>,
    pub untracked: bool,
    pub own: bool,
    pub last: u32,
    pub last_visible: bool,
}

impl RemapWriters {
    pub fn new() -> Self {
        Self::default()
    }

    /// Notes topmost concurrent writer `top` and its visibility verdict during build.
    pub fn note(&mut self, top: u32, visible: bool, open_max: usize) {
        if self.xids.iter().any(|&(x, _)| x == top) {
            return;
        }
        if self.xids.len() >= open_max {
            self.untracked = true;
            return;
        }
        self.xids.push((top, visible));
    }

    /// Returns `true` if all recorded concurrent writers still have the same visibility verdict.
    pub fn holds(&self, mut is_committed_or_current: impl FnMut(u32) -> bool) -> bool {
        if self.untracked {
            return false;
        }
        for &(xid, was_visible) in &self.xids {
            if is_committed_or_current(xid) != was_visible {
                return false;
            }
        }
        true
    }
}

/// Composite cache key `(RelFileLocator, part_id)`.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct CdRemapKey {
    pub spc_oid: u32,
    pub db_oid: u32,
    pub rel_number: u32,
    pub part_id: u64,
}

/// One cached per-partition remap entry holding opaque host pointers (`cx_addr`, `remap_addr`).
#[derive(Clone, Debug)]
pub struct CdRemapEntry {
    pub key: CdRemapKey,
    pub relhash: u32,
    pub own: bool,
    pub has_col_delta: bool,
    pub manifest_gen: u64,
    pub cd_appends: u64,
    pub new_tid_min: u64,
    pub new_tid_max: u64,
    pub new_tid_bloom: u64,
    pub cx_addr: usize,
    pub remap_addr: usize,
    pub writers: RemapWriters,
    pub bytes: usize,
    pub tick: u64,
}

impl CdRemapEntry {
    /// Fast O(1) rejection test before probing the sorted remap map for `tid`.
    #[inline]
    pub const fn may_contain_tid(&self, tid: u64) -> bool {
        if !self.has_col_delta
            || self.remap_addr == 0
            || tid < self.new_tid_min
            || tid > self.new_tid_max
        {
            return false;
        }
        let bits = tid_bloom_bits(tid);
        (self.new_tid_bloom & bits) == bits
    }
}

/// Bounded 64-slot LRU cache of per-partition TID remap maps.
#[derive(Debug, Default)]
pub struct CdRemapCache {
    slots: HashMap<CdRemapKey, CdRemapEntry>,
    lru: VecDeque<CdRemapKey>,
}

impl CdRemapCache {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    fn move_to_tail(&mut self, key: CdRemapKey) {
        if let Some(pos) = self.lru.iter().position(|&k| k == key) {
            self.lru.remove(pos);
        }
        self.lru.push_back(key);
    }

    /// Finds an up-to-date cached entry matching `(manifest_gen, cd_appends)` and open writers.
    /// On hit, updates its LRU tick and moves it to the MRU tail.
    pub fn find_current(
        &mut self,
        key: CdRemapKey,
        manifest_gen: u64,
        cd_appends: u64,
        new_tick: u64,
        writer_check: impl FnMut(u32) -> bool,
    ) -> Option<&CdRemapEntry> {
        let valid = self.slots.get(&key).is_some_and(|s| {
            s.manifest_gen == manifest_gen
                && s.cd_appends == cd_appends
                && s.writers.holds(writer_check)
        });
        if !valid {
            return None;
        }
        if let Some(s) = self.slots.get_mut(&key) {
            s.tick = new_tick;
        }
        self.move_to_tail(key);
        self.slots.get(&key)
    }

    /// Returns the oldest LRU entry's tick, or `u64::MAX` when empty.
    #[inline]
    pub fn oldest_tick(&self) -> u64 {
        self.lru
            .front()
            .and_then(|k| self.slots.get(k))
            .map_or(u64::MAX, |s| s.tick)
    }

    /// Evicts the least-recently-used entry, returning `Some(cx_addr)` (`0` if contextless)
    /// or `None` if the cache is empty.
    pub fn evict_one(&mut self) -> Option<usize> {
        let key = self.lru.pop_front()?;
        self.slots.remove(&key).map(|s| s.cx_addr)
    }

    /// Removes `key` if present, returning its `cx_addr` (if non-zero).
    pub fn drop_key(&mut self, key: CdRemapKey) -> Option<usize> {
        let entry = self.slots.remove(&key)?;
        if let Some(pos) = self.lru.iter().position(|&k| k == key) {
            self.lru.remove(pos);
        }
        Some(entry.cx_addr)
    }

    /// Inserts or replaces `entry`, enforcing `CD_REMAP_CACHE_MAX`, and returns all displaced
    /// non-zero `cx_addr`s that the host must delete.
    pub fn store(&mut self, entry: CdRemapEntry) -> Vec<usize> {
        let mut to_delete = Vec::new();
        let key = entry.key;
        if let Some(old_cx) = self.drop_key(key)
            && old_cx != 0
        {
            to_delete.push(old_cx);
        }
        while self.slots.len() >= CD_REMAP_CACHE_MAX {
            match self.evict_one() {
                Some(cx) if cx != 0 => to_delete.push(cx),
                Some(_) => {}
                None => break,
            }
        }
        self.slots.insert(key, entry);
        self.lru.push_back(key);
        to_delete
    }

    /// Handles transaction end (`commit = true` clears `own` markers; `commit = false` drops
    /// all entries built with current-transaction writes and returns their non-zero `cx_addr`s).
    pub fn on_xact_end(&mut self, commit: bool) -> Vec<usize> {
        let mut to_delete = Vec::new();
        if commit {
            for s in self.slots.values_mut() {
                s.own = false;
            }
            return to_delete;
        }
        let own_keys: Vec<CdRemapKey> = self
            .slots
            .iter()
            .filter_map(|(&k, s)| s.own.then_some(k))
            .collect();
        for k in own_keys {
            if let Some(cx) = self.drop_key(k)
                && cx != 0
            {
                to_delete.push(cx);
            }
        }
        to_delete
    }

    /// Invalidates all entries whose `relhash` matches `hits(relhash, hashvalue)`, returning
    /// their non-zero `cx_addr`s for host cleanup.
    pub fn invalidate(&mut self, hashvalue: u32, hits: impl Fn(u32, u32) -> bool) -> Vec<usize> {
        let drop_keys: Vec<CdRemapKey> = self
            .slots
            .iter()
            .filter_map(|(&k, s)| hits(s.relhash, hashvalue).then_some(k))
            .collect();
        let mut to_delete = Vec::new();
        for k in drop_keys {
            if let Some(cx) = self.drop_key(k)
                && cx != 0
            {
                to_delete.push(cx);
            }
        }
        to_delete
    }
}
