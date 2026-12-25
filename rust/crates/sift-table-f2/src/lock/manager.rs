//! Per-transaction touched-row tracker & sorted spill (`touched.c`, `spill.c`),
//! 2PC lock durability (`2pc.{h,c}`), and unified 3-tier [`RowLockManager`].

use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

use sift_f2_l0::XidOracle;
use sift_shm::RelFileLocator;

use crate::lock::esc::{
    CoarseLockManager, FastIntentTable, SIFT_ESC_PART_ALL, SIFT_ROWLOCK_ESCALATE_AT,
    SIFT_ROWLOCK_PART_TO_REL_AT, esc_coarse_modes, esc_intent_modes,
};
use crate::lock::table::RowLockTable;
use crate::lock::tier1::{LockAcquireResult, LockTupleMode, LockWaitPolicy, RowLockKey};
use crate::row::{TmFailureData, TmResult};

/// One Tier 1 row touched by a transaction (`SiftTouched`).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct TouchedRow {
    pub key: RowLockKey,
    pub part_id: u64,
    pub xid: u32,
    pub subxid: u32,
    pub mode: LockTupleMode,
}

/// Tracks Tier 1 rows touched by a transaction with automatic sorted-run spill
/// when in-memory capacity is exceeded (`touched.c` + `spill.c`).
#[derive(Clone, Debug)]
pub struct TouchedTracker {
    spill_cap: usize,
    in_mem: Vec<TouchedRow>,
    spill_runs: Vec<Vec<TouchedRow>>,
    part_counts: HashMap<(RelFileLocator, u64), usize>,
    escalated_parts: HashMap<RelFileLocator, Vec<u64>>,
}

impl Default for TouchedTracker {
    fn default() -> Self {
        Self::new(SIFT_ROWLOCK_ESCALATE_AT)
    }
}

impl TouchedTracker {
    pub fn new(spill_cap: usize) -> Self {
        Self {
            spill_cap: spill_cap.max(64),
            in_mem: Vec::new(),
            spill_runs: Vec::new(),
            part_counts: HashMap::new(),
            escalated_parts: HashMap::new(),
        }
    }

    pub fn record(&mut self, row: TouchedRow) -> usize {
        if let Some(existing) = self
            .in_mem
            .iter_mut()
            .find(|r| r.key == row.key && r.xid == row.xid && r.subxid == row.subxid)
        {
            if row.mode > existing.mode {
                existing.mode = row.mode;
            }
            return *self
                .part_counts
                .get(&(row.key.locator, row.part_id))
                .unwrap_or(&0);
        }
        self.in_mem.push(row);
        if self.in_mem.len() >= self.spill_cap {
            self.spill_now();
        }
        let cnt = self
            .part_counts
            .entry((row.key.locator, row.part_id))
            .or_insert(0);
        *cnt += 1;
        *cnt
    }

    fn spill_now(&mut self) {
        let mut run = core::mem::take(&mut self.in_mem);
        run.sort_unstable();
        self.spill_runs.push(run);
    }

    pub fn spill_run_count(&self) -> usize {
        self.spill_runs.len()
    }

    pub fn note_escalated_part(&mut self, locator: RelFileLocator, part_id: u64) -> usize {
        let list = self.escalated_parts.entry(locator).or_default();
        if !list.contains(&part_id) {
            list.push(part_id);
        }
        list.len()
    }

    fn drain_matching(&mut self, mut pred: impl FnMut(&TouchedRow) -> bool) -> Vec<TouchedRow> {
        let mut drained = Vec::new();
        let mut split_vec = |vec: &mut Vec<TouchedRow>| {
            let mut keep = Vec::new();
            for r in vec.drain(..) {
                if pred(&r) {
                    drained.push(r);
                } else {
                    keep.push(r);
                }
            }
            *vec = keep;
        };
        split_vec(&mut self.in_mem);
        for run in &mut self.spill_runs {
            split_vec(run);
        }
        self.spill_runs.retain(|r| !r.is_empty());
        drained
    }

    /// Drains all touched rows matching `(locator, part_id)` (or all partitions if `part_id == 0`).
    pub fn drain_partition(&mut self, locator: RelFileLocator, part_id: u64) -> Vec<TouchedRow> {
        let drained = self.drain_matching(|r| {
            r.key.locator == locator && (part_id == SIFT_ESC_PART_ALL || r.part_id == part_id)
        });
        if part_id == SIFT_ESC_PART_ALL {
            self.part_counts.retain(|&(loc, _), _| loc != locator);
        } else {
            self.part_counts.remove(&(locator, part_id));
        }
        drained
    }

