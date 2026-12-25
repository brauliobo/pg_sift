//! Shared quarantine registry (`QuarShm`) with 1024-entry table + 64-entry overflow `spill[]`.
//!
//! Enforces the critical durability invariant from `src/core/quarantine/quarantine.c`:
//! **only `persisted && !unflaggable` entries may be evicted** when the primary table is full.
//! Any unpersisted quarantine that cannot find an evictable slot overflows into `spill[64]`
//! and bumps `overflowed` so an unpersisted quarantine is never silently forgotten.

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};

use sift_shm::{LEVEL_NONE, LEVEL_QUAR_SHM, LockToken, Oid, ShmLock};

use crate::types::{
    QUAR_ASK_RETRY_US, QUAR_ENTRIES, QUAR_HASH_SLOTS, QUAR_SPILL, QuarDiagnosticRow, QuarEntry,
    QuarKey, QuarRegistryStats, QuarSnapshot, truncate_reason,
};

#[derive(Debug)]
struct QuarTableInner {
    max_entries: usize,
    /// Open-addressed hash index: `0` = empty, else `entry_idx + 1`.
    index: Vec<u16>,
    nused: usize,
    entries: Vec<QuarEntry>,
    spill: Vec<QuarKey>,
}

impl QuarTableInner {
    fn new(max_entries: usize) -> Self {
        let cap = max_entries.clamp(1, QUAR_ENTRIES);
        Self {
            max_entries: cap,
            index: vec![0; QUAR_HASH_SLOTS],
            nused: 0,
            entries: vec![QuarEntry::default(); cap],
            spill: Vec::with_capacity(QUAR_SPILL),
        }
    }

    #[inline]
    fn next_slot(p: usize) -> usize {
        (p + 1) & (QUAR_HASH_SLOTS - 1)
    }

    fn probe(&self, key: QuarKey) -> usize {
        let mut p = key.hash_slot();
        while self.index[p] != 0 {
            let idx = (self.index[p] - 1) as usize;
            if self.entries[idx].matches_key(key) {
                break;
            }
            p = Self::next_slot(p);
        }
        p
    }

    fn find_idx(&self, key: QuarKey) -> Option<usize> {
        let slot = self.index[self.probe(key)];
        if slot == 0 {
            return None;
        }
        let idx = (slot - 1) as usize;
        if idx < self.nused && self.entries[idx].matches_key(key) {
            Some(idx)
        } else {
            None
        }
    }

    fn unindex(&mut self, key: QuarKey) {
        let mut hole = self.probe(key);
        if self.index[hole] == 0 {
            return;
        }
        let mask = QUAR_HASH_SLOTS - 1;
        let mut p = Self::next_slot(hole);
        while self.index[p] != 0 {
            let idx = (self.index[p] - 1) as usize;
            let home = self.entries[idx].file.hash_slot();
            if (hole.wrapping_sub(home) & mask) < (p.wrapping_sub(home) & mask) {
                self.index[hole] = self.index[p];
                hole = p;
            }
            p = Self::next_slot(p);
        }
        self.index[hole] = 0;
    }

    /// Find existing slot for `key`, allocate a free slot, or evict the oldest
    /// `persisted && !unflaggable` entry. Returns `None` if every slot is unpersisted
    /// or unflaggable (caller must spill!).
    fn acquire_slot(&mut self, key: QuarKey) -> Option<usize> {
        if let Some(idx) = self.find_idx(key) {
            return Some(idx);
        }
        // Check for a previously reaped unused slot within `0..nused` first.
        let mut free_idx = (0..self.nused).find(|&i| !self.entries[i].used);
        if free_idx.is_none() && self.nused < self.max_entries {
            free_idx = Some(self.nused);
            self.nused += 1;
        }
        let idx = if let Some(f) = free_idx {
            f
        } else {
            // Find oldest evictable (`persisted && !unflaggable`) slot.
            let mut victim: Option<usize> = None;
            let mut oldest_ts = i64::MAX;
            for i in 0..self.nused {
                let e = &self.entries[i];
                if e.is_evictable() && (victim.is_none() || e.detected_at < oldest_ts) {
                    oldest_ts = e.detected_at;
                    victim = Some(i);
                }
            }
            let v = victim?;
            let old_key = self.entries[v].file;
            self.unindex(old_key);
            v
        };
        let p = self.probe(key);
        self.index[p] = (idx + 1) as u16;
        Some(idx)
    }

