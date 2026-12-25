//! 256-stripe Tier 1 SHM row lock table (`RowLockTable`) with 63-entry overflow
//! chunk arena and `MultiXactTable` integration (`src/table/f2/lock/{lock,ovf,vacuum_mxid}.c`).

use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use sift_f2_l0::{INVALID_FULL_XID, INVALID_SUBXID, INVALID_XID, XidOracle, XidStatus};
use sift_shm::RelFileLocator;

use crate::lock::tier1::{
    LockAcquireResult, LockTupleMode, MultiXactMember, MultiXactTable, RowLockChunk, RowLockCount,
    RowLockEntry, RowLockHolder, RowLockKey, RowLockPeek, SIFT_ROWLOCK_BUCKETS,
    SIFT_ROWLOCK_COL_DELTA, SIFT_ROWLOCK_COMMITTED_UPD, SIFT_ROWLOCK_DELETED,
    SIFT_ROWLOCK_ENDING_FLAGS, SIFT_ROWLOCK_INLINE_MAX, SIFT_ROWLOCK_LAST_LOCKER,
    SIFT_ROWLOCK_PARTITIONS, SIFT_ROWLOCK_PREPARE_HELD, SIFT_ROWLOCK_UPDATE_CHAIN, SpecProbe,
    rowlock_stripe_of, rowlock_tag, spec_aborted, spec_end, spec_flushed, spec_probe, spec_stage,
    spec_succeeded,
};
use crate::row::{SIFT_MOVED_PARTITIONS_TID, TmResult};

#[derive(Debug)]
struct StripeState {
    table_tags: Vec<u8>,
    table: Vec<RowLockEntry>,
    chunks: Vec<RowLockChunk>,
}

impl StripeState {
    fn new() -> Self {
        Self {
            table_tags: Vec::with_capacity(SIFT_ROWLOCK_BUCKETS),
            table: Vec::with_capacity(SIFT_ROWLOCK_BUCKETS),
            chunks: Vec::new(),
        }
    }

    fn total_len(&self) -> usize {
        self.table.len() + self.chunks.iter().map(|c| c.entries.len()).sum::<usize>()
    }

    fn find_mut(&mut self, key: &RowLockKey, tag: u8) -> Option<&mut RowLockEntry> {
        for (i, &t) in self.table_tags.iter().enumerate() {
            if t == tag && self.table[i].key == *key {
                return Some(&mut self.table[i]);
            }
        }
        for chunk in &mut self.chunks {
            for (i, &t) in chunk.tags.iter().enumerate() {
                if t == tag && chunk.entries[i].key == *key {
                    return Some(&mut chunk.entries[i]);
                }
            }
        }
        None
    }

    fn find_ref(&self, key: &RowLockKey, tag: u8) -> Option<&RowLockEntry> {
        for (i, &t) in self.table_tags.iter().enumerate() {
            if t == tag && self.table[i].key == *key {
                return Some(&self.table[i]);
            }
        }
        for chunk in &self.chunks {
            for (i, &t) in chunk.tags.iter().enumerate() {
                if t == tag && chunk.entries[i].key == *key {
                    return Some(&chunk.entries[i]);
                }
            }
        }
        None
    }

    fn add_entry(
        &mut self,
        key: RowLockKey,
        tag: u8,
        max_chunks: usize,
    ) -> Option<&mut RowLockEntry> {
        if self.table.len() < SIFT_ROWLOCK_BUCKETS {
            self.table_tags.push(tag);
            self.table.push(RowLockEntry::for_key(key));
            return self.table.last_mut();
        }
        let head_has_room = self.chunks.last().is_some_and(|c| !c.is_full());
        if head_has_room {
            let head = self.chunks.last_mut()?;
            head.tags.push(tag);
            head.entries.push(RowLockEntry::for_key(key));
            return head.entries.last_mut();
        }
        if self.chunks.len() >= max_chunks {
            return None;
        }
        let mut chunk = RowLockChunk::new();
        chunk.tags.push(tag);
        chunk.entries.push(RowLockEntry::for_key(key));
        self.chunks.push(chunk);
        self.chunks.last_mut().and_then(|c| c.entries.last_mut())
    }

