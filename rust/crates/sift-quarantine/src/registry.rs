//! Shared quarantine registry (`QuarShm`) with 1024-entry table + 64-entry overflow `spill[]`.
//!
//! Enforces the critical durability invariant from `src/core/quarantine/quarantine.c`:
//! **only `persisted && !unflaggable` entries may be evicted** when the primary table is full.
//! Any unpersisted quarantine that cannot find an evictable slot overflows into `spill[64]`
//! and bumps `overflowed` so an unpersisted quarantine is never silently forgotten.

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use sift_shm::{LEVEL_NONE, LEVEL_QUAR_SHM, LockToken, ShmLock};

use crate::types::{
    QUAR_ENTRIES, QUAR_HASH_SLOTS, QUAR_SPILL, QuarDiagnosticRow, QuarEntry, QuarKey,
    QuarRegistryStats, QuarSnapshot,
};

#[derive(Debug)]
#[allow(dead_code)]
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
