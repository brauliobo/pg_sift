#![forbid(unsafe_code)]

//! Epoch-aware `KeystoreView`, decoded run dictionary (`RunDict`), LRU cache,
//! and word-hash lookup index (`src/col/keystore/view.c`, `src/col/keystore/int.h`).

use std::collections::{HashMap, VecDeque};

use sift_f1_store::dir_substrate::wire::SiftSegEntry;
use sift_host::SiftError;

/// Cache identity of one immutable `SIFT_SEG_VALRUN` run (`RunKey`).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct RunKey {
    pub epoch: u64,
    pub generation: u64,
    pub store_oid: u32,
    pub rel_file: u32,
}

/// Deterministic 64-bit journal member hash (`sift_member_hash_bytes`).
#[inline]
pub fn member_hash_bytes(s: &[u8]) -> u64 {
    let mut h: u64 = 0xCBF2_9CE4_8422_2325;
    for &b in s {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01B3);
    }
    h ^= h >> 33;
    h = h.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
    h ^= h >> 33;
    h = h.wrapping_mul(0xC4CE_B9FE_1A85_EC53);
    h ^ (h >> 33)
}

/// Decoded in-memory dictionary of one `SIFT_SEG_VALRUN` segment.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RunDict {
    /// Byte offsets into `bytes` (`len == n + 1`).
    pub offsets: Vec<u32>,
    pub bytes: Vec<u8>,
    /// Codes sorted in ascending byte order of their strings.
    pub sorted: Vec<u32>,
    /// Lazy open-addressed table mapping `member_hash_bytes(str)` -> `code + 1`.
    word_slots: Option<Vec<u32>>,
    word_mask_bits: u32,
}

impl RunDict {
    /// Builds a `RunDict` from raw strings, computing the byte-order permutation.
    pub fn from_slices(strings: &[&[u8]]) -> Self {
        let mut offsets = Vec::with_capacity(strings.len() + 1);
        let mut bytes = Vec::new();
        offsets.push(0);
        for s in strings {
            bytes.extend_from_slice(s);
            offsets.push(bytes.len() as u32);
        }
        Self::from_parts(offsets, bytes, None)
    }

