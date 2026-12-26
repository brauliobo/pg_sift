//! Safe slice-based `QuarShm` open-addressed registry algorithms and per-backend
//! persistence-ask / damage-tracking state (`src/core/quarantine/quarantine.c`,
//! `core_runtime/quarantine.rs`, `r3_ajsp_ffi/quar_sql.rs`).

use crate::fsm::{DamageDisposition, disambiguate_damage};
use crate::inspection::{QuarActiveCount, summarize_active};
use crate::types::{QUAR_ENTRIES, QUAR_HASH_SLOTS, QUAR_SPILL, QuarEntry, QuarKey};

/// Maximum queued per-transaction persistence asks (`QUAR_ASKS`).
pub const QUAR_ASKS: usize = 8;

/// Trait abstracting raw fixed-layout `QuarEntry` records in shared/local memory.
pub trait QuarSlot: Copy + Default {
    fn is_used(&self) -> bool;
    fn is_confirmed(&self) -> bool;
    fn set_confirmed(&mut self, v: bool);
    fn is_persisted(&self) -> bool;
    fn set_persisted(&mut self, v: bool);
    fn is_unflaggable(&self) -> bool;
    fn key(&self) -> QuarKey;
    fn index_oid(&self) -> u32;
    fn detected_at(&self) -> i64;
    fn sqlerrcode(&self) -> i32;
    fn set_sqlerrcode(&mut self, v: i32);
    fn reason_bytes(&self) -> &[u8];
    fn set_reason_from(&mut self, other: &Self);
    fn detections(&self) -> u32;
    fn set_detections(&mut self, v: u32);
    fn skipped_writes(&self) -> u64;
    fn set_skipped_writes(&mut self, v: u64);
    fn skipped_vacuums(&self) -> u64;
    fn set_skipped_vacuums(&mut self, v: u64);
    fn refused_scans(&self) -> u64;
    fn set_refused_scans(&mut self, v: u64);
    fn as_fsm_entry(&self) -> QuarEntry;

    #[inline]
    fn same_file(&self, key: QuarKey) -> bool {
        self.is_used() && self.key() == key
    }

    #[inline]
    fn has_counts(&self) -> bool {
        self.is_used()
            && (self.detections() > 0
                || self.skipped_writes() > 0
                || self.skipped_vacuums() > 0
                || self.refused_scans() > 0)
    }

    #[inline]
    fn clear_counts(&mut self) {
        self.set_detections(0);
        self.set_skipped_writes(0);
        self.set_skipped_vacuums(0);
        self.set_refused_scans(0);
    }
}

#[inline]
const fn quar_next(p: usize) -> usize {
    (p + 1) & (QUAR_HASH_SLOTS - 1)
}

/// Probes the open-addressed `index[QUAR_HASH_SLOTS]` table for `key`.
pub fn shm_probe<T: QuarSlot>(index: &[u16], entries: &[T], key: QuarKey) -> usize {
    let mut p = key.hash_slot();
    while index[p] != 0 && !entries[(index[p] - 1) as usize].same_file(key) {
        p = quar_next(p);
    }
    p
}

/// Finds `key` in `entries[..nused]` via `index`.
pub fn shm_find_raw<T: QuarSlot>(
    index: &[u16],
    entries: &[T],
    nused: usize,
    key: QuarKey,
) -> Option<usize> {
    let p = shm_probe(index, entries, key);
    let slot = index[p];
    if slot == 0 {
        return None;
    }
    let idx = (slot - 1) as usize;
    (idx < nused).then_some(idx)
}

/// Finds `key` within `max_entries` limit.
pub fn shm_find<T: QuarSlot>(
    index: &[u16],
    entries: &[T],
    nused: usize,
    max_entries: i32,
    key: QuarKey,
) -> Option<usize> {
    let limit = max_entries.clamp(0, QUAR_ENTRIES as i32) as usize;
    let idx = shm_find_raw(index, entries, nused, key)?;
    (idx < limit).then_some(idx)
}