    /// Removes `key`, draining head overflow chunk entries back into the main table
    /// so overflow chunks empty as soon as possible (`sift_rowlock_remove`).
    fn remove_key(&mut self, key: &RowLockKey, tag: u8) -> bool {
        if let Some(pos) = self
            .table_tags
            .iter()
            .enumerate()
            .position(|(i, &t)| t == tag && self.table[i].key == *key)
        {
            if let Some(head) = self.chunks.last_mut() {
                if let (Some(ctag), Some(cent)) = (head.tags.pop(), head.entries.pop()) {
                    self.table_tags[pos] = ctag;
                    self.table[pos] = cent;
                }
                if head.is_empty() {
                    self.chunks.pop();
                }
            } else {
                self.table_tags.swap_remove(pos);
                self.table.swap_remove(pos);
            }
            return true;
        }
        for cidx in 0..self.chunks.len() {
            if let Some(pos) = self.chunks[cidx]
                .tags
                .iter()
                .enumerate()
                .position(|(i, &t)| t == tag && self.chunks[cidx].entries[i].key == *key)
            {
                let last_cidx = self.chunks.len() - 1;
                if cidx == last_cidx {
                    self.chunks[cidx].tags.swap_remove(pos);
                    self.chunks[cidx].entries.swap_remove(pos);
                } else {
                    let ctag = self.chunks[last_cidx].tags.pop();
                    let cent = self.chunks[last_cidx].entries.pop();
                    if let (Some(ct), Some(ce)) = (ctag, cent) {
                        self.chunks[cidx].tags[pos] = ct;
                        self.chunks[cidx].entries[pos] = ce;
                    }
                }
                if self.chunks.last().is_some_and(RowLockChunk::is_empty) {
                    self.chunks.pop();
                }
                return true;
            }
        }
        false
    }

    fn sweep<F: FnMut(&mut RowLockEntry) -> bool>(&mut self, mut drop_fn: F) {
        let mut drop_keys = Vec::new();
        for e in &mut self.table {
            if drop_fn(e) {
                drop_keys.push(e.key);
            }
        }
        for c in &mut self.chunks {
            for e in &mut c.entries {
                if drop_fn(e) {
                    drop_keys.push(e.key);
                }
            }
        }
        for k in drop_keys {
            let tag = rowlock_tag(&k);
            let _ = self.remove_key(&k, tag);
        }
    }
}

/// 256-stripe SHM Tier 1 row lock table (`SiftRowLockTable`) with overflow arena
/// and `MultiXactId` overflow support.
#[derive(Debug)]
pub struct RowLockTable {
    stripes: Vec<Mutex<StripeState>>,
    total_n: Vec<AtomicU32>,
    kept: Vec<AtomicU64>,
    max_chunks_per_stripe: usize,
    pub mxids: MultiXactTable,
}

impl Default for RowLockTable {
    fn default() -> Self {
        Self::new(64)
    }
}

impl RowLockTable {
    pub fn new(max_chunks_per_stripe: usize) -> Self {
        let mut stripes = Vec::with_capacity(SIFT_ROWLOCK_PARTITIONS);
        let mut total_n = Vec::with_capacity(SIFT_ROWLOCK_PARTITIONS);
        let mut kept = Vec::with_capacity(SIFT_ROWLOCK_PARTITIONS);
        for _ in 0..SIFT_ROWLOCK_PARTITIONS {
            stripes.push(Mutex::new(StripeState::new()));
            total_n.push(AtomicU32::new(0));
            kept.push(AtomicU64::new(0));
        }
        Self {
            stripes,
            total_n,
            kept,
            max_chunks_per_stripe,
            mxids: MultiXactTable::new(),
        }
    }

    /// Lock-free empty stripe check (`sift_rowlock_stripe_empty`).
    #[inline]
    pub fn stripe_empty(&self, si: usize) -> bool {
        self.total_n[si].load(Ordering::Acquire) == 0
    }

    pub fn stripe_count(&self, si: usize) -> RowLockCount {
        let guard = self.stripes[si]
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        RowLockCount {
            in_table: guard.table.len() as u64,
            in_chunks: guard.chunks.iter().map(|c| c.entries.len() as u64).sum(),
            chunks: guard.chunks.len() as u64,
        }
    }