    /// Builds a `RunDict` from pre-decoded `(offsets, bytes)` and optional stored permutation.
    pub fn from_parts(offsets: Vec<u32>, bytes: Vec<u8>, sorted: Option<Vec<u32>>) -> Self {
        let n = offsets.len().saturating_sub(1);
        let sorted = match sorted {
            Some(s) if s.len() == n => s,
            _ => {
                let mut order: Vec<u32> = (0..n as u32).collect();
                order.sort_by(|&a, &b| {
                    let sa = &bytes[offsets[a as usize] as usize..offsets[a as usize + 1] as usize];
                    let sb = &bytes[offsets[b as usize] as usize..offsets[b as usize + 1] as usize];
                    sa.cmp(sb)
                });
                order
            }
        };
        Self {
            offsets,
            bytes,
            sorted,
            word_slots: None,
            word_mask_bits: 0,
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.offsets.len().saturating_sub(1)
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    pub fn str_bytes(&self) -> usize {
        self.bytes.len()
    }

    #[inline]
    pub fn estimated_bytes(&self) -> usize {
        self.bytes.len() + (self.offsets.len() + self.sorted.len()) * 4
    }

    #[inline]
    pub fn get(&self, code: u32) -> Option<&[u8]> {
        let idx = code as usize;
        let lo = *self.offsets.get(idx)? as usize;
        let hi = *self.offsets.get(idx + 1)? as usize;
        self.bytes.get(lo..hi)
    }

    /// Binary-searches `needle` using the stored byte-order permutation (`sift_cdict_find_ordered`).
    pub fn find_ordered(&self, needle: &[u8]) -> Option<u32> {
        self.sorted
            .binary_search_by(|&code| self.get(code).unwrap_or(&[]).cmp(needle))
            .ok()
            .map(|pos| self.sorted[pos])
    }

    /// Ensures the open-addressed hash table for journal word lookup is built.
    pub fn ensure_word_table(&mut self, hash_bits: u32) -> (&[u32], usize) {
        if self.word_slots.is_none() || self.word_mask_bits != hash_bits {
            let cap = (self.len().saturating_mul(2)).max(2).next_power_of_two();
            let mask = cap - 1;
            let mut slots = vec![0u32; cap];
            for c in 0..self.len() as u32 {
                let word = mask_word(member_hash_bytes(self.get(c).unwrap_or(&[])), hash_bits);
                let mut slot = (word as usize) & mask;
                while slots[slot] != 0 {
                    slot = (slot + 1) & mask;
                }
                slots[slot] = c + 1;
            }
            self.word_slots = Some(slots);
            self.word_mask_bits = hash_bits;
        }
        let slots = self.word_slots.as_deref().unwrap_or(&[]);
        let mask = slots.len().saturating_sub(1);
        (slots, mask)
    }

    /// Finds all local codes in this run whose `member_hash_bytes` equals `word`.
    pub fn probe_word(&mut self, word: u64, hash_bits: u32, out: &mut Vec<u32>) {
        if self.is_empty() {
            return;
        }
        let _ = self.ensure_word_table(hash_bits);
        let Some(slots) = self.word_slots.as_deref() else {
            return;
        };
        let mask = slots.len() - 1;
        let mut slot = (word as usize) & mask;
        while slots[slot] != 0 {
            let code = slots[slot] - 1;
            let h = mask_word(member_hash_bytes(self.get(code).unwrap_or(&[])), hash_bits);
            if h == word {
                out.push(code);
            }
            slot = (slot + 1) & mask;
        }
    }
}

#[inline]
fn mask_word(h: u64, bits: u32) -> u64 {
    if bits == 0 || bits >= 64 {
        h
    } else {
        h & ((1u64 << bits) - 1)
    }
}

/// Epoch-aware cached view of a scope key store's `SIFT_SEG_VALRUN` runs (`KeyStoreView`).
#[derive(Debug)]
pub struct KeystoreView {
    pub epoch: u64,
    pub store_oid: u32,
    pub rel_file: u32,
    pub dir_version: u32,
    pub runs: Vec<SiftSegEntry>,
    pub total_codes: u64,
    pub max_cache_bytes: usize,
    cached_bytes: usize,
    cache: HashMap<RunKey, RunDict>,
    lru: VecDeque<RunKey>,
}

impl KeystoreView {
    pub const DEFAULT_CACHE_BYTES: usize = 32 << 20;

    pub fn new(store_oid: u32, rel_file: u32, epoch: u64) -> Self {
        Self::with_budget(store_oid, rel_file, epoch, Self::DEFAULT_CACHE_BYTES)
    }

    pub fn with_budget(store_oid: u32, rel_file: u32, epoch: u64, max_cache_bytes: usize) -> Self {
        Self {
            epoch,
            store_oid,
            rel_file,
            dir_version: 0,
            runs: Vec::new(),
            total_codes: 0,
            max_cache_bytes,
            cached_bytes: 0,
            cache: HashMap::new(),
            lru: VecDeque::new(),
        }
    }

    /// Replaces the tracked run directory snapshot (`refresh_runs`), validating code contiguity.
    pub fn set_runs(
        &mut self,
        dir_version: u32,
        mut runs: Vec<SiftSegEntry>,
    ) -> Result<(), SiftError> {
        runs.sort_by_key(|e| e.sum_dl);
        let mut expected_base = 0u64;
        for r in &runs {
            if r.sum_dl != expected_base {
                return Err(SiftError::CorruptOtherData {
                    msg: format!(
                        "scope key store epoch {}: runs are not contiguous in codes (expected base {}, found {})",
                        self.epoch, expected_base, r.sum_dl
                    ),
                    detail: String::new(),
                });
            }
            expected_base =
                expected_base
                    .checked_add(r.ndocs)
                    .ok_or_else(|| SiftError::CorruptOtherData {
                        msg: "scope key store code count overflow".to_owned(),
                        detail: String::new(),
                    })?;
        }
        self.dir_version = dir_version;
        self.total_codes = expected_base;
        self.runs = runs;
        Ok(())
    }

    /// Binary-searches the run holding `code` (`view_run_at`).
    pub fn run_at(&self, code: u64) -> Option<usize> {
        if code >= self.total_codes || self.runs.is_empty() {
            return None;
        }
        let mut lo = 0usize;
        let mut hi = self.runs.len() - 1;
        while lo < hi {
            let mid = (lo + hi).div_ceil(2);
            if self.runs[mid].sum_dl <= code {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        Some(lo)
    }

    #[inline]
    pub fn run_key(&self, generation: u64) -> RunKey {
        RunKey {
            epoch: self.epoch,
            generation,
            store_oid: self.store_oid,
            rel_file: self.rel_file,
        }
    }

    pub fn get_cached(&mut self, key: RunKey) -> Option<&mut RunDict> {
        if self.cache.contains_key(&key) {
            if let Some(pos) = self.lru.iter().position(|k| *k == key) {
                self.lru.remove(pos);
            }
            self.lru.push_back(key);
            return self.cache.get_mut(&key);
        }
        None
    }

    pub fn insert_cached(&mut self, key: RunKey, dict: RunDict) {
        let est = dict.estimated_bytes();
        if let Some(old) = self.cache.remove(&key) {
            self.cached_bytes = self.cached_bytes.saturating_sub(old.estimated_bytes());
            if let Some(pos) = self.lru.iter().position(|k| *k == key) {
                self.lru.remove(pos);
            }
        }
        while self.cached_bytes + est > self.max_cache_bytes && !self.lru.is_empty() {
            if let Some(evict_key) = self.lru.pop_front()
                && let Some(evicted) = self.cache.remove(&evict_key)
            {
                self.cached_bytes = self.cached_bytes.saturating_sub(evicted.estimated_bytes());
            }
        }
        self.cached_bytes += est;
        self.cache.insert(key, dict);
        self.lru.push_back(key);
    }

    pub fn cached_runs(&self) -> usize {
        self.cache.len()
    }

    pub fn clear_cache(&mut self) {
        self.cache.clear();
        self.lru.clear();
        self.cached_bytes = 0;
    }
}
