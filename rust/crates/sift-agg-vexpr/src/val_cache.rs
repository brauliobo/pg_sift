//! 4096-entry, 1 MiB capped single-input expression memoization cache (`ValCache`)
//! with automatic disable on `< 10%` hit rate.
//!
//! Exact safe port of `SiftValCache` in `src/agg/expr/pg.h`.

use sift_shred::sift_fmix64;

/// Initial open-addressed table capacity (`SIFT_VAL_CACHE_INIT_CAP`).
pub const VAL_CACHE_INIT_CAP: usize = 64;
/// Maximum cached distinct keys (`SIFT_VAL_CACHE_MAX_ENTRIES`).
pub const VAL_CACHE_MAX_ENTRIES: usize = 4096;
/// Maximum table slot capacity (`<= 50%` load at 4096 entries).
pub const VAL_CACHE_MAX_CAP: usize = 8192;
/// Maximum byte length of a cached string key (`SIFT_VAL_CACHE_MAX_KEY_LEN`).
pub const VAL_CACHE_MAX_KEY_LEN: usize = 256;
/// Hard resident byte cap (1 MiB, `SIFT_VAL_CACHE_MAX_BYTES`).
pub const VAL_CACHE_MAX_BYTES: usize = 1024 * 1024;
/// Probe count at which the `< 10%` hit-rate auto-disable gate evaluates.
pub const VAL_CACHE_PROBE_THRESHOLD: u32 = 4096;

#[derive(Clone, Debug)]
enum CacheKey {
    Int(i64),
    Bytes(Vec<u8>),
}

#[derive(Clone, Debug)]
struct CacheSlot<V> {
    hash: u64, // 0 = empty; live hashes forced nonzero via `| 1`
    key: CacheKey,
    val: Option<V>,
}

/// Statistics snapshot for [`ValCache`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ValCacheStats {
    pub entries: usize,
    pub capacity: usize,
    pub mem_bytes: usize,
    pub probes: u32,
    pub hits: u32,
    pub frozen: bool,
    pub disabled: bool,
}

/// Open-addressed memoization cache for pure 1-input scalar/text expressions.
///
/// - Enforces hard caps of `4096` entries and `1 MiB` memory (freezing inserts once hit).
/// - Automatically disables itself and frees all slots when `probes >= 4096` and
///   hit rate `< 10%` (`hits * 10 < probes`).
#[derive(Clone, Debug)]
pub struct ValCache<V> {
    slots: Vec<Option<CacheSlot<V>>>,
    n_entries: usize,
    mem_bytes: usize,
    probes: u32,
    hits: u32,
    null_cached: Option<Option<V>>,
    frozen: bool,
    disabled: bool,
}

impl<V> Default for ValCache<V> {
    fn default() -> Self {
        Self::new()
    }
}

impl<V> ValCache<V> {
    pub fn new() -> Self {
        Self {
            slots: (0..VAL_CACHE_INIT_CAP).map(|_| None).collect(),
            n_entries: 0,
            mem_bytes: VAL_CACHE_INIT_CAP * 48,
            probes: 0,
            hits: 0,
            null_cached: None,
            frozen: false,
            disabled: false,
        }
    }

    pub fn stats(&self) -> ValCacheStats {
        ValCacheStats {
            entries: self.n_entries,
            capacity: self.slots.len(),
            mem_bytes: self.mem_bytes,
            probes: self.probes,
            hits: self.hits,
            frozen: self.frozen,
            disabled: self.disabled,
        }
    }

    #[inline]
    pub const fn is_disabled(&self) -> bool {
        self.disabled
    }

    #[inline]
    pub const fn is_frozen(&self) -> bool {
        self.frozen
    }

    /// Resets the cache to its empty active state.
    pub fn reset(&mut self) {
        self.slots = (0..VAL_CACHE_INIT_CAP).map(|_| None).collect();
        self.n_entries = 0;
        self.mem_bytes = VAL_CACHE_INIT_CAP * 48;
        self.probes = 0;
        self.hits = 0;
        self.null_cached = None;
        self.frozen = false;
        self.disabled = false;
    }

    fn record_probe(&mut self, hit: bool) {
        self.probes = self.probes.saturating_add(1);
        if hit {
            self.hits = self.hits.saturating_add(1);
        }
        if self.probes >= VAL_CACHE_PROBE_THRESHOLD
            && u64::from(self.hits) * 10 < u64::from(self.probes)
        {
            self.disable();
        }
    }

    fn disable(&mut self) {
        self.disabled = true;
        self.frozen = true;
        self.slots = Vec::new();
        self.n_entries = 0;
        self.mem_bytes = 0;
        self.null_cached = None;
    }

