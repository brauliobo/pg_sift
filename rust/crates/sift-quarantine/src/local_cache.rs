//! Backend-local `QuarLocal[8]` buffer and `gen`-validated active-key snapshot cache.
//!
//! Provides the zero-cost steady-state fast path: when `active_count == 0 && !unpublished`,
//! `is_known_out` performs a single relaxed atomic load and touches no lock or hash table.

use std::collections::HashSet;

use sift_shm::{LEVEL_NONE, LockToken, Oid};

use crate::registry::{QuarRegistry, merge_entry};
use crate::types::{OnCorruption, QUAR_LOCAL, QuarEntry, QuarKey, QuarSkip, truncate_reason};

/// Per-backend quarantine local buffer (`QuarLocal[8]`) + generation-validated mirror
/// of [`QuarRegistry`]'s active set.
#[derive(Clone, Debug)]
pub struct QuarBackendCache {
    local: [QuarEntry; QUAR_LOCAL],
    unpublished: bool,
    damage_unseen: bool,
    last_damage_code: i32,
    cached_gen: u64,
    cached_active: HashSet<QuarKey>,
    refresh_count: u64,
}

impl QuarBackendCache {
    pub fn new() -> Self {
        Self {
            local: core::array::from_fn(|_| QuarEntry::default()),
            unpublished: false,
            damage_unseen: false,
            last_damage_code: 0,
            cached_gen: 0,
            cached_active: HashSet::new(),
            refresh_count: 0,
        }
    }

    /// Number of times this backend refreshed its local mirror from `QuarShm`.
    /// Useful for asserting zero lock acquisitions on the empty fast path and
    /// gen-cached steady state.
    #[inline]
    pub const fn refresh_count(&self) -> u64 {
        self.refresh_count
    }

    #[inline]
    pub const fn has_unpublished(&self) -> bool {
        self.unpublished
    }

    /// Find matching slot in `local[8]`, a free slot, oldest persisted, or oldest entry.
    fn local_slot_for(&mut self, key: QuarKey) -> usize {
        let mut free: Option<usize> = None;
        let mut oldest: usize = 0;
        let mut oldest_ts = i64::MAX;
        let mut oldest_persisted: Option<usize> = None;
        let mut oldest_persisted_ts = i64::MAX;

        for i in 0..QUAR_LOCAL {
            let e = &self.local[i];
            if e.matches_key(key) {
                return i;
            }
            if !e.used && free.is_none() {
                free = Some(i);
            }
            if e.used && e.detected_at < oldest_ts {
                oldest_ts = e.detected_at;
                oldest = i;
            }
            if e.is_evictable() && e.detected_at < oldest_persisted_ts {
                oldest_persisted_ts = e.detected_at;
                oldest_persisted = Some(i);
            }
        }
        free.or(oldest_persisted).unwrap_or(oldest)
    }

    /// Record corruption detected by this backend into `QuarLocal[8]`.
    ///
    /// Returns `true` if recorded (`OnCorruption::Quarantine`), `false` if suppressed
    /// (`OnCorruption::Error`).
    #[allow(clippy::too_many_arguments)]
    pub fn record_damage(
        &mut self,
        key: QuarKey,
        index_oid: Oid,
        sqlerrcode: i32,
        reason: &str,
        now_us: i64,
        policy: OnCorruption,
        in_recovery: bool,
    ) -> bool {
        if policy == OnCorruption::Error {
            return false;
        }
        let idx = self.local_slot_for(key);
        let mut incoming = QuarEntry {
            used: true,
            confirmed: !in_recovery,
            persisted: false,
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
        let _ = merge_entry(&mut self.local[idx], &mut incoming, in_recovery);
        self.unpublished = true;
        self.damage_unseen = true;
        self.last_damage_code = sqlerrcode;
        true
    }

    /// Consume the one-shot "damage recorded since last check" flag (`sift_damage_caught`).
    pub fn take_damage_caught(&mut self, sqlerrcode: i32) -> bool {
        if self.damage_unseen && (self.last_damage_code == 0 || self.last_damage_code == sqlerrcode)
        {
            self.damage_unseen = false;
            true
        } else {
            false
        }
    }

    /// Record a skipped write/vacuum/scan for `key` into `QuarLocal[8]`.
    pub fn record_skip(&mut self, key: QuarKey, index_oid: Oid, kind: QuarSkip, now_us: i64) {
        let idx = self.local_slot_for(key);
        let mut incoming = QuarEntry {
            used: true,
            confirmed: true,
            persisted: false,
            unflaggable: false,
            file: key,
            index_oid,
            detected_at: now_us,
            asked_at: 0,
            sqlerrcode: 0,
            reason: String::new(),
            detections: 0,
            skipped_writes: u64::from(kind == QuarSkip::Write),
            skipped_vacuums: u64::from(kind == QuarSkip::Vacuum),
            refused_scans: u64::from(kind == QuarSkip::Scan),
        };
        let _ = merge_entry(&mut self.local[idx], &mut incoming, false);
        self.unpublished = true;
    }

    /// Hand over pending local quarantine records/counters to `QuarRegistry`.
    pub fn publish(
        &mut self,
        registry: &QuarRegistry,
        in_recovery: bool,
        tok: &mut LockToken<LEVEL_NONE>,
    ) {
        if !self.unpublished {
            return;
        }
        self.unpublished = registry.publish_entries(&mut self.local, in_recovery, tok);
    }

    /// Zero-cost check whether `key` is known out of service without reading any disk page.
    ///
    /// Fast path: when `!self.unpublished && registry.active_count() == 0`, returns `false`
    /// with a single relaxed atomic load and zero lock acquisitions!
    pub fn is_known_out(
        &mut self,
        registry: &QuarRegistry,
        key: QuarKey,
        tok: &LockToken<LEVEL_NONE>,
    ) -> bool {
        if self.unpublished && self.local.iter().any(|e| e.matches_key(key) && e.confirmed) {
            return true;
        }
        if registry.active_count() == 0 {
            // Steady-state zero-cost fast path!
            if !self.cached_active.is_empty() {
                self.cached_active.clear();
                self.cached_gen = registry.generation();
            }
            return false;
        }
        let cur_gen = registry.generation();
        if self.cached_gen != cur_gen {
            let (snap_gen, keys) = registry.active_keys(tok);
            self.cached_active.clear();
            self.cached_active.extend(keys);
            self.cached_gen = snap_gen;
            self.refresh_count += 1;
        }
        self.cached_active.contains(&key)
    }

    /// Reap local entries matching dropped/reindexed files.
    pub fn reap_local(&mut self, gone: &[(QuarKey, Oid)]) {
        for &(key, oid) in gone {
            for entry in &mut self.local {
                if entry.matches_key(key) && (oid == 0 || entry.index_oid == oid) {
                    *entry = QuarEntry::default();
                }
            }
            self.cached_active.remove(&key);
        }
        self.unpublished = self.local.iter().any(QuarEntry::has_pending_counts);
    }

    /// Inspect local pending slots (diagnostic / test helper).
    pub fn local_entries(&self) -> &[QuarEntry; QUAR_LOCAL] {
        &self.local
    }
}

impl Default for QuarBackendCache {
    fn default() -> Self {
        Self::new()
    }
}