/// Backshift-deletes `key` from `index[QUAR_HASH_SLOTS]`.
pub fn shm_unindex<T: QuarSlot>(index: &mut [u16], entries: &[T], key: QuarKey) {
    let mut hole = shm_probe(index, entries, key);
    if index[hole] == 0 {
        return;
    }
    let mask = QUAR_HASH_SLOTS - 1;
    let mut p = quar_next(hole);
    while index[p] != 0 {
        let home = entries[(index[p] - 1) as usize].key().hash_slot();
        if (hole.wrapping_sub(home) & mask) < (p.wrapping_sub(home) & mask) {
            index[hole] = index[p];
            hole = p;
        }
        p = quar_next(p);
    }
    index[hole] = 0;
}

/// Selects a matching, free, oldest persisted-flaggable, or (if allowed) oldest slot.
pub fn slot_for_slice<T: QuarSlot>(
    list: &[T],
    key: QuarKey,
    allow_unpersisted: bool,
) -> Option<usize> {
    let mut free: Option<usize> = None;
    let mut oldest: Option<usize> = None;
    let mut oldest_persisted: Option<usize> = None;

    for (i, e) in list.iter().enumerate() {
        if e.same_file(key) {
            return Some(i);
        }
        if !e.is_used() && free.is_none() {
            free = Some(i);
        }
        if e.is_used() && oldest.is_none_or(|o| e.detected_at() < list[o].detected_at()) {
            oldest = Some(i);
        }
        if e.is_used()
            && e.is_persisted()
            && !e.is_unflaggable()
            && oldest_persisted.is_none_or(|o| e.detected_at() < list[o].detected_at())
        {
            oldest_persisted = Some(i);
        }
    }
    free.or(oldest_persisted)
        .or(if allow_unpersisted { oldest } else { None })
}

/// Allocates or reuses a slot in `QuarShm`, updating `index` and `nused`.
pub fn shm_alloc_slot<T: QuarSlot>(
    index: &mut [u16],
    entries: &[T],
    nused: &mut u16,
    max_entries: i32,
    key: QuarKey,
) -> Option<usize> {
    if let Some(idx) = shm_find_raw(index, entries, usize::from(*nused), key) {
        return Some(idx);
    }
    let limit = max_entries.clamp(1, QUAR_ENTRIES as i32) as usize;
    let cur_used = usize::from(*nused);
    let idx = if cur_used < limit {
        *nused = (cur_used + 1) as u16;
        cur_used
    } else {
        slot_for_slice(&entries[..limit], key, false)?
    };
    if entries[idx].is_used() {
        let old_key = entries[idx].key();
        shm_unindex(index, entries, old_key);
    }
    let p = shm_probe(index, entries, key);
    index[p] = (idx + 1) as u16;
    Some(idx)
}

/// Merges `src` into `dst` with standby disambiguation, zeroing `src`'s delta counters.
pub fn take_entry_slot<T: QuarSlot>(
    dst: &mut T,
    src: &mut T,
    recovery: bool,
    changed: &mut bool,
) -> bool {
    let was = dst.is_used() && dst.is_confirmed();
    let replaced = !dst.same_file(src.key());
    if replaced {
        *dst = *src;
        dst.set_confirmed(false);
        dst.clear_counts();
    } else if dst.sqlerrcode() == 0
        && dst.reason_bytes().first().copied().unwrap_or(0) == 0
        && (src.sqlerrcode() != 0 || src.reason_bytes().first().copied().unwrap_or(0) != 0)
    {
        dst.set_sqlerrcode(src.sqlerrcode());
        dst.set_reason_from(src);
    }
    dst.set_detections(dst.detections().saturating_add(src.detections()));
    dst.set_skipped_writes(dst.skipped_writes().saturating_add(src.skipped_writes()));
    dst.set_skipped_vacuums(dst.skipped_vacuums().saturating_add(src.skipped_vacuums()));
    dst.set_refused_scans(dst.refused_scans().saturating_add(src.refused_scans()));
    dst.set_persisted(dst.is_persisted() || src.is_persisted());
    let disp = disambiguate_damage(recovery, src.is_persisted(), src.is_confirmed());
    let confirmed = dst.is_confirmed()
        || src.is_confirmed()
        || (src.detections() > 0 && disp == DamageDisposition::ConfirmQuarantine);
    dst.set_confirmed(confirmed);
    src.clear_counts();
    *changed |= if replaced {
        was || confirmed
    } else {
        was != confirmed
    };
    confirmed
}