    fn spill_has(&self, key: QuarKey) -> bool {
        self.spill.contains(&key)
    }

    fn spill_add(&mut self, key: QuarKey) -> bool {
        if self.spill.contains(&key) || self.spill.len() >= QUAR_SPILL {
            return false;
        }
        self.spill.push(key);
        true
    }

    fn spill_del(&mut self, key: QuarKey) -> bool {
        if let Some(pos) = self.spill.iter().position(|&k| k == key) {
            self.spill.swap_remove(pos);
            true
        } else {
            false
        }
    }
}

/// Merge `src` into target `dst` matching C's `take(e, src, recovery, &changed)`.
/// Returns `(confirmed_now, active_changed, active_delta)`.
pub(crate) fn merge_entry(
    dst: &mut QuarEntry,
    src: &mut QuarEntry,
    in_recovery: bool,
) -> (bool, bool, i32) {
    let was_active = dst.is_active();
    let replaced = !dst.matches_key(src.file);

    if replaced {
        *dst = src.clone();
        dst.confirmed = false;
        dst.detections = 0;
        dst.skipped_writes = 0;
        dst.skipped_vacuums = 0;
        dst.refused_scans = 0;
    } else if ((dst.sqlerrcode == 0 && dst.reason.is_empty())
        || (!dst.confirmed && (src.confirmed || !in_recovery)))
        && (src.sqlerrcode != 0 || !src.reason.is_empty())
    {
        dst.sqlerrcode = src.sqlerrcode;
        dst.reason = truncate_reason(&src.reason);
    }

    dst.used = true;
    dst.detections = dst.detections.saturating_add(src.detections);
    dst.skipped_writes = dst.skipped_writes.saturating_add(src.skipped_writes);
    dst.skipped_vacuums = dst.skipped_vacuums.saturating_add(src.skipped_vacuums);
    dst.refused_scans = dst.refused_scans.saturating_add(src.refused_scans);
    dst.persisted |= src.persisted;
    dst.unflaggable |= src.unflaggable;
    // During hot-standby recovery, a single unconfirmed read does not confirm quarantine
    // unless already flagged (`src.confirmed` or `src.persisted`).
    dst.confirmed |= src.confirmed || src.persisted || (src.detections > 0 && !in_recovery);

    src.detections = 0;
    src.skipped_writes = 0;
    src.skipped_vacuums = 0;
    src.refused_scans = 0;

    let now_active = dst.is_active();
    let changed = if replaced {
        was_active || now_active
    } else {
        was_active != now_active
    };
    let delta = i32::from(now_active) - i32::from(was_active);
    (now_active, changed, delta)
}

/// Shared-memory quarantine registry protected by `ShmLock<_, LEVEL_QUAR_SHM>`.
#[derive(Debug)]
pub struct QuarRegistry {
    inner: ShmLock<QuarTableInner, LEVEL_QUAR_SHM>,
    /// Number of active confirmed entries (+ spilled entries): `0` enables the zero-cost fast path.
    active_count: AtomicU32,
    /// Number of refused evictions when every table slot was unpersisted or unflaggable.
    overflowed: AtomicU32,
    /// Monotonic generation bumped whenever the active set changes.
    generation: AtomicU64,
    /// Current number of keys stored in `spill[]`.
    nspill: AtomicU32,
}

impl QuarRegistry {
    /// Construct a `QuarRegistry` with the standard 1024-entry table + 64-entry spill set.
    pub fn new() -> Self {
        Self::with_entry_limit(QUAR_ENTRIES)
    }

