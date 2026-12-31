//! The table of damaged indexes that all sessions of a server share.

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use crate::c_entry::{C_QUAR_REASON_LEN, CQuarEntry, CQuarKey};
use crate::fsm::{QuarPersistAction, evaluate_persistence};
use crate::inspection::QuarActiveCount;
use crate::shm::{
    QuarSlot, audit_active_slice, shm_alloc_slot, shm_find, shm_find_raw, shm_unindex, spill_try_add, spill_try_del,
    take_entry_slot,
};
use crate::types::{QUAR_ENTRIES, QUAR_HASH_SLOTS, QUAR_SPILL, QuarKey};

/// What a session reads before it takes the lock of the table. Only a holder of the lock changes it.
#[derive(Debug, Default)]
pub struct QuarCounters {
    /// The indexes that are out of service.
    pub active: AtomicU32,
    /// The indexes for which the table had no room.
    pub overflowed: AtomicU32,
    pub spilled: AtomicU32,
    /// Changes with the set of indexes out of service.
    pub generation: AtomicU64,
}

impl QuarCounters {
    pub fn is_empty(&self) -> bool {
        self.active.load(Ordering::Relaxed) == 0 && self.spilled.load(Ordering::Relaxed) == 0
    }

    fn changed(&self, active: i32) {
        self.active.fetch_add(active as u32, Ordering::AcqRel);
        self.generation.fetch_add(1, Ordering::AcqRel);
    }

    fn set_spilled(&self, count: usize) {
        self.spilled.store(count as u32, Ordering::Release);
        self.generation.fetch_add(1, Ordering::AcqRel);
    }
}

/// The entries, found by the file of the index. All zero is an empty table.
///
/// `limit` is the number of entries that this server may use.
#[derive(Debug)]
pub struct QuarTable {
    index: [u16; QUAR_HASH_SLOTS],
    nused: u16,
    nspill: u16,
    spill: [QuarKey; QUAR_SPILL],
    entries: [CQuarEntry; QUAR_ENTRIES],
}

impl Default for QuarTable {
    fn default() -> Self {
        Self {
            index: [0; QUAR_HASH_SLOTS],
            nused: 0,
            nspill: 0,
            spill: [QuarKey::default(); QUAR_SPILL],
            entries: [CQuarEntry::default(); QUAR_ENTRIES],
        }
    }
}

impl QuarTable {
    pub fn find(&self, key: CQuarKey, limit: i32) -> Option<&CQuarEntry> {
        self.place(key, limit).map(|at| &self.entries[at])
    }

    fn place(&self, key: CQuarKey, limit: i32) -> Option<usize> {
        shm_find(&self.index, &self.entries, usize::from(self.nused), limit, key.to_rs())
    }

    fn slot_for(&mut self, key: CQuarKey, limit: i32) -> Option<&mut CQuarEntry> {
        let at = shm_alloc_slot(&mut self.index, &self.entries, &mut self.nused, limit, key.to_rs())?;
        Some(&mut self.entries[at])
    }

    /// The entries in use and those that are free again.
    pub fn entries(&self, limit: i32) -> &[CQuarEntry] {
        &self.entries[..usize::from(self.nused).min(limit.clamp(0, QUAR_ENTRIES as i32) as usize)]
    }

    /// The indexes out of service for which the table had no room.
    pub fn spilled(&self) -> &[QuarKey] {
        &self.spill[..usize::from(self.nspill)]
    }

    pub fn is_spilled(&self, key: CQuarKey) -> bool {
        self.spilled().contains(&key.to_rs())
    }

    fn spill_add(&mut self, key: QuarKey, counters: &QuarCounters) {
        if let Some(count) = spill_try_add(&mut self.spill, usize::from(self.nspill), key) {
            self.nspill = count as u16;
            counters.set_spilled(count);
        }
    }

    fn spill_remove(&mut self, key: QuarKey, counters: &QuarCounters) -> bool {
        let left = spill_try_del(&mut self.spill, usize::from(self.nspill), key);
        if let Some(count) = left {
            self.nspill = count as u16;
            counters.set_spilled(count);
        }
        left.is_some()
    }