    /// Attempts to acquire a Tier 1 row lock on `key` in `mode` for `(xid, subxid)`.
    pub fn acquire<O: XidOracle + ?Sized>(
        &self,
        key: RowLockKey,
        xid: u32,
        subxid: u32,
        mode: LockTupleMode,
        oracle: &O,
    ) -> LockAcquireResult {
        let si = rowlock_stripe_of(&key);
        let tag = rowlock_tag(&key);
        let mut st = self.stripes[si]
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        if let Some(entry) = st.find_mut(&key, tag) {
            // Reap finished inline holders first.
            let mut i = 0usize;
            while i < usize::from(entry.nholders) {
                let hx = entry.holders[i].xid;
                if hx != xid && oracle.status(hx) != XidStatus::InProgress {
                    entry.drop_holder(i);
                } else {
                    i += 1;
                }
            }
            // Check committed update/delete chain first.
            if (entry.flags & SIFT_ROWLOCK_COMMITTED_UPD) != 0 {
                let ux = (entry.updater_fxid & 0xFFFF_FFFF) as u32;
                if ux != xid && oracle.is_committed(ux) {
                    if (entry.flags & SIFT_ROWLOCK_DELETED) != 0 {
                        return LockAcquireResult {
                            result: TmResult::Deleted,
                            conflict_xid: ux,
                            cid: entry.updater_cid,
                            updated_tid: 0,
                            stripe_full: false,
                            added: false,
                            prev_mode: None,
                        };
                    }
                    if (entry.flags & SIFT_ROWLOCK_UPDATE_CHAIN) != 0 {
                        return LockAcquireResult {
                            result: TmResult::Updated,
                            conflict_xid: ux,
                            cid: entry.updater_cid,
                            updated_tid: entry.updated_tid,
                            stripe_full: false,
                            added: false,
                            prev_mode: None,
                        };
                    }
                }
            }
            // Check conflicts with live inline holders of other transactions.
            for idx in 0..usize::from(entry.nholders) {
                let h = entry.holders[idx];
                let hm = entry.holder_mode(idx);
                if h.xid != xid && hm.conflicts_with(mode) {
                    return LockAcquireResult {
                        result: TmResult::BeingModified,
                        conflict_xid: h.xid,
                        cid: 0,
                        updated_tid: 0,
                        stripe_full: false,
                        added: false,
                        prev_mode: None,
                    };
                }
            }
            // Check conflicts with MultiXact overflow holders.
            if entry.overflow_mxid != 0 {
                let members = self.mxids.get(entry.overflow_mxid);
                let mut any_live = false;
                for m in &members {
                    if m.xid != xid && oracle.status(m.xid) == XidStatus::InProgress {
                        any_live = true;
                        if m.mode.conflicts_with(mode) {
                            return LockAcquireResult {
                                result: TmResult::BeingModified,
                                conflict_xid: m.xid,
                                cid: 0,
                                updated_tid: 0,
                                stripe_full: false,
                                added: false,
                                prev_mode: None,
                            };
                        }
                    } else if m.xid == xid {
                        any_live = true;
                    }
                }
                if !any_live {
                    entry.overflow_mxid = 0;
                }
            }

            // Upgrade existing holder of `(xid, subxid)` if present.
            for idx in 0..usize::from(entry.nholders) {
                if entry.holders[idx].xid == xid && entry.holders[idx].subxid == subxid {
                    let prev = entry.holder_mode(idx);
                    if mode > prev {
                        entry.set_holder_mode(idx, mode);
                    }
                    entry.flags &= !SIFT_ROWLOCK_LAST_LOCKER;
                    return LockAcquireResult::ok(false, Some(prev));
                }
            }

            // Add inline if room, else overflow to `MultiXactTable`.
            if usize::from(entry.nholders) < SIFT_ROWLOCK_INLINE_MAX {
                let pos = usize::from(entry.nholders);
                entry.holders[pos] = RowLockHolder { xid, subxid };
                entry.set_holder_mode(pos, mode);
                entry.nholders += 1;
            } else {
                entry.overflow_mxid = self
                    .mxids
                    .add_member(entry.overflow_mxid, MultiXactMember { xid, subxid, mode });
            }
            entry.flags &= !SIFT_ROWLOCK_LAST_LOCKER;
            return LockAcquireResult::ok(true, None);
        }

        // Not present: try to allocate entry in table or overflow chunk.
        let Some(entry) = st.add_entry(key, tag, self.max_chunks_per_stripe) else {
            return LockAcquireResult {
                result: TmResult::WouldBlock,
                conflict_xid: INVALID_XID,
                cid: 0,
                updated_tid: 0,
                stripe_full: true,
                added: false,
                prev_mode: None,
            };
        };
        entry.holders[0] = RowLockHolder { xid, subxid };
        entry.set_holder_mode(0, mode);
        entry.nholders = 1;
        let n = st.total_len() as u32;
        self.total_n[si].store(n, Ordering::Release);
        LockAcquireResult::ok(true, None)
    }