    fn maybe_grow(&mut self) {
        if self.n_entries * 2 < self.slots.len() {
            return;
        }
        let next_cap = self.slots.len() * 2;
        if next_cap > VAL_CACHE_MAX_CAP {
            self.frozen = true;
            return;
        }
        let extra = (next_cap - self.slots.len()) * 48;
        if self.mem_bytes.saturating_add(extra) > VAL_CACHE_MAX_BYTES {
            self.frozen = true;
            return;
        }
        let old = core::mem::replace(&mut self.slots, (0..next_cap).map(|_| None).collect());
        let mask = next_cap - 1;
        for slot in old.into_iter().flatten() {
            let mut idx = (slot.hash as usize) & mask;
            while self.slots[idx].is_some() {
                idx = (idx + 1) & mask;
            }
            self.slots[idx] = Some(slot);
        }
        self.mem_bytes += extra;
    }

    /// Looks up or computes the memoized result for a SQL `NULL` input.
    pub fn get_or_insert_null<F, E>(&mut self, compute: F) -> Result<Option<V>, E>
    where
        V: Clone,
        F: FnOnce() -> Result<Option<V>, E>,
    {
        if self.disabled {
            return compute();
        }
        if let Some(cached) = self.null_cached.clone() {
            self.record_probe(true);
            return Ok(cached);
        }
        self.record_probe(false);
        let res = compute()?;
        if !self.disabled && !self.frozen {
            self.null_cached = Some(res.clone());
        }
        Ok(res)
    }

    fn probe_or_insert<E, FMatch, FMake, FComp>(
        &mut self,
        hash: u64,
        key_match: FMatch,
        make_key: FMake,
        extra_bytes: usize,
        compute: FComp,
    ) -> Result<Option<V>, E>
    where
        V: Clone,
        FMatch: Fn(&CacheKey) -> bool,
        FMake: FnOnce() -> CacheKey,
        FComp: FnOnce() -> Result<Option<V>, E>,
    {
        let mask = self.slots.len() - 1;
        let mut idx = (hash as usize) & mask;
        loop {
            match &self.slots[idx] {
                None => break,
                Some(s) if s.hash == hash && key_match(&s.key) => {
                    let out = s.val.clone();
                    self.record_probe(true);
                    return Ok(out);
                }
                Some(_) => {}
            }
            idx = (idx + 1) & mask;
        }
        self.record_probe(false);
        let res = compute()?;
        if !self.disabled && !self.frozen {
            self.insert_slot(hash, make_key(), res.clone(), extra_bytes);
        }
        Ok(res)
    }

    /// Looks up or computes the memoized result for an `i64` key.
    pub fn get_or_insert_i64<F, E>(
        &mut self,
        key: i64,
        val_bytes: usize,
        compute: F,
    ) -> Result<Option<V>, E>
    where
        V: Clone,
        F: FnOnce() -> Result<Option<V>, E>,
    {
        if self.disabled {
            return compute();
        }
        let hash = sift_fmix64(key as u64) | 1;
        self.probe_or_insert::<E, _, _, _>(
            hash,
            |k| matches!(k, CacheKey::Int(v) if *v == key),
            || CacheKey::Int(key),
            val_bytes,
            compute,
        )
    }

    /// Looks up or computes the memoized result for a byte-slice key (`len <= 256`).
    pub fn get_or_insert_bytes<F, E>(
        &mut self,
        key: &[u8],
        val_bytes: usize,
        compute: F,
    ) -> Result<Option<V>, E>
    where
        V: Clone,
        F: FnOnce() -> Result<Option<V>, E>,
    {
        if self.disabled || key.len() > VAL_CACHE_MAX_KEY_LEN {
            return compute();
        }
        let hash = hash_key_bytes(key) | 1;
        let entry_bytes = key.len().saturating_add(val_bytes);
        self.probe_or_insert::<E, _, _, _>(
            hash,
            |k| matches!(k, CacheKey::Bytes(b) if b.as_slice() == key),
            || CacheKey::Bytes(key.to_vec()),
            entry_bytes,
            compute,
        )
    }

    fn insert_slot(&mut self, hash: u64, key: CacheKey, val: Option<V>, extra_bytes: usize) {
        if self.n_entries >= VAL_CACHE_MAX_ENTRIES
            || self.mem_bytes.saturating_add(extra_bytes) > VAL_CACHE_MAX_BYTES
        {
            self.frozen = true;
            return;
        }
        self.maybe_grow();
        if self.frozen || self.slots.is_empty() {
            return;
        }
        let mask = self.slots.len() - 1;
        let mut idx = (hash as usize) & mask;
        while self.slots[idx].is_some() {
            idx = (idx + 1) & mask;
        }
        self.slots[idx] = Some(CacheSlot { hash, key, val });
        self.n_entries += 1;
        self.mem_bytes = self.mem_bytes.saturating_add(extra_bytes);
    }
}

#[inline]
fn hash_key_bytes(bytes: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64 ^ (bytes.len() as u64);
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    sift_fmix64(h)
}
