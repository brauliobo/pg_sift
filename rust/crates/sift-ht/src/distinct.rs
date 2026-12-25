//! Exact & tiered distinct sets, 64-arm fused distinct, dictionary seen bitset, and generic key interner.
//!
//! Mirrors `src/agg/distinct/*`, `src/agg/dictseen.*`, and `src/agg/ht/generic.*`:
//! - [`DistinctSet`] & [`DistinctKey`]: exact arbitrary-width multi-level recursive spillable distinct set.
//! - [`TieredSet`]: 4-tier adaptive `u64` distinct set (inline array -> open-addressed hash ->
//!   sorted/compressed delta runs -> spillable multi-level exact set).
//! - [`FusedDistinct`] & [`DistinctU64`]: 64-arm bitmask-fused `COUNT(DISTINCT) FILTER (...)`.
//! - [`DictSeen`] & [`DictSrc`]: per-part dictionary bitset deduplication with string arena spillover.
//! - [`GenericInterner`] & [`KeyOps`]: arbitrary byte/string/custom key to dense `u32` code interner.

use sift_abi::bytes::u32_at;
pub mod dictseen;
pub mod fused;
pub mod fused_ops;
pub mod genkey;
pub mod interner;
pub mod tiered;

pub use dictseen::{DICTSEEN_MAX_BYTES, DICTSEEN_MAX_CODES, DictSeen, DictSrc};
pub use fused::{DistinctU64, FUSED_MAX_ARMS, FusedDistinct};
pub use interner::{BytesKeyOps, CanonF64KeyOps, GenericInterner, KeyOps};
pub use tiered::{DistinctTier, TieredConfig, TieredSet};

use core::mem::size_of;

use sift_host::{Host, SiftError, check_interrupts};

use crate::hash::{canon_f64_bits, hash_bytes, remix_level};
use crate::spill::{MemSpillStore, SpillFile, SpillStore};

/// Maximum recursive hash-partitioning depth for `DistinctSet` (mirrors `SIFT_DISTINCT_MAX_LEVEL`).
pub const DISTINCT_MAX_LEVEL: u32 = 6;

const DIST_MIN_CAP: usize = 64;
const DIST_MIN_BUDGET: usize = 8 * 1024;
const DIST_NO_PART: usize = usize::MAX;
const DIST_SPILL_PARTS_MAX: usize = 64;
const DIST_SPILL_PARTS_MIN: usize = 8;
const DIST_REC_HDR: usize = 8; // slot: u32 + len: u32

/// Canonical key encoder for single- or multi-column `COUNT(DISTINCT ...)` values.
///
/// Matches `src/agg/distinct/key.c`:
/// - `NULL` -> tag `0`
/// - Fixed scalars (`i64`/`u64`/`i32`/`bool`/`f64`/`uuid`) -> tag `1` + canonical bytes
///   (`-0.0 == +0.0`, every `NaN == NaN`)
/// - Variable-length bytes / canonical numeric -> tag `2` + `len: u32 LE` + payload
/// - Explicit numeric `NaN` -> tag `3`
#[derive(Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct DistinctKey {
    buf: Vec<u8>,
}

impl DistinctKey {
    #[inline]
    pub fn new() -> Self {
        Self { buf: Vec::new() }
    }

    #[inline]
    pub fn clear(&mut self) {
        self.buf.clear();
    }

    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        &self.buf
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    #[inline]
    pub fn push_null(&mut self) {
        self.buf.push(0);
    }

    #[inline]
    pub fn push_nan(&mut self) {
        self.buf.push(3);
    }