    fn upsert_entry(&self, key: RowLockKey, f: impl FnOnce(&mut RowLockEntry)) {
        let si = rowlock_stripe_of(&key);
        let tag = rowlock_tag(&key);
        let mut st = self.stripes[si]
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = match st.find_mut(&key, tag) {
            Some(e) => e,
            None => match st.add_entry(key, tag, self.max_chunks_per_stripe) {
                Some(e) => e,
                None => return,
            },
        };
        f(entry);
        let n = st.total_len() as u32;
        self.total_n[si].store(n, Ordering::Release);
    }

    /// Marks an entry as updated/deleted/moved-partition (`sift_tbl_rowlock_mark_updated`).
    #[allow(clippy::too_many_arguments)]
    pub fn mark_updated(
        &self,
        key: RowLockKey,
        new_tid: u64,
        fxid: u64,
        cid: u32,
        deleted: bool,
        moved_partition: bool,
    ) {
        self.upsert_entry(key, |entry| {
            entry.updater_fxid = fxid;
            entry.updater_cid = cid;
            if deleted {
                entry.flags |= SIFT_ROWLOCK_DELETED;
                entry.updated_tid = 0;
            } else {
                entry.flags |= SIFT_ROWLOCK_UPDATE_CHAIN;
                entry.updated_tid = if moved_partition {
                    SIFT_MOVED_PARTITIONS_TID
                } else {
                    new_tid
                };
            }
        });
    }

    /// Marks an entry as modified in-place by a column delta (`sift_tbl_rowlock_mark_col_delta`).
    pub fn mark_col_delta(&self, key: RowLockKey, fxid: u64, cid: u32) {
        self.upsert_entry(key, |entry| {
            entry.flags |= SIFT_ROWLOCK_COL_DELTA;
            entry.updater_fxid = fxid;
            entry.updater_cid = cid;
            entry.delta_ver = entry.delta_ver.saturating_add(1);
        });
    }

    /// Releases `(xid, subxid)` from `key`, committing or aborting any update/delete mark.
    pub fn release_key(&self, key: RowLockKey, xid: u32, subxid: Option<u32>, committed: bool) {
        let si = rowlock_stripe_of(&key);
        if self.stripe_empty(si) {
            return;
        }
        let tag = rowlock_tag(&key);
        let mut st = self.stripes[si]
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut remove = false;
        let mut keep_fxid = 0u64;
        if let Some(entry) = st.find_mut(&key, tag) {
            let mut i = 0usize;
            while i < usize::from(entry.nholders) {
                let h = entry.holders[i];
                let matches = h.xid == xid && subxid.is_none_or(|s| h.subxid == s);
                if matches {
                    entry.drop_holder(i);
                } else {
                    i += 1;
                }
            }
            if entry.overflow_mxid != 0 {
                let remaining: Vec<MultiXactMember> = self
                    .mxids
                    .get(entry.overflow_mxid)
                    .into_iter()
                    .filter(|m| !(m.xid == xid && subxid.is_none_or(|s| m.subxid == s)))
                    .collect();
                entry.overflow_mxid = if remaining.is_empty() {
                    0
                } else {
                    self.mxids.create(remaining)
                };
            }
            if ((entry.updater_fxid & 0xFFFF_FFFF) as u32) == xid {
                spec_end(entry, xid);
                if (entry.flags & SIFT_ROWLOCK_ENDING_FLAGS) != 0 {
                    if committed {
                        entry.flags |= SIFT_ROWLOCK_COMMITTED_UPD;
                        keep_fxid = entry.updater_fxid;
                    } else {
                        entry.flags &= !(SIFT_ROWLOCK_ENDING_FLAGS | SIFT_ROWLOCK_COMMITTED_UPD);
                        entry.updater_fxid = INVALID_FULL_XID;
                        entry.updated_tid = 0;
                    }
                }
            }
            if entry.is_idle() {
                remove = true;
            }
        }
        if keep_fxid != 0 {
            let prev = self.kept[si].load(Ordering::Acquire);
            if prev == 0 || keep_fxid < prev {
                self.kept[si].store(keep_fxid, Ordering::Release);
            }
        }
        if remove {
            let _ = st.remove_key(&key, tag);
            self.total_n[si].store(st.total_len() as u32, Ordering::Release);
        }
    }