    /// Construct a `QuarRegistry` with a custom primary entry limit (`1..=QUAR_ENTRIES`),
    /// useful for deterministic overflow-to-spill tests.
    pub fn with_entry_limit(max_entries: usize) -> Self {
        Self {
            inner: ShmLock::new(QuarTableInner::new(max_entries), 0),
            active_count: AtomicU32::new(0),
            overflowed: AtomicU32::new(0),
            generation: AtomicU64::new(1),
            nspill: AtomicU32::new(0),
        }
    }

    /// Zero-cost relaxed atomic check: `0` means zero indexes are quarantined cluster-wide.
    #[inline]
    pub fn active_count(&self) -> u32 {
        self.active_count.load(Ordering::Relaxed)
    }

    /// Monotonic generation counter for backend cache validation.
    #[inline]
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// Number of refused evictions that spilled because all slots were unpersisted/unflaggable.
    #[inline]
    pub fn overflowed(&self) -> u32 {
        self.overflowed.load(Ordering::Acquire)
    }

    /// Number of keys currently residing in the overflow `spill[]` set.
    #[inline]
    pub fn spill_count(&self) -> u32 {
        self.nspill.load(Ordering::Acquire)
    }

    fn apply_active_change(&self, delta: i32) {
        if delta > 0 {
            self.active_count.fetch_add(delta as u32, Ordering::AcqRel);
        } else if delta < 0 {
            sift_shm::atomic_sub_sat_u32(&self.active_count, delta.unsigned_abs());
        }
        fence(Ordering::Release);
        self.generation.fetch_add(1, Ordering::Release);
    }

    /// Publish pending local entries into the shared table (mirroring `sift_quar_publish`).
    ///
    /// Returns `true` if any entries could not be absorbed and remain unpublished.
    pub fn publish_entries(
        &self,
        local: &mut [QuarEntry],
        in_recovery: bool,
        tok: &mut LockToken<LEVEL_NONE>,
    ) -> bool {
        let (mut guard, _) = self.inner.write(tok);
        let mut delta: i32 = 0;
        let mut changed = false;
        let mut any_unpub = false;

        for src in local.iter_mut() {
            if !src.has_pending_counts() {
                continue;
            }
            let mut copy = src.clone();
            let Some(idx) = guard.acquire_slot(copy.file) else {
                self.overflowed.fetch_add(1, Ordering::AcqRel);
                if (copy.confirmed || !in_recovery) && guard.spill_add(copy.file) {
                    self.nspill
                        .store(guard.spill.len() as u32, Ordering::Release);
                    delta += 1;
                    changed = true;
                }
                any_unpub = true;
                continue;
            };
            let (_, entry_changed, entry_delta) =
                merge_entry(&mut guard.entries[idx], &mut copy, in_recovery);
            // If this key was previously spilled, promote it out of spill now that it has a slot.
            if guard.spill_del(copy.file) {
                self.nspill
                    .store(guard.spill.len() as u32, Ordering::Release);
                delta -= 1;
                changed = true;
            }
            delta += entry_delta;
            changed |= entry_changed;

            // Zero out handed-over counts in the caller's local slot.
            src.detections = 0;
            src.skipped_writes = 0;
            src.skipped_vacuums = 0;
            src.refused_scans = 0;
            src.confirmed |= guard.entries[idx].confirmed;
            src.persisted |= guard.entries[idx].persisted;
        }

        if changed {
            self.apply_active_change(delta);
        }
        any_unpub
    }