/// Checks if `key` is in `spill[..n]`.
#[inline]
pub fn spill_has(spill: &[QuarKey], key: QuarKey) -> bool {
    spill.contains(&key)
}

/// Inserts `key` into `spill[..QUAR_SPILL]` if absent and room remains; returns new length.
pub fn spill_try_add(spill: &mut [QuarKey], cur_n: usize, key: QuarKey) -> Option<usize> {
    let n = cur_n.min(QUAR_SPILL).min(spill.len());
    if spill[..n].contains(&key) || n >= QUAR_SPILL || n >= spill.len() {
        return None;
    }
    spill[n] = key;
    Some(n + 1)
}

/// Deletes `key` from `spill[..cur_n]` via swap-remove; returns new length if removed.
pub fn spill_try_del(spill: &mut [QuarKey], cur_n: usize, key: QuarKey) -> Option<usize> {
    let n = cur_n.min(QUAR_SPILL).min(spill.len());
    let pos = spill[..n].iter().position(|&k| k == key)?;
    let new_n = n - 1;
    spill[pos] = spill[new_n];
    Some(new_n)
}

/// Reaps matching `gone` entries from `local`.
pub fn reap_local_slice<T: QuarSlot>(local: &mut [T], gone: &[T]) {
    for g in gone {
        let gk = g.key();
        let goid = g.index_oid();
        for le in local.iter_mut() {
            if le.same_file(gk) && (goid == 0 || le.index_oid() == goid) {
                *le = T::default();
            }
        }
    }
}

/// Collects matching local-db, foreign-db, and spill rows from shared or local slices.
pub fn collect_rows_slices<T: QuarSlot>(
    shared_entries: Option<&[T]>,
    shared_spill: Option<&[QuarKey]>,
    local_entries: Option<&[T]>,
    my_db: u32,
    copy_out: &mut [T],
    mut foreign_out: Option<&mut [T]>,
    mut spill_out: Option<&mut [QuarKey]>,
) -> (usize, usize, usize) {
    let mut n = 0usize;
    let mut nforeign = 0usize;
    let mut nspill = 0usize;

    if let Some(entries) = shared_entries {
        for &e in entries {
            if !e.is_used() {
                continue;
            }
            if e.key().db == my_db {
                if n < copy_out.len() {
                    copy_out[n] = e;
                    n += 1;
                }
            } else if let Some(ref mut fout) = foreign_out
                && nforeign < fout.len()
            {
                fout[nforeign] = e;
                nforeign += 1;
            }
        }
        if let (Some(sp), Some(sout)) = (shared_spill, &mut spill_out) {
            let take = sp.len().min(sout.len());
            sout[..take].copy_from_slice(&sp[..take]);
            nspill = take;
        }
    } else if let Some(local) = local_entries {
        for &e in local {
            if e.is_used() && e.key().db == my_db && n < copy_out.len() {
                copy_out[n] = e;
                n += 1;
            }
        }
    }

    (n, nforeign, nspill)
}