    /// Marks an entry as held by a prepared transaction (`SIFT_ROWLOCK_PREPARE_HELD`).
    pub fn mark_prepared(&self, key: RowLockKey) {
        let si = rowlock_stripe_of(&key);
        let tag = rowlock_tag(&key);
        let mut st = self.stripes[si]
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(e) = st.find_mut(&key, tag) {
            e.flags |= SIFT_ROWLOCK_PREPARE_HELD;
        }
    }

    /// Stages a speculative or normal insert in Tier 1 (`sift_tbl_rowlock_set_staged`).
    pub fn set_staged(&self, key: RowLockKey, inserter_fxid: u64, token: u32) -> bool {
        let si = rowlock_stripe_of(&key);
        let tag = rowlock_tag(&key);
        let mut st = self.stripes[si]
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = match st.find_mut(&key, tag) {
            Some(e) => e,
            None => match st.add_entry(key, tag, self.max_chunks_per_stripe) {
                Some(e) => e,
                None => return false,
            },
        };
        spec_stage(entry, inserter_fxid, token);
        self.total_n[si].store(st.total_len() as u32, Ordering::Release);
        true
    }

    /// Probes a staged/speculative insert (`sift_tbl_rowlock_probe_staged`).
    pub fn probe_staged<O: XidOracle + ?Sized>(&self, key: RowLockKey, oracle: &O) -> SpecProbe {
        let si = rowlock_stripe_of(&key);
        if self.stripe_empty(si) {
            return SpecProbe::None;
        }
        let tag = rowlock_tag(&key);
        let mut st = self.stripes[si]
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(entry) = st.find_mut(&key, tag) else {
            return SpecProbe::None;
        };
        let xmin = (entry.updater_fxid & 0xFFFF_FFFF) as u32;
        let running = oracle.status(xmin) == XidStatus::InProgress;
        spec_probe(entry, running)
    }

    /// Completes or aborts a speculative insert (`sift_tbl_rowlock_spec_done`).
    pub fn finish_staged(&self, key: RowLockKey, succeeded: bool) -> bool {
        let si = rowlock_stripe_of(&key);
        if self.stripe_empty(si) {
            return false;
        }
        let tag = rowlock_tag(&key);
        let mut st = self.stripes[si]
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut need_flush = false;
        let mut remove = false;
        if let Some(entry) = st.find_mut(&key, tag) {
            if succeeded {
                need_flush = spec_succeeded(entry);
            } else {
                spec_aborted(entry);
                remove = entry.is_idle();
            }
        }
        if remove {
            let _ = st.remove_key(&key, tag);
            self.total_n[si].store(st.total_len() as u32, Ordering::Release);
        }
        need_flush
    }

    /// Clears `STAGED_INSERT` after the stage has been flushed to parts.
    pub fn mark_staged_flushed(&self, key: RowLockKey) {
        let si = rowlock_stripe_of(&key);
        if self.stripe_empty(si) {
            return;
        }
        let tag = rowlock_tag(&key);
        let mut st = self.stripes[si]
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut remove = false;
        if let Some(entry) = st.find_mut(&key, tag) {
            spec_flushed(entry);
            remove = entry.is_idle();
        }
        if remove {
            let _ = st.remove_key(&key, tag);
            self.total_n[si].store(st.total_len() as u32, Ordering::Release);
        }
    }

    /// Peeks system-column lock/delta info (`sift_tbl_rowlock_peek`).
    pub fn peek(&self, key: RowLockKey) -> RowLockPeek {
        let si = rowlock_stripe_of(&key);
        if self.stripe_empty(si) {
            return RowLockPeek::default();
        }
        let tag = rowlock_tag(&key);
        let st = self.stripes[si]
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(e) = st.find_ref(&key, tag) else {
            return RowLockPeek::default();
        };
        let mut out = RowLockPeek::default();
        if !e.unheld() {
            out.locker = e.first_locker();
        } else if (e.flags & SIFT_ROWLOCK_LAST_LOCKER) != 0 {
            out.locker = (e.updater_fxid & 0xFFFF_FFFF) as u32;
        }
        if (e.flags & SIFT_ROWLOCK_COL_DELTA) != 0 && (e.flags & SIFT_ROWLOCK_COMMITTED_UPD) == 0 {
            out.delta_xid = (e.updater_fxid & 0xFFFF_FFFF) as u32;
            out.delta_cid = e.updater_cid;
        }
        out
    }