    pub fn drain_subxact(&mut self, subxid: u32) -> Vec<TouchedRow> {
        self.drain_matching(|r| r.subxid == subxid)
    }

    pub fn promote_subxact(&mut self, subxid: u32, parent_subxid: u32) -> Vec<TouchedRow> {
        let mut promoted = Vec::new();
        for r in &mut self.in_mem {
            if r.subxid == subxid {
                r.subxid = parent_subxid;
                promoted.push(*r);
            }
        }
        for run in &mut self.spill_runs {
            for r in run {
                if r.subxid == subxid {
                    r.subxid = parent_subxid;
                    promoted.push(*r);
                }
            }
        }
        promoted
    }

    pub fn drain_all(&mut self) -> Vec<TouchedRow> {
        let mut all = core::mem::take(&mut self.in_mem);
        for mut run in self.spill_runs.drain(..) {
            all.append(&mut run);
        }
        self.part_counts.clear();
        self.escalated_parts.clear();
        all
    }
}

// ---------------------------------------------------------------------------
// 2PC Durable Row Lock Registry (`2pc.{h,c}`)
// ---------------------------------------------------------------------------

type PreparedLockEntry = (u32, Vec<(RowLockKey, LockTupleMode)>);

/// Durable 2PC lock table holding prepared transactions' row locks across crashes.
#[derive(Debug)]
pub struct TwoPcLockManager {
    prepared_epoch: AtomicU32,
    /// `gid -> (xid, locks)`
    prepared: Mutex<BTreeMap<String, PreparedLockEntry>>,
}

impl Default for TwoPcLockManager {
    fn default() -> Self {
        Self::new()
    }
}

impl TwoPcLockManager {
    pub fn new() -> Self {
        Self {
            prepared_epoch: AtomicU32::new(0),
            prepared: Mutex::new(BTreeMap::new()),
        }
    }

    #[inline]
    pub fn epoch(&self) -> u32 {
        self.prepared_epoch.load(Ordering::Acquire)
    }

    pub fn prepare(
        &self,
        gid: impl Into<String>,
        xid: u32,
        locks: Vec<(RowLockKey, LockTupleMode)>,
    ) {
        let mut guard = self
            .prepared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(gid.into(), (xid, locks));
        self.prepared_epoch.fetch_add(1, Ordering::AcqRel);
    }

    pub fn finish(&self, gid: &str) -> Option<(u32, Vec<(RowLockKey, LockTupleMode)>)> {
        let mut guard = self
            .prepared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let removed = guard.remove(gid);
        if removed.is_some() {
            self.prepared_epoch.fetch_add(1, Ordering::AcqRel);
        }
        removed
    }