    #[inline]
    pub fn push_i64(&mut self, v: i64) {
        self.buf.push(1);
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    #[inline]
    pub fn push_u64(&mut self, v: u64) {
        self.buf.push(1);
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    /// Encodes `f64` canonically (`-0.0 == +0.0`, all `NaN`s equal).
    #[inline]
    pub fn push_f64(&mut self, v: f64) {
        self.push_u64(canon_f64_bits(v));
    }

    #[inline]
    pub fn push_bytes(&mut self, bytes: &[u8]) {
        let len = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
        self.buf.push(2);
        self.buf.extend_from_slice(&len.to_le_bytes());
        self.buf.extend_from_slice(bytes);
    }

    /// Encodes a scaled decimal `(mantissa, scale)` canonically so `1.0 == 1.00` and `0.00 == 0`.
    pub fn push_decimal(&mut self, mut mantissa: i128, mut scale: i16) {
        if mantissa == 0 {
            self.push_i64(0);
            self.push_i64(0);
            return;
        }
        while scale > 0 && mantissa % 10 == 0 {
            mantissa /= 10;
            scale -= 1;
        }
        self.buf.push(2);
        self.buf.extend_from_slice(&18u32.to_le_bytes());
        self.buf.extend_from_slice(&mantissa.to_le_bytes());
        self.buf.extend_from_slice(&scale.to_le_bytes());
    }
}

/// Statistics collected by `DistinctSet`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct DistinctStats {
    pub adds: u64,
    pub spilled_records: u64,
    pub spilled_bytes: u64,
    pub passes: u32,
    pub max_level: u32,
    pub peak_bytes: usize,
}

#[derive(Copy, Clone, Debug, Default)]
struct DistEntry {
    hash: u64,
    off: u32,
    len: u32,
    slot: u32,
    occupied: bool,
}

#[derive(Debug)]
struct DistinctCore<F: SpillFile> {
    level: u32,
    budget: usize,
    tab: Vec<DistEntry>,
    nent: usize,
    arena: Vec<u8>,
    counts: Vec<u64>,
    spill_files: Vec<Option<F>>,
    spill_nparts: usize,
    resident_part: usize,
    finished: bool,
    stats: DistinctStats,
}

impl<F: SpillFile> DistinctCore<F> {
    fn new(level: u32, budget_bytes: usize) -> Self {
        Self {
            level,
            budget: budget_bytes.max(DIST_MIN_BUDGET),
            tab: Vec::new(),
            nent: 0,
            arena: Vec::new(),
            counts: Vec::new(),
            spill_files: Vec::new(),
            spill_nparts: 0,
            resident_part: DIST_NO_PART,
            finished: false,
            stats: DistinctStats {
                max_level: level,
                ..DistinctStats::default()
            },
        }
    }

    #[inline]
    fn memory_bytes(&self) -> usize {
        let tab_bytes = self.tab.len().saturating_mul(size_of::<DistEntry>());
        let arena_bytes = self.arena.len();
        let count_bytes = self.counts.len().saturating_mul(size_of::<u64>());
        let spill_bytes = self.spill_nparts.saturating_mul(256);
        tab_bytes
            .saturating_add(arena_bytes)
            .saturating_add(count_bytes)
            .saturating_add(spill_bytes)
    }

    #[inline]
    fn hash_key(&self, slot: u32, key: &[u8]) -> u64 {
        let h = hash_bytes(key)
            ^ (u64::from(slot)
                .wrapping_add(1)
                .wrapping_mul(0x9E37_79B9_7F4A_7C15));
        if self.level == 0 {
            let mixed = h.wrapping_mul(0xD6E8_FEB8_6659_FD93);
            mixed ^ (mixed >> 32)
        } else {
            remix_level(h, self.level)
        }
    }

    #[inline]
    fn part_of(&self, hash: u64) -> usize {
        debug_assert!(self.spill_nparts.is_power_of_two());
        let shifted = hash >> (64 - self.spill_nparts.trailing_zeros());
        (shifted as usize) & (self.spill_nparts - 1)
    }

    fn note_peak(&mut self) {
        let cur = self.memory_bytes();
        if cur > self.stats.peak_bytes {
            self.stats.peak_bytes = cur;
        }
    }

    fn ensure_slot_count(&mut self, slot: u32) {
        let idx = slot as usize;
        if idx >= self.counts.len() {
            let new_len = (idx + 1).max(self.counts.len().saturating_mul(2)).max(16);
            self.counts.resize(new_len, 0);
        }
    }

    fn tab_resize(&mut self, new_cap: usize) {
        let mut next = vec![DistEntry::default(); new_cap];
        let mask = new_cap - 1;
        for e in &self.tab {
            if !e.occupied {
                continue;
            }
            let mut pos = (e.hash as usize) & mask;
            while next[pos].occupied {
                pos = (pos + 1) & mask;
            }
            next[pos] = *e;
        }
        self.tab = next;
    }