    /// Clears `LAST_LOCKER` entries for `locator` during `VACUUM FREEZE`
    /// (`sift_tbl_rowlock_clear_lockers`).
    pub fn clear_lockers(&self, locator: RelFileLocator) {
        for si in 0..SIFT_ROWLOCK_PARTITIONS {
            if self.stripe_empty(si) {
                continue;
            }
            let mut st = self.stripes[si]
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.sweep(|e| {
                if e.key.locator == locator && (e.flags & SIFT_ROWLOCK_LAST_LOCKER) != 0 {
                    e.flags &= !SIFT_ROWLOCK_LAST_LOCKER;
                    e.updater_fxid = INVALID_FULL_XID;
                    return e.is_idle();
                }
                false
            });
            self.total_n[si].store(st.total_len() as u32, Ordering::Release);
        }
    }

    /// Prunes ended `MultiXactId` overflows and computes the oldest live `MultiXactId`
    /// for `VACUUM` (`sift_tbl_rowlock_vacuum_mxid`).
    pub fn vacuum_mxid<O: XidOracle + ?Sized>(
        &self,
        locator: RelFileLocator,
        oldest_mxact: u32,
        oracle: &O,
    ) -> u32 {
        let mut min_mx = oldest_mxact;
        for si in 0..SIFT_ROWLOCK_PARTITIONS {
            if self.stripe_empty(si) {
                continue;
            }
            let mut st = self.stripes[si]
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.sweep(|e| {
                if e.key.locator == locator && e.overflow_mxid != 0 {
                    match self.mxids.prune_ended(e.overflow_mxid, oracle) {
                        Some(live_mx) => {
                            e.overflow_mxid = live_mx;
                            if live_mx < min_mx {
                                min_mx = live_mx;
                            }
                        }
                        None => {
                            e.overflow_mxid = 0;
                        }
                    }
                    return e.is_idle();
                }
                false
            });
            self.total_n[si].store(st.total_len() as u32, Ordering::Release);
        }
        min_mx
    }

    /// Sweeps committed update entries older than `horizon_fxid` (`sift_rowlock_sweep`).
    pub fn sweep_committed(&self, horizon_fxid: u64) -> usize {
        let mut removed = 0usize;
        for si in 0..SIFT_ROWLOCK_PARTITIONS {
            if self.stripe_empty(si) {
                continue;
            }
            let kept = self.kept[si].load(Ordering::Acquire);
            if kept != 0 && kept >= horizon_fxid {
                continue;
            }
            let mut st = self.stripes[si]
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let before = st.total_len();
            let mut min_kept = 0u64;
            st.sweep(|e| {
                if e.unheld()
                    && (e.flags & SIFT_ROWLOCK_COMMITTED_UPD) != 0
                    && e.updater_fxid < horizon_fxid
                {
                    return true;
                }
                if (e.flags & SIFT_ROWLOCK_COMMITTED_UPD) != 0
                    && e.updater_fxid != 0
                    && (min_kept == 0 || e.updater_fxid < min_kept)
                {
                    min_kept = e.updater_fxid;
                }
                false
            });
            let after = st.total_len();
            removed += before.saturating_sub(after);
            self.kept[si].store(min_kept, Ordering::Release);
            self.total_n[si].store(after as u32, Ordering::Release);
        }
        removed
    }

    /// Drops all entries belonging to `locator` (on relation drop/truncate).
    pub fn drop_rel(&self, locator: RelFileLocator) {
        for si in 0..SIFT_ROWLOCK_PARTITIONS {
            if self.stripe_empty(si) {
                continue;
            }
            let mut st = self.stripes[si]
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.sweep(|e| e.key.locator == locator);
            self.total_n[si].store(st.total_len() as u32, Ordering::Release);
        }
    }

    /// Promotes a subtransaction's inline holders to `parent_subxid` (on subxact commit).
    pub fn promote_subxact(&self, key: RowLockKey, xid: u32, subxid: u32, parent_subxid: u32) {
        let si = rowlock_stripe_of(&key);
        if self.stripe_empty(si) {
            return;
        }
        let tag = rowlock_tag(&key);
        let mut st = self.stripes[si]
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(e) = st.find_mut(&key, tag) {
            for i in 0..usize::from(e.nholders) {
                if e.holders[i].xid == xid && e.holders[i].subxid == subxid {
                    e.holders[i].subxid = parent_subxid;
                }
            }
        }
    }

    /// Placeholder helper keeping `INVALID_SUBXID` referenced cleanly.
    #[inline]
    pub const fn top_subxid() -> u32 {
        INVALID_SUBXID
    }
}