/// Audits active confirmed entries in `entries` against `atomic_active`.
pub fn audit_active_slice<T: QuarSlot>(
    entries: &[T],
    my_db: u32,
    atomic_active: u32,
) -> QuarActiveCount {
    let mut here = 0i32;
    let mut all = 0u32;
    for e in entries {
        if e.is_used() && e.is_confirmed() {
            all += 1;
            if e.key().db == my_db {
                here += 1;
            }
        }
    }
    summarize_active(here, all, atomic_active)
}

/// One queued end-of-transaction persistence request (`PersistAsk` in `quarantine.c`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PersistAskItem {
    pub index_oid: u32,
    pub file: QuarKey,
    pub subject: String,
}

/// Backend-local quarantine state replacing C statics in `src/core/quarantine/quarantine.c`.
#[derive(Clone, Debug, Default)]
pub struct QuarBackendState {
    pub unpublished: bool,
    pub damage_unseen: bool,
    pub damage_code: i32,
    pub persisting: bool,
    asks: Vec<PersistAskItem>,
}

impl QuarBackendState {
    pub const fn new() -> Self {
        Self {
            unpublished: false,
            damage_unseen: false,
            damage_code: 0,
            persisting: false,
            asks: Vec::new(),
        }
    }

    /// Records a detected corruption SQLSTATE.
    pub fn note_damage(&mut self, sqlerrcode: i32) {
        self.damage_unseen = true;
        self.damage_code = sqlerrcode;
    }

    /// Checks whether `sqlerrcode` matches the currently unseen damage.
    #[inline]
    pub const fn is_damaged(&self, sqlerrcode: i32) -> bool {
        self.damage_unseen && self.damage_code == sqlerrcode
    }

    /// Consumes the unseen damage marker when `sqlerrcode` matches (`sift_damage_caught`).
    pub fn consume_damage_caught(&mut self, sqlerrcode: i32) -> bool {
        let hit = self.is_damaged(sqlerrcode);
        if hit {
            self.damage_unseen = false;
        }
        hit
    }

    /// Queues a persistence ask for `index_oid` if not already queued and under `QUAR_ASKS`.
    /// Returns `true` if newly added (caller should register xact callback).
    pub fn enqueue_ask(&mut self, index_oid: u32, file: QuarKey, subject: String) -> bool {
        if self.persisting || self.asks.len() >= QUAR_ASKS {
            return false;
        }
        if self.asks.iter().any(|a| a.index_oid == index_oid) {
            return false;
        }
        self.asks.push(PersistAskItem {
            index_oid,
            file,
            subject,
        });
        true
    }

    /// Drains all queued persistence asks at transaction end.
    pub fn drain_asks(&mut self) -> Vec<PersistAskItem> {
        core::mem::take(&mut self.asks)
    }

    #[inline]
    pub fn ask_count(&self) -> usize {
        self.asks.len()
    }
}

/// Checks whether `local` contains a confirmed entry for `key`.
pub fn local_has_confirmed<T: QuarSlot>(local: &[T], key: QuarKey) -> bool {
    local.iter().any(|e| e.same_file(key) && e.is_confirmed())
}

/// Checks whether `local` contains a persisted entry for `key`.
pub fn local_is_persisted<T: QuarSlot>(local: &[T], key: QuarKey) -> bool {
    local.iter().any(|e| e.same_file(key) && e.is_persisted())
}

/// Finds the first matching entry in `local` and returns its reason bytes.
pub fn local_find_reason<T: QuarSlot>(local: &[T], key: QuarKey) -> Option<&[u8]> {
    local
        .iter()
        .find(|e| e.same_file(key))
        .map(QuarSlot::reason_bytes)
}

/// Computes planner cost estimate values for a quarantined index (`sift_quarantine_cost`).
#[inline]
pub const fn quarantine_cost_estimate(index_pages: f64) -> (f64, f64, f64, f64, f64) {
    let pages = if index_pages > 1.0 { index_pages } else { 1.0 };
    (1e30, 1e30, 1.0, 0.0, pages)
}