    pub fn probe(
        &self,
        key: RowLockKey,
        requester_xid: u32,
        mode: LockTupleMode,
    ) -> Result<(), u32> {
        let guard = self
            .prepared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (pxid, locks) in guard.values() {
            if *pxid == requester_xid {
                continue;
            }
            for &(lk, lm) in locks {
                if lk == key && lm.conflicts_with(mode) {
                    return Err(*pxid);
                }
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Unified 3-Tier Row Lock Manager
// ---------------------------------------------------------------------------

/// Complete 3-tier SHM Row Lock Manager coordinating Tier 1 (256-stripe +
/// overflow + MultiXact), Tier 1.5 (`FastIntentTable`), Tier 2A/2B
/// (`CoarseLockManager`), per-transaction `TouchedTracker`, and 2PC durability.
#[derive(Debug)]
pub struct RowLockManager {
    pub tier1: RowLockTable,
    pub fast_intent: FastIntentTable,
    pub coarse: CoarseLockManager,
    pub two_pc: TwoPcLockManager,
    pub escalate_at: usize,
    pub part_to_rel_at: usize,
    txns: Mutex<HashMap<u32, TouchedTracker>>,
}

impl Default for RowLockManager {
    fn default() -> Self {
        Self::new(SIFT_ROWLOCK_ESCALATE_AT, SIFT_ROWLOCK_PART_TO_REL_AT, 64)
    }
}

impl RowLockManager {
    pub fn new(escalate_at: usize, part_to_rel_at: usize, max_chunks_per_stripe: usize) -> Self {
        Self {
            tier1: RowLockTable::new(max_chunks_per_stripe),
            fast_intent: FastIntentTable::new(),
            coarse: CoarseLockManager::new(),
            two_pc: TwoPcLockManager::new(),
            escalate_at: escalate_at.max(1),
            part_to_rel_at: part_to_rel_at.max(1),
            txns: Mutex::new(HashMap::new()),
        }
    }

    /// Acquires a row lock across all 3 tiers (`sift_tbl_f2_lock_for_modify`).
    #[allow(clippy::too_many_arguments)]
    pub fn lock_row<O: XidOracle + ?Sized>(
        &self,
        locator: RelFileLocator,
        part_id: u64,
        tid: u64,
        xid: u32,
        subxid: u32,
        mode: LockTupleMode,
        wait_policy: LockWaitPolicy,
        oracle: &O,
    ) -> (TmResult, TmFailureData) {
        let key = RowLockKey::new(locator, tid);
        let mut tmfd = TmFailureData {
            ctid: tid,
            ..TmFailureData::default()
        };

        // 1. Check 2PC prepared locks if any exist.
        if self.two_pc.epoch() != 0
            && let Err(pxid) = self.two_pc.probe(key, xid, mode)
        {
            tmfd.xmax = pxid;
            return (conflict_result(wait_policy), tmfd);
        }

        // 2. If already covered by a coarse Tier 2A/2B lock held by `xid`, done!
        if self.coarse.holds_coarse(locator, part_id, xid, mode) {
            return (TmResult::Ok, tmfd);
        }

        // 3. Check conflict against other transactions' coarse locks.
        let intent = esc_intent_modes(mode);
        if let Some(cx) = self
            .coarse
            .find_conflict(locator, part_id, xid, intent, oracle)
        {
            tmfd.xmax = cx;
            return (conflict_result(wait_policy), tmfd);
        }

        // 4. Record Tier 1.5 fast intention when no coarse lock is active in the stripe.
        if !self.coarse.coarse_active_in_stripe(locator, part_id) {
            self.fast_intent.record(locator, part_id, xid, mode);
        }

        // 5. Acquire Tier 1 row entry.
        let res = self.tier1.acquire(key, xid, subxid, mode, oracle);
        if res.stripe_full {
            // Escalate partition immediately when Tier 1 stripe arena is full.
            return self.escalate_partition(
                locator,
                part_id,
                xid,
                subxid,
                mode,
                wait_policy,
                oracle,
            );
        }
        if res.result != TmResult::Ok {
            tmfd.xmax = res.conflict_xid;
            tmfd.cmax = res.cid;
            if res.updated_tid != 0 {
                tmfd.ctid = res.updated_tid;
            }
            let mapped = if res.result == TmResult::BeingModified {
                conflict_result(wait_policy)
            } else {
                res.result
            };
            return (mapped, tmfd);
        }

        // 6. Track touched row and escalate to Tier 2A/2B if threshold crossed.
        let part_row_count = {
            let mut txns = self
                .txns
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let tracker = txns
                .entry(xid)
                .or_insert_with(|| TouchedTracker::new(self.escalate_at.saturating_mul(2)));
            tracker.record(TouchedRow {
                key,
                part_id,
                xid,
                subxid,
                mode,
            })
        };
        if part_row_count >= self.escalate_at {
            let (esc_res, esc_tmfd) =
                self.escalate_partition(locator, part_id, xid, subxid, mode, wait_policy, oracle);
            if esc_res == TmResult::Ok {
                return (TmResult::Ok, esc_tmfd);
            }
            // NOWAIT/SKIP may continue row-by-row when partition lock is refused.
            if wait_policy != LockWaitPolicy::Block {
                return (TmResult::Ok, tmfd);
            }
            return (esc_res, esc_tmfd);
        }

        (TmResult::Ok, tmfd)
    }

    /// Escalates `(locator, part_id)` to Tier 2A (and relation Tier 2B once
    /// `part_to_rel_at` partitions are held), releasing individual Tier 1 entries.
    #[allow(clippy::too_many_arguments)]
    pub fn escalate_partition<O: XidOracle + ?Sized>(
        &self,
        locator: RelFileLocator,
        part_id: u64,
        xid: u32,
        subxid: u32,
        mode: LockTupleMode,
        wait_policy: LockWaitPolicy,
        oracle: &O,
    ) -> (TmResult, TmFailureData) {
        let mut tmfd = TmFailureData::default();
        let want = esc_coarse_modes(mode);
        if let Some(cx) = self
            .fast_intent
            .find_conflict(locator, part_id, xid, want, oracle)
        {
            tmfd.xmax = cx;
            return (conflict_result(wait_policy), tmfd);
        }
        if let Err(cx) = self
            .coarse
            .acquire_coarse(locator, part_id, xid, subxid, mode, oracle)
        {
            tmfd.xmax = cx;
            return (conflict_result(wait_policy), tmfd);
        }

        // Release Tier 1 entries for this partition and check Tier 2B relation escalation.
        let (released, esc_parts_count) = {
            let mut txns = self
                .txns
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let tracker = txns.entry(xid).or_default();
            let drained = tracker.drain_partition(locator, part_id);
            let nparts = tracker.note_escalated_part(locator, part_id);
            (drained, nparts)
        };
        for r in released {
            self.tier1.release_key(r.key, xid, Some(r.subxid), false);
        }

        if part_id != SIFT_ESC_PART_ALL
            && esc_parts_count >= self.part_to_rel_at
            && self
                .fast_intent
                .find_conflict(locator, SIFT_ESC_PART_ALL, xid, want, oracle)
                .is_none()
            && self
                .coarse
                .acquire_coarse(locator, SIFT_ESC_PART_ALL, xid, subxid, mode, oracle)
                .is_ok()
        {
            let rel_released = {
                let mut txns = self
                    .txns
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                txns.entry(xid)
                    .or_default()
                    .drain_partition(locator, SIFT_ESC_PART_ALL)
            };
            for r in rel_released {
                self.tier1.release_key(r.key, xid, Some(r.subxid), false);
            }
        }
        (TmResult::Ok, tmfd)
    }

    /// Commits or aborts transaction `xid`, settling all Tier 1/1.5/2 locks.
    pub fn end_xact(&self, xid: u32, committed: bool) {
        let rows = {
            let mut txns = self
                .txns
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            txns.remove(&xid)
                .map_or_else(Vec::new, |mut t| t.drain_all())
        };
        for r in rows {
            self.tier1.release_key(r.key, xid, None, committed);
        }
        self.fast_intent.release_xid(xid);
        self.coarse.release_xid(xid);
    }

    /// Rolls back subtransaction `subxid` of `xid`.
    pub fn abort_subxact(&self, xid: u32, subxid: u32) {
        let rows = {
            let mut txns = self
                .txns
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            txns.get_mut(&xid)
                .map_or_else(Vec::new, |t| t.drain_subxact(subxid))
        };
        for r in rows {
            self.tier1.release_key(r.key, xid, Some(subxid), false);
        }
    }

    /// Promotes subtransaction `subxid` to `parent_subxid`.
    pub fn promote_subxact(&self, xid: u32, subxid: u32, parent_subxid: u32) {
        let rows = {
            let mut txns = self
                .txns
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            txns.get_mut(&xid)
                .map_or_else(Vec::new, |t| t.promote_subxact(subxid, parent_subxid))
        };
        for r in rows {
            self.tier1
                .promote_subxact(r.key, xid, subxid, parent_subxid);
        }
    }

    /// `PREPARE TRANSACTION gid`: converts volatile Tier 1 entries into durable
    /// 2PC locks and marks coarse holders prepared (`sift_lock_2pc_prepare_row`).
    pub fn prepare_xact(&self, gid: impl Into<String>, xid: u32) {
        let rows = {
            let mut txns = self
                .txns
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            txns.remove(&xid)
                .map_or_else(Vec::new, |mut t| t.drain_all())
        };
        let mut locks = Vec::with_capacity(rows.len());
        for r in rows {
            self.tier1.mark_prepared(r.key);
            locks.push((r.key, r.mode));
        }
        self.coarse.mark_prepared(xid);
        self.fast_intent.release_xid(xid);
        self.two_pc.prepare(gid, xid, locks);
    }

    /// `COMMIT PREPARED` or `ROLLBACK PREPARED` for `gid`.
    pub fn finish_prepared(&self, gid: &str, committed: bool) -> bool {
        let Some((xid, locks)) = self.two_pc.finish(gid) else {
            return false;
        };
        for (key, _) in locks {
            self.tier1.release_key(key, xid, None, committed);
        }
        self.coarse.release_xid(xid);
        true
    }

    /// Returns the number of Tier 1 spill runs recorded for `xid`.
    pub fn spill_runs_of(&self, xid: u32) -> usize {
        let txns = self
            .txns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        txns.get(&xid).map_or(0, TouchedTracker::spill_run_count)
    }

    /// Direct Tier 1 acquire proxy used by low-level tests and callers.
    pub fn acquire_tier1<O: XidOracle + ?Sized>(
        &self,
        key: RowLockKey,
        xid: u32,
        subxid: u32,
        mode: LockTupleMode,
        oracle: &O,
    ) -> LockAcquireResult {
        self.tier1.acquire(key, xid, subxid, mode, oracle)
    }
}

#[inline]
const fn conflict_result(policy: LockWaitPolicy) -> TmResult {
    match policy {
        LockWaitPolicy::Block => TmResult::BeingModified,
        LockWaitPolicy::Skip | LockWaitPolicy::Error => TmResult::WouldBlock,
    }
}