    /// Directly record a confirmed quarantine (e.g., crash-loop escalation or metapage discovery).
    pub fn record_confirmed(
        &self,
        key: QuarKey,
        index_oid: Oid,
        sqlerrcode: i32,
        reason: &str,
        now_us: i64,
        persisted: bool,
        tok: &mut LockToken<LEVEL_NONE>,
    ) -> bool {
        let mut entry = QuarEntry {
            used: true,
            confirmed: true,
            persisted,
            unflaggable: false,
            file: key,
            index_oid,
            detected_at: now_us,
            asked_at: 0,
            sqlerrcode,
            reason: truncate_reason(reason),
            detections: 1,
            skipped_writes: 0,
            skipped_vacuums: 0,
            refused_scans: 0,
        };
        let mut slice = [entry];
        let overflowed = self.publish_entries(&mut slice, false, tok);
        entry = slice[0].clone();
        !overflowed && entry.confirmed
    }

    /// Escalate a repeated maintenance crash loop into quarantine (`sift_quarantine_for_crash`).
    pub fn record_crash_quarantine(
        &self,
        key: QuarKey,
        index_oid: Oid,
        reason: &str,
        now_us: i64,
        tok: &mut LockToken<LEVEL_NONE>,
    ) -> bool {
        self.record_confirmed(key, index_oid, 0, reason, now_us, false, tok)
    }

    /// Mark an entry as persisted on disk (after WAL-logging `SIFT_META_QUARANTINED` on Block 0).
    pub fn mark_persisted(&self, key: QuarKey, tok: &mut LockToken<LEVEL_NONE>) -> bool {
        let (mut guard, _) = self.inner.write(tok);
        let Some(idx) = guard.find_idx(key) else {
            return false;
        };
        guard.entries[idx].persisted = true;
        true
    }

    /// Mark an entry as unflaggable (Block 0 damaged/unwritable): never evict from `QuarShm`.
    pub fn mark_unflaggable(&self, key: QuarKey, tok: &mut LockToken<LEVEL_NONE>) -> bool {
        let (mut guard, _) = self.inner.write(tok);
        let Some(idx) = guard.find_idx(key) else {
            return false;
        };
        guard.entries[idx].unflaggable = true;
        true
    }

    /// Whether `key` still needs a `SIFT_MK_QUARANTINE_MARK` worker to flag Block 0.
    pub fn needs_mark(
        &self,
        key: QuarKey,
        meta_flagged: bool,
        tok: &LockToken<LEVEL_NONE>,
    ) -> bool {
        if meta_flagged || self.active_count() == 0 {
            return false;
        }
        let (guard, _) = self.inner.read(tok);
        if let Some(idx) = guard.find_idx(key) {
            let e = &guard.entries[idx];
            return e.is_active() && !e.persisted && !e.unflaggable;
        }
        guard.spill_has(key)
    }

    /// Rate-limit worker ask requests for `key` to once every `QUAR_ASK_RETRY_US` (10s).
    /// Returns `true` if caller should enqueue `SIFT_MK_QUARANTINE_MARK` now.
    pub fn should_ask_mark(
        &self,
        key: QuarKey,
        now_us: i64,
        tok: &mut LockToken<LEVEL_NONE>,
    ) -> bool {
        let (mut guard, _) = self.inner.write(tok);
        if let Some(idx) = guard.find_idx(key) {
            let e = &mut guard.entries[idx];
            if !e.is_active() || e.persisted || e.unflaggable {
                return false;
            }
            if e.asked_at != 0 && now_us.saturating_sub(e.asked_at) < QUAR_ASK_RETRY_US {
                return false;
            }
            e.asked_at = now_us;
            return true;
        }
        guard.spill_has(key)
    }

    /// Reap entries for indexes that were dropped or reindexed (new `RelFileNumber`).
    pub fn reap(&self, gone: &[(QuarKey, Oid)], tok: &mut LockToken<LEVEL_NONE>) -> usize {
        if gone.is_empty() {
            return 0;
        }
        let (mut guard, _) = self.inner.write(tok);
        let mut delta: i32 = 0;
        let mut reaped = 0usize;

        for &(key, oid) in gone {
            if guard.spill_del(key) {
                self.nspill
                    .store(guard.spill.len() as u32, Ordering::Release);
                delta -= 1;
                reaped += 1;
            }
            if let Some(idx) = guard.find_idx(key)
                && (oid == 0 || guard.entries[idx].index_oid == oid)
            {
                if guard.entries[idx].confirmed {
                    delta -= 1;
                }
                guard.unindex(key);
                guard.entries[idx] = QuarEntry::default();
                reaped += 1;
            }
        }
        if reaped > 0 {
            self.apply_active_change(delta);
        }
        reaped
    }