    fn write_spill_record<S: SpillStore<File = F>>(
        &mut self,
        store: &mut S,
        part: usize,
        slot: u32,
        key: &[u8],
    ) -> Result<(), SiftError> {
        if self.spill_files[part].is_none() {
            self.spill_files[part] = Some(store.create_temp()?);
        }
        let len_u32 = u32::try_from(key.len()).map_err(|_| {
            SiftError::limit("distinct key exceeds u32 length", "Reduce key width.")
        })?;
        let mut hdr = [0u8; DIST_REC_HDR];
        hdr[..4].copy_from_slice(&slot.to_le_bytes());
        hdr[4..8].copy_from_slice(&len_u32.to_le_bytes());
        if let Some(f) = self.spill_files[part].as_mut() {
            f.write_all(&hdr)?;
            f.write_all(key)?;
        }
        self.stats.spilled_records = self.stats.spilled_records.saturating_add(1);
        self.stats.spilled_bytes = self
            .stats
            .spilled_bytes
            .saturating_add((DIST_REC_HDR + key.len()) as u64);
        Ok(())
    }

    fn begin_spill<S: SpillStore<File = F>>(&mut self, store: &mut S) -> Result<(), SiftError> {
        let raw_parts = (self.budget / 1024).clamp(DIST_SPILL_PARTS_MIN, DIST_SPILL_PARTS_MAX);
        let nparts = 1usize << (usize::BITS - 1 - raw_parts.leading_zeros());
        self.spill_nparts = nparts;
        self.spill_files = (0..nparts).map(|_| None).collect();
        self.resident_part = 0;

        let old_tab = core::mem::take(&mut self.tab);
        let old_arena = core::mem::take(&mut self.arena);
        self.nent = 0;
        self.counts.fill(0);

        let mut kept: Vec<(u64, u32, usize, usize)> = Vec::new();
        for e in &old_tab {
            if !e.occupied {
                continue;
            }
            let start = e.off as usize;
            let end = start + e.len as usize;
            let key = &old_arena[start..end];
            let p = self.part_of(e.hash);
            if p == self.resident_part {
                kept.push((e.hash, e.slot, start, end));
            } else {
                self.write_spill_record(store, p, e.slot, key)?;
            }
        }
        if !kept.is_empty() {
            let cap = (kept.len().saturating_mul(2))
                .next_power_of_two()
                .max(DIST_MIN_CAP);
            self.tab = vec![DistEntry::default(); cap];
            for (h, slot, start, end) in kept {
                let key = &old_arena[start..end];
                self.insert_resident_unchecked(h, slot, key)?;
            }
        }
        self.note_peak();
        Ok(())
    }

    fn evict_resident_partition<S: SpillStore<File = F>>(
        &mut self,
        store: &mut S,
    ) -> Result<(), SiftError> {
        let part = self.resident_part;
        if part == DIST_NO_PART {
            return Ok(());
        }
        let old_tab = core::mem::take(&mut self.tab);
        let old_arena = core::mem::take(&mut self.arena);
        self.nent = 0;
        self.counts.fill(0);
        self.resident_part = DIST_NO_PART;

        for e in &old_tab {
            if !e.occupied {
                continue;
            }
            let start = e.off as usize;
            let end = start + e.len as usize;
            self.write_spill_record(store, part, e.slot, &old_arena[start..end])?;
        }
        Ok(())
    }

    fn insert_resident_unchecked(
        &mut self,
        hash: u64,
        slot: u32,
        key: &[u8],
    ) -> Result<bool, SiftError> {
        if self.tab.is_empty() {
            self.tab = vec![DistEntry::default(); DIST_MIN_CAP];
        } else if (self.nent + 1) * 10 > self.tab.len() * 7 {
            let new_cap = self.tab.len().saturating_mul(2);
            self.tab_resize(new_cap);
        }
        let mask = self.tab.len() - 1;
        let mut pos = (hash as usize) & mask;
        while self.tab[pos].occupied {
            let e = self.tab[pos];
            if e.hash == hash && e.slot == slot && e.len as usize == key.len() {
                let start = e.off as usize;
                if &self.arena[start..start + key.len()] == key {
                    return Ok(false);
                }
            }
            pos = (pos + 1) & mask;
        }
        let off = u32::try_from(self.arena.len()).map_err(|_| {
            SiftError::limit("distinct arena exceeds 4 GiB", "Reduce budget or spill.")
        })?;
        let len = u32::try_from(key.len()).map_err(|_| {
            SiftError::limit("distinct key exceeds u32 length", "Reduce key length.")
        })?;
        self.arena.extend_from_slice(key);
        self.tab[pos] = DistEntry {
            hash,
            off,
            len,
            slot,
            occupied: true,
        };
        self.nent += 1;
        self.ensure_slot_count(slot);
        self.counts[slot as usize] = self.counts[slot as usize].saturating_add(1);
        Ok(true)
    }