    /// Adds what this session noted in `local`. True when something had no room and stays there.
    pub fn publish(&mut self, local: &mut [CQuarEntry], recovery: bool, limit: i32, counters: &QuarCounters) -> bool {
        let (mut changed, mut stays, mut active) = (false, false, 0);
        for noted in local.iter_mut().filter(|noted| noted.has_counts()) {
            let mut copy = *noted;
            let Some(entry) = self.slot_for(copy.file, limit) else {
                counters.overflowed.fetch_add(1, Ordering::AcqRel);
                if copy.confirmed || !recovery {
                    self.spill_add(copy.key(), counters);
                }
                stays = true;
                continue;
            };
            let before = i32::from(entry.confirmed);
            active += i32::from(take_entry_slot(entry, &mut copy, recovery, &mut changed)) - before;
            self.spill_remove(copy.key(), counters);
            noted.clear_counts();
        }
        if changed {
            counters.changed(active);
        }
        stays
    }

    /// Removes the indexes whose files are gone.
    pub fn reap(&mut self, gone: &[CQuarEntry], counters: &QuarCounters) {
        let (mut active, mut reaped) = (0, false);
        for entry in gone {
            let key = entry.key();
            reaped |= self.spill_remove(key, counters);
            let found = shm_find_raw(&self.index, &self.entries, usize::from(self.nused), key);
            let Some(at) = found.filter(|&at| self.entries[at].indexoid == entry.indexoid) else { continue };
            active -= i32::from(self.entries[at].confirmed);
            shm_unindex(&mut self.index, &self.entries, key);
            self.entries[at] = CQuarEntry::default();
            reaped = true;
        }
        if reaped {
            counters.changed(active);
        }
    }

    /// The index says itself that it is out of service. `info` is the code and the text that it holds.
    pub fn mark_persisted(
        &mut self,
        (key, indexoid): (CQuarKey, u32),
        now_us: i64,
        info: Option<(i32, &[u8; C_QUAR_REASON_LEN])>,
        limit: i32,
        counters: &QuarCounters,
    ) {
        self.spill_remove(key.to_rs(), counters);
        let Some(entry) = self.slot_for(key, limit) else { return };
        let is_new = !entry.same_file(key.to_rs());
        let active = i32::from(!entry.confirmed);
        if is_new {
            *entry = CQuarEntry::confirmed(key, indexoid, now_us);
        }
        if let Some((code, reason)) = info
            && entry.sqlerrcode == 0
            && entry.reason[0] == 0
        {
            entry.sqlerrcode = code;
            entry.reason = *reason;
        }
        entry.persisted = true;
        if is_new {
            counters.changed(active);
        }
    }

    pub fn mark_unflaggable(&mut self, key: CQuarKey, limit: i32) {
        if let Some(at) = self.place(key, limit) {
            self.entries[at].unflaggable = true;
        }
    }

    /// Whether a worker must write the mark into the index.
    pub fn needs_mark(&self, key: CQuarKey, now_us: i64, limit: i32) -> bool {
        let entry = self.find(key, limit).map(QuarSlot::as_fsm_entry);
        let is_spilled = entry.is_none() && self.is_spilled(key);
        let (_, action) = evaluate_persistence(entry.as_ref(), is_spilled, false, false, now_us);
        matches!(action, QuarPersistAction::ScheduleMark | QuarPersistAction::RetryMark)
    }

    /// Like `needs_mark`, and notes that the worker is asked now.
    pub fn ask_mark(&mut self, key: CQuarKey, now_us: i64, limit: i32) -> bool {
        let due = self.needs_mark(key, now_us, limit);
        if due && let Some(at) = self.place(key, limit) {
            self.entries[at].asked_at = now_us;
        }
        due
    }

    /// The indexes that a scan must not use.
    pub fn out_of_service(&self, limit: i32) -> impl Iterator<Item = CQuarKey> {
        let confirmed = self.entries(limit).iter().filter(|entry| entry.used && entry.confirmed);
        confirmed.map(|entry| entry.file).chain(self.spilled().iter().copied().map(CQuarKey::from_rs))
    }

    pub fn audit(&self, db: u32, limit: i32, counters: &QuarCounters) -> QuarActiveCount {
        audit_active_slice(self.entries(limit), db, counters.active.load(Ordering::Relaxed))
    }
}