    /// True if `key` is currently active in `QuarShm` or `spill[]`.
    pub fn is_active(&self, key: QuarKey, tok: &LockToken<LEVEL_NONE>) -> bool {
        if self.active_count() == 0 {
            return false;
        }
        let (guard, _) = self.inner.read(tok);
        if let Some(idx) = guard.find_idx(key) {
            return guard.entries[idx].is_active();
        }
        guard.spill_has(key)
    }

    /// True if `key` currently resides in the overflow `spill[]` array.
    pub fn is_spilled(&self, key: QuarKey, tok: &LockToken<LEVEL_NONE>) -> bool {
        if self.spill_count() == 0 {
            return false;
        }
        let (guard, _) = self.inner.read(tok);
        guard.spill_has(key)
    }

    /// Return the first recorded corruption reason for `key`, if present in `QuarShm`.
    pub fn reason_for(&self, key: QuarKey, tok: &LockToken<LEVEL_NONE>) -> Option<String> {
        if self.active_count() == 0 {
            return None;
        }
        let (guard, _) = self.inner.read(tok);
        let idx = guard.find_idx(key)?;
        let e = &guard.entries[idx];
        if e.reason.is_empty() {
            None
        } else {
            Some(e.reason.clone())
        }
    }

    /// Collect all currently active `QuarKey`s (table + spill) along with the observed `gen`.
    pub fn active_keys(&self, tok: &LockToken<LEVEL_NONE>) -> (u64, Vec<QuarKey>) {
        let (guard, _) = self.inner.read(tok);
        let generation = self.generation();
        let mut keys = Vec::new();
        for i in 0..guard.nused {
            if guard.entries[i].is_active() {
                keys.push(guard.entries[i].file);
            }
        }
        for &k in &guard.spill {
            if !keys.contains(&k) {
                keys.push(k);
            }
        }
        (generation, keys)
    }

    /// Produce a complete diagnostic view snapshot (for `sift.quarantine`).
    pub fn snapshot(&self, tok: &LockToken<LEVEL_NONE>) -> QuarSnapshot {
        let (guard, _) = self.inner.read(tok);
        let mut rows = Vec::new();
        let mut used_slots = 0usize;
        for i in 0..guard.nused {
            let e = &guard.entries[i];
            if !e.used {
                continue;
            }
            used_slots += 1;
            rows.push(QuarDiagnosticRow {
                file: e.file,
                index_oid: e.index_oid,
                confirmed: e.confirmed,
                persisted: e.persisted,
                unflaggable: e.unflaggable,
                spilled: false,
                detected_at: e.detected_at,
                sqlerrcode: e.sqlerrcode,
                reason: e.reason.clone(),
                detections: e.detections,
                skipped_writes: e.skipped_writes,
                skipped_vacuums: e.skipped_vacuums,
                refused_scans: e.refused_scans,
            });
        }
        for &k in &guard.spill {
            rows.push(QuarDiagnosticRow {
                file: k,
                index_oid: 0,
                confirmed: true,
                persisted: false,
                unflaggable: false,
                spilled: true,
                detected_at: 0,
                sqlerrcode: 0,
                reason: String::new(),
                detections: 0,
                skipped_writes: 0,
                skipped_vacuums: 0,
                refused_scans: 0,
            });
        }
        QuarSnapshot {
            stats: QuarRegistryStats {
                active_count: self.active_count(),
                used_slots,
                spill_count: self.spill_count(),
                overflowed: self.overflowed(),
                generation: self.generation(),
            },
            rows,
        }
    }
}

impl Default for QuarRegistry {
    fn default() -> Self {
        Self::new()
    }
}