    fn add<H: Host, S: SpillStore<File = F>>(
        &mut self,
        host: &H,
        store: &mut S,
        slot: u32,
        key: &[u8],
    ) -> Result<(), SiftError> {
        debug_assert!(!self.finished, "cannot add to a finished DistinctSet");
        self.stats.adds = self.stats.adds.saturating_add(1);
        if (self.stats.adds & 255) == 0 {
            check_interrupts(host)?;
        }
        let h = self.hash_key(slot, key);
        if self.spill_nparts > 0 {
            let p = self.part_of(h);
            if p != self.resident_part {
                return self.write_spill_record(store, p, slot, key);
            }
        }

        if !self.tab.is_empty() {
            let mask = self.tab.len() - 1;
            let mut pos = (h as usize) & mask;
            while self.tab[pos].occupied {
                let e = self.tab[pos];
                if e.hash == h && e.slot == slot && e.len as usize == key.len() {
                    let start = e.off as usize;
                    if &self.arena[start..start + key.len()] == key {
                        return Ok(());
                    }
                }
                pos = (pos + 1) & mask;
            }
        }

        let need_grow = self.tab.is_empty() || (self.nent + 1) * 10 > self.tab.len() * 7;
        let extra_tab = if need_grow {
            let next_cap = if self.tab.is_empty() {
                DIST_MIN_CAP
            } else {
                self.tab.len().saturating_mul(2)
            };
            next_cap
                .saturating_sub(self.tab.len())
                .saturating_mul(size_of::<DistEntry>())
        } else {
            0
        };
        let projected = self
            .memory_bytes()
            .saturating_add(extra_tab)
            .saturating_add(key.len());

        if projected > self.budget && self.level < DISTINCT_MAX_LEVEL {
            if self.spill_nparts == 0 {
                self.begin_spill(store)?;
                let p = self.part_of(h);
                if p != self.resident_part {
                    return self.write_spill_record(store, p, slot, key);
                }
            } else if self.resident_part != DIST_NO_PART {
                let p = self.part_of(h);
                self.evict_resident_partition(store)?;
                return self.write_spill_record(store, p, slot, key);
            }
        }

        self.insert_resident_unchecked(h, slot, key)?;
        self.note_peak();
        Ok(())
    }

    fn finish<H: Host, S: SpillStore<File = F>, V: FnMut(u32, &[u8])>(
        &mut self,
        host: &H,
        store: &mut S,
        visit: &mut V,
    ) -> Result<(), SiftError> {
        if self.finished {
            return Ok(());
        }
        check_interrupts(host)?;

        for e in &self.tab {
            if e.occupied {
                let start = e.off as usize;
                let end = start + e.len as usize;
                visit(e.slot, &self.arena[start..end]);
            }
        }
        self.tab = Vec::new();
        self.arena = Vec::new();
        self.nent = 0;

        let files = core::mem::take(&mut self.spill_files);
        self.spill_nparts = 0;

        let mut hdr = [0u8; DIST_REC_HDR];
        let mut key_buf = Vec::new();

        for maybe_file in files {
            let Some(mut file) = maybe_file else {
                continue;
            };
            check_interrupts(host)?;
            self.stats.passes = self.stats.passes.saturating_add(1);
            file.seek(0)?;

            let mut child = DistinctCore::<F>::new(self.level.saturating_add(1), self.budget);
            let mut seen = 0u32;
            while file.read_maybe_eof(&mut hdr)? == DIST_REC_HDR {
                seen += 1;
                if (seen & 63) == 0 {
                    check_interrupts(host)?;
                }
                let slot = u32_at(&hdr, 0);
                let klen = u32_at(&hdr, 4) as usize;
                key_buf.resize(klen, 0);
                if klen > 0 {
                    file.read_exact(&mut key_buf)?;
                }
                child.add(host, store, slot, &key_buf)?;
            }
            drop(file);

            child.finish(host, store, visit)?;
            for (slot_idx, &cnt) in child.counts.iter().enumerate() {
                if cnt > 0 {
                    self.ensure_slot_count(slot_idx as u32);
                    self.counts[slot_idx] = self.counts[slot_idx].saturating_add(cnt);
                }
            }
            self.stats.spilled_records = self
                .stats
                .spilled_records
                .saturating_add(child.stats.spilled_records);
            self.stats.spilled_bytes = self
                .stats
                .spilled_bytes
                .saturating_add(child.stats.spilled_bytes);
            self.stats.passes = self.stats.passes.saturating_add(child.stats.passes);
            self.stats.max_level = self.stats.max_level.max(child.stats.max_level);
            self.stats.peak_bytes = self.stats.peak_bytes.max(child.stats.peak_bytes);
        }

        self.finished = true;
        Ok(())
    }

    fn reset(&mut self) {
        self.tab.clear();
        self.nent = 0;
        self.arena.clear();
        self.counts.clear();
        self.spill_files.clear();
        self.spill_nparts = 0;
        self.resident_part = DIST_NO_PART;
        self.finished = false;
        self.stats = DistinctStats {
            max_level: self.level,
            ..DistinctStats::default()
        };
    }
}

/// Exact arbitrary-width multi-level recursive spillable distinct set.
#[derive(Debug)]
pub struct DistinctSet<S: SpillStore = MemSpillStore> {
    store: S,
    core: DistinctCore<S::File>,
}

impl DistinctSet<MemSpillStore> {
    /// Creates an exact `DistinctSet` backed by an in-memory `MemSpillStore`.
    pub fn new(budget_bytes: usize) -> Self {
        Self::with_store(MemSpillStore::new(), budget_bytes)
    }
}

impl<S: SpillStore> DistinctSet<S> {
    /// Creates an exact `DistinctSet` backed by `store` with memory cap `budget_bytes`.
    pub fn with_store(store: S, budget_bytes: usize) -> Self {
        Self {
            store,
            core: DistinctCore::new(0, budget_bytes),
        }
    }

    #[inline]
    pub const fn budget(&self) -> usize {
        self.core.budget
    }

    #[inline]
    pub fn set_budget(&mut self, budget_bytes: usize) {
        self.core.budget = budget_bytes.max(DIST_MIN_BUDGET);
    }

    #[inline]
    pub const fn stats(&self) -> DistinctStats {
        self.core.stats
    }

    #[inline]
    pub fn has_spilled(&self) -> bool {
        self.core.spill_nparts > 0 || self.core.stats.spilled_records > 0
    }

    #[inline]
    pub fn memory_bytes(&self) -> usize {
        self.core.memory_bytes()
    }

    #[inline]
    pub fn count(&self, slot: u32) -> u64 {
        self.core.counts.get(slot as usize).copied().unwrap_or(0)
    }

    #[inline]
    pub fn total_count(&self) -> u64 {
        self.core.counts.iter().copied().sum()
    }

    /// Offers `(slot, key)` into the distinct set, spilling to `BufFile`s if `budget` is exceeded.
    #[inline]
    pub fn add<H: Host>(&mut self, host: &H, slot: u32, key: &[u8]) -> Result<(), SiftError> {
        self.core.add(host, &mut self.store, slot, key)
    }

    /// Convenience helper offering a `u64` value in canonical little-endian bytes.
    #[inline]
    pub fn add_u64<H: Host>(&mut self, host: &H, slot: u32, v: u64) -> Result<(), SiftError> {
        self.add(host, slot, &v.to_le_bytes())
    }

    /// Convenience helper offering a `DistinctKey`.
    #[inline]
    pub fn add_key<H: Host>(
        &mut self,
        host: &H,
        slot: u32,
        key: &DistinctKey,
    ) -> Result<(), SiftError> {
        self.add(host, slot, key.as_bytes())
    }

    /// Resolves all spilled partitions (recursively up to `DISTINCT_MAX_LEVEL`) and finalizes counts.
    pub fn finish<H: Host>(&mut self, host: &H) -> Result<(), SiftError> {
        let mut noop = |_: u32, _: &[u8]| {};
        self.core.finish(host, &mut self.store, &mut noop)
    }

    /// Resolves all spilled partitions and invokes `visit(slot, key_bytes)` once per distinct key.
    pub fn finish_with_visitor<H: Host, V>(
        &mut self,
        host: &H,
        mut visit: V,
    ) -> Result<(), SiftError>
    where
        V: FnMut(u32, &[u8]),
    {
        self.core.finish(host, &mut self.store, &mut visit)
    }

    /// Resets the set to empty for reuse while keeping its store and budget.
    pub fn reset(&mut self) {
        self.core.reset();
    }
}
