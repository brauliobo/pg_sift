//! 65536-slot 4-tier (`P0..P3`) maintenance scheduler facade (`src/core/maint/sched.c`).

pub mod heaps;
pub mod pick;
pub mod queue;
pub mod reap;
pub mod tail;

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use sift_shm::{LEVEL_MAINT_SCHED, LEVEL_NONE, LockToken, Oid, ShmLock, fmix32};

use crate::horizon::StandbyHorizonRing;
use crate::inspect::{MaintRow, MaintStatus, RelState};
use crate::sched::heaps::SlotKey;
use crate::sched::pick::{can_borrow_fast, cold_claims, defer_starved, is_derived_incr, pick_slot};
use crate::sched::queue::slot_is_building_fast;
use crate::sched::reap::choose_kick_pool;
use crate::step_fsm::kind_backoff_us;
use crate::types::{
    CleanStamp, EnqResult, FAIR_EVERY, MAINT_BUSY_US, MAINT_DEFER_US, MAINT_HEAT_SLOTS,
    MAINT_REL_HOLDS_CAP, MAINT_SLOTS, MAX_WORKERS, MaintClaim, MaintCursor, MaintHost, MaintKind,
    MaintLive, MaintPhase, MaintReq, PacerTier, RelHold, SIFT_REFRESH_BUILDING_FAST,
    SIFT_REFRESH_BUILDING_SCOPE, SkipReason, SlotState, StepOutcome, TailCursor, fast_reserve,
    request_score, score_for_tier,
};
use crate::wal_budget::WalRateBucket;

pub use heaps::HeapKind;
pub use pick::{DeferDbs, MaintAdmission, PickMode};
pub use queue::MaintQueueState;
pub use tail::{CleanStampStore, TailCursorStore};

/// 65536-slot 4-tier (`P0..P3`) maintenance scheduler built over `sift-shm`.
#[derive(Debug)]
pub struct MaintScheduler {
    pub(crate) state: ShmLock<MaintQueueState, LEVEL_MAINT_SCHED>,
    pub(crate) active_workers: AtomicU32,
    max_workers: AtomicU32,
    heat: Vec<AtomicU32>,
    heat_decayed_us: AtomicU64,
    horizon: StandbyHorizonRing,
    wal_bucket: WalRateBucket,
}

impl MaintScheduler {
    /// Construct a scheduler with the standard `MAINT_SLOTS` (65,536) capacity.
    pub fn new(max_workers: usize, naptime_ms: u32) -> Self {
        Self::with_capacity(MAINT_SLOTS, max_workers, naptime_ms)
    }

    /// Construct a scheduler with custom slot capacity (`1..=65536`).
    pub fn with_capacity(max_slots: usize, max_workers: usize, naptime_ms: u32) -> Self {
        let mut heat = Vec::with_capacity(MAINT_HEAT_SLOTS);
        for _ in 0..MAINT_HEAT_SLOTS {
            heat.push(AtomicU32::new(0));
        }
        Self {
            state: ShmLock::new(MaintQueueState::new(max_slots, naptime_ms), 0),
            active_workers: AtomicU32::new(0),
            max_workers: AtomicU32::new(max_workers.min(MAX_WORKERS) as u32),
            heat,
            heat_decayed_us: AtomicU64::new(0),
            horizon: StandbyHorizonRing::new(),
            wal_bucket: WalRateBucket::new(),
        }
    }

    #[inline]
    pub fn max_workers(&self) -> usize {
        self.max_workers.load(Ordering::Acquire) as usize
    }

    #[inline]
    pub fn active_workers(&self) -> u32 {
        self.active_workers.load(Ordering::Acquire)
    }

    #[inline]
    pub fn horizon(&self) -> &StandbyHorizonRing {
        &self.horizon
    }

    #[inline]
    pub fn wal_bucket(&self) -> &WalRateBucket {
        &self.wal_bucket
    }

    pub fn set_limits(&self, max_workers: usize, naptime_ms: u32, tok: &mut LockToken<LEVEL_NONE>) {
        self.max_workers
            .store(max_workers.min(MAX_WORKERS) as u32, Ordering::Release);
        let (mut st, _) = self.state.write(tok);
        st.naptime_ms = naptime_ms.max(1);
    }

    pub fn set_max_derived_workers(&self, max_derived: u32, tok: &mut LockToken<LEVEL_NONE>) {
        let (mut st, _) = self.state.write(tok);
        st.max_derived_workers = max_derived;
    }

    pub fn naptime_ms(&self, tok: &LockToken<LEVEL_NONE>) -> u32 {
        let (st, _) = self.state.read(tok);
        st.naptime_ms
    }

    /// Record relation read heat (scales P1 urgency).
    pub fn note_heat(&self, rel: Oid) {
        let idx = (fmix32(rel) as usize) % MAINT_HEAT_SLOTS;
        self.heat[idx].fetch_add(1, Ordering::Relaxed);
    }

    pub fn heat(&self, rel: Oid) -> u32 {
        let idx = (fmix32(rel) as usize) % MAINT_HEAT_SLOTS;
        self.heat[idx].load(Ordering::Relaxed)
    }

    /// Decay all relation heat buckets by half per elapsed naptime.
    pub fn decay_heat_if_due(&self, now_us: i64, naptime_ms: u32) {
        let prev = self.heat_decayed_us.load(Ordering::Relaxed);
        let nap_us = u64::from(naptime_ms.max(1)) * 1_000;
        let now_u64 = now_us.max(0) as u64;
        let naps = now_u64.saturating_sub(prev) / nap_us;
        if naps == 0
            || self
                .heat_decayed_us
                .compare_exchange(prev, now_u64, Ordering::AcqRel, Ordering::Relaxed)
                .is_err()
        {
            return;
        }
        let shift = naps.min(31) as u32;
        for h in &self.heat {
            let cur = h.load(Ordering::Relaxed);
            h.store(cur >> shift, Ordering::Relaxed);
        }
    }

    /// Enqueue a maintenance request (coalescing, upgrading, or evicting as needed).
    pub fn enqueue(
        &self,
        host: &dyn MaintHost,
        req: &MaintReq,
        tok: &mut LockToken<LEVEL_NONE>,
    ) -> EnqResult {
        let now = host.now_us();
        let tier = req.effective_tier();
        let rel_heat = self.heat(req.rel);
        let score = request_score(req.kind, tier, req.urgency, rel_heat);
        let (mut st, _) = self.state.write(tok);
        st.req_seq = st.req_seq.wrapping_add(1);
        let seq = st.req_seq;
        st.enqueue_locked(req, tier, score, now, seq)
    }

    /// Claim the best runnable slot for `db` (`0` = any database).
    ///
    /// Enforces `FAIR_EVERY = 16` anti-starvation, fast-pool reservation for cold claims,
    /// derived incremental borrowing, and optional pacer `defer_cold` checks (unlocked).
    pub fn claim(
        &self,
        host: &dyn MaintHost,
        db: Oid,
        allow_cold: bool,
        pace: bool,
        tok: &mut LockToken<LEVEL_NONE>,
    ) -> Option<MaintClaim> {
        let now = host.now_us();
        let maxw = self.max_workers();
        let mut defer = DeferDbs::new(0);

        loop {
            let (cand_opt, cand_db_to_check) = {
                let (mut st, _) = self.state.write(tok);
                if pace && (maxw == 0 || st.claimed.len() >= maxw) {
                    return None;
                }
                let idx =
                    Self::pick_for_claim(&st, db, allow_cold, maxw, now, pace.then_some(&defer))?;
                let s = &st.slots[idx];
                if pace && s.is_cold() && !defer_starved(s.first_due, now) {
                    (None, Some(s.db))
                } else {
                    let claim = Self::finalize_claim_locked(&mut st, host, idx, maxw, now);
                    let drained = Self::tier_drained(&st, claim.db, claim.tier);
                    (Some((claim, drained)), None)
                }
            };

            if let Some((claim, tier_drained)) = cand_opt {
                if tier_drained {
                    host.clear_starved(claim.tier, claim.db, now);
                }
                return Some(claim);
            }
            if let Some(cand_db) = cand_db_to_check {
                if host.defer_cold(cand_db) {
                    defer.add(cand_db);
                } else {
                    let (mut st, _) = self.state.write(tok);
                    let idx = Self::pick_for_claim(&st, db, allow_cold, maxw, now, Some(&defer))?;
                    if !st.slots[idx].is_cold()
                        || st.slots[idx].db == cand_db
                        || defer_starved(st.slots[idx].first_due, now)
                    {
                        let claim = Self::finalize_claim_locked(&mut st, host, idx, maxw, now);
                        let drained = Self::tier_drained(&st, claim.db, claim.tier);
                        drop(st);
                        if drained {
                            host.clear_starved(claim.tier, claim.db, now);
                        }
                        return Some(claim);
                    }
                }
            }
        }
    }

    fn pick_for_claim(
        st: &MaintQueueState,
        db: Oid,
        allow_cold: bool,
        maxw: usize,
        now: i64,
        defer: Option<&DeferDbs>,
    ) -> Option<usize> {
        let reserve = fast_reserve(maxw);
        let cold_cap_hit = maxw >= 2 && cold_claims(st) >= maxw.saturating_sub(reserve);
        let cold = allow_cold && !cold_cap_hit;
        let borrow_incr = allow_cold
            && cold_cap_hit
            && st.max_derived_workers > 0
            && can_borrow_fast(st, maxw, now);
        let fair = (st.claim_seq.wrapping_add(1)).is_multiple_of(FAIR_EVERY);
        let mode = if fair { PickMode::Fair } else { PickMode::Best };
        pick_slot(st, db, cold, borrow_incr, now, mode, defer)
    }

    fn tier_drained(st: &MaintQueueState, db: Oid, tier: PacerTier) -> bool {
        st.queued_tier[tier.index()] == 0
            || st
                .index
                .db_dir
                .get(&db)
                .is_none_or(|d| d.tier_count[tier.index()] == 0)
    }

    fn finalize_claim_locked(
        st: &mut MaintQueueState,
        host: &dyn MaintHost,
        idx: usize,
        maxw: usize,
        now: i64,
    ) -> MaintClaim {
        st.dequeue_slot(idx);
        st.next_gen = st.next_gen.wrapping_add(1);
        let claim_gen = st.next_gen;
        let is_incr = is_derived_incr(st, &st.slots[idx]);
        let tier = st.slots[idx].tier;
        let pool = choose_kick_pool(st, tier, is_incr, maxw, now);

        let pos = st.claimed.len() as u16;
        let s = &mut st.slots[idx];
        s.state = SlotState::Claimed;
        s.pid = host.self_pid();
        s.claim_gen = claim_gen;
        s.claimed_at = now;
        s.phase = MaintPhase::Scan;
        s.last_skip = SkipReason::None;
        s.not_before = 0;
        s.unsettled_horizon = 0;
        s.active_pos = pos;
        s.tally.claims = s.tally.claims.saturating_add(1);

        let claim = MaintClaim {
            slot: idx,
            claim_gen,
            db: s.db,
            rel: s.rel,
            kind: s.kind,
            tier: s.tier,
            part_id: s.part_id,
            score: s.score,
            failures: s.failures,
            crashes: s.crashes,
            enqueued_at: s.enqueued_at,
            prepared_xid: s.prepared_xid,
            cursor: s.cursor,
            prior_done: s.done,
            prior_total: s.total,
            prior_bytes_written: s.bytes_written,
            quanta: s.quanta,
            first_due: s.first_due,
            refresh_flags: s.refresh_flags,
        };
        st.claimed.push(idx as u16);
        st.live.push(MaintLive {
            pool,
            ..MaintLive::default()
        });
        st.claim_seq = st.claim_seq.wrapping_add(1);
        st.stats.claimed += 1;
        claim
    }

    /// Record live step progress for an active claim.
    pub fn progress(
        &self,
        claim: &MaintClaim,
        phase: MaintPhase,
        live: MaintLive,
        tok: &mut LockToken<LEVEL_NONE>,
    ) {
        let (mut st, _) = self.state.write(tok);
        let active_pos = {
            let s = &mut st.slots[claim.slot];
            if s.state == SlotState::Claimed && s.claim_gen == claim.claim_gen {
                s.phase = phase;
                Some(s.active_pos as usize)
            } else {
                None
            }
        };
        if let Some(pos) = active_pos
            && let Some(lv) = st.live.get_mut(pos)
        {
            let pool = lv.pool;
            *lv = MaintLive { pool, ..live };
        }
    }

    /// Note a skip reason (and optional unsettled horizon) on an active claim before `complete`.
    pub fn note_skip(
        &self,
        claim: &MaintClaim,
        why: SkipReason,
        horizon: u64,
        tok: &mut LockToken<LEVEL_NONE>,
    ) {
        let (mut st, _) = self.state.write(tok);
        let s = &mut st.slots[claim.slot];
        if s.state == SlotState::Claimed && s.claim_gen == claim.claim_gen {
            s.last_skip = why;
            s.unsettled_horizon = horizon;
        }
    }

    /// Save continuation cursor on an active claim (preserving `rewind` if `rerun` was set).
    pub fn set_cursor(
        &self,
        claim: &MaintClaim,
        mut cursor: MaintCursor,
        tok: &mut LockToken<LEVEL_NONE>,
    ) {
        let (mut st, _) = self.state.write(tok);
        let s = &mut st.slots[claim.slot];
        if s.state == SlotState::Claimed && s.claim_gen == claim.claim_gen {
            if s.rerun {
                cursor.coalesce(s.kind, s.part_id);
            }
            s.cursor = cursor;
        }
    }

    /// Complete an active claim with `result` (`sift_maint_complete`).
    pub fn complete(
        &self,
        host: &dyn MaintHost,
        claim: &MaintClaim,
        mut result: StepOutcome,
        tok: &mut LockToken<LEVEL_NONE>,
    ) -> bool {
        let now = host.now_us();
        let pid = host.self_pid();

        let wakes: Vec<i32> = {
            let (mut st, _) = self.state.write(tok);
            let s = &st.slots[claim.slot];
            if s.state != SlotState::Claimed || s.claim_gen != claim.claim_gen || s.pid != pid {
                return false;
            }
            let db = s.db;
            let rel = s.rel;
            let lv = st
                .live
                .get(s.active_pos as usize)
                .copied()
                .unwrap_or_default();
            if matches!(result, StepOutcome::Done | StepOutcome::More) {
                let s = &mut st.slots[claim.slot];
                let cum_done = s.done.saturating_add(lv.done);
                let cum_total = if lv.total > 0 {
                    s.total.max(s.done.saturating_add(lv.total))
                } else {
                    s.total
                };
                s.done = cum_done;
                s.total = if cum_total > 0 {
                    cum_total.max(cum_done)
                } else {
                    0
                };
                s.bytes_written = s.bytes_written.saturating_add(lv.bytes_written);
            }
            st.unclaim_slot(claim.slot);

            let last_skip = st.slots[claim.slot].last_skip;
            if result == StepOutcome::Failed && last_skip.is_transient() {
                result = if last_skip == SkipReason::LockBusy {
                    StepOutcome::Busy
                } else {
                    StepOutcome::Deferred
                };
            }
            st.slots[claim.slot].backed_off =
                matches!(result, StepOutcome::Busy | StepOutcome::Deferred);
            st.slots[claim.slot]
                .tally
                .record_outcome(result as usize, lv.wal_bytes);

            let naptime_ms = st.naptime_ms;
            let (requeue, not_before) = match result {
                StepOutcome::Done | StepOutcome::More => {
                    st.stats.completed += 1;
                    let s = &mut st.slots[claim.slot];
                    s.crashes = 0;
                    s.failures = s.inherited_failures;
                    s.enqueued_at = now;
                    if result == StepOutcome::More {
                        s.quanta = s.quanta.saturating_add(1);
                        if s.kind == MaintKind::DerivedRefresh && s.tier == PacerTier::P2 {
                            s.score = score_for_tier(PacerTier::P2, 0);
                        }
                    } else {
                        s.quanta = 0;
                    }
                    let req_again = result == StepOutcome::More
                        || (s.rerun && s.last_skip != SkipReason::StandbyStream);
                    if result == StepOutcome::Done && req_again {
                        s.tally.reruns = s.tally.reruns.saturating_add(1);
                        s.done = 0;
                        s.total = 0;
                        s.bytes_written = 0;
                        s.first_due = now;
                        if s.kind == MaintKind::DerivedRefresh {
                            s.refresh_flags = 0;
                        }
                    }
                    (req_again, 0)
                }
                StepOutcome::Busy => (true, now.saturating_add(MAINT_BUSY_US)),
                StepOutcome::Deferred => {
                    let delay = if last_skip == SkipReason::PacerOltp {
                        MAINT_BUSY_US
                    } else {
                        MAINT_DEFER_US
                    };
                    (true, now.saturating_add(delay))
                }
                StepOutcome::Failed => {
                    let s = &mut st.slots[claim.slot];
                    s.failures = s.failures.saturating_add(1);
                    let backoff = kind_backoff_us(s.kind, s.failures, naptime_ms);
                    (true, now.saturating_add(backoff))
                }
                StepOutcome::Gone => {
                    st.stats.completed += 1;
                    (false, 0)
                }
            };

            if requeue {
                st.requeue_slot(claim.slot, not_before);
            } else {
                st.free_slot(claim.slot);
            }
            st.requeue_refused();
            st.rel_holds
                .iter()
                .filter(|h| h.db == db && h.rel == rel)
                .map(|h| h.procno)
                .collect()
        };

        for procno in wakes {
            host.wake(procno);
        }
        true
    }

    /// Mark an active or queued `DerivedRefresh` slot as `state=building` so the
    /// scheduler prioritizes `sift_preagg`/`sift_proj` ahead of `sift_scope`
    /// (`sift_maint_note_derived_building`).
    pub fn note_derived_building(
        &self,
        db: Oid,
        rel: Oid,
        is_scope: bool,
        tok: &mut LockToken<LEVEL_NONE>,
    ) {
        let key = SlotKey {
            db,
            rel,
            kind: MaintKind::DerivedRefresh,
            part_id: 0,
            prepared_xid: 0,
        };
        let flag = if is_scope {
            SIFT_REFRESH_BUILDING_SCOPE
        } else {
            SIFT_REFRESH_BUILDING_FAST
        };
        let (mut st, _) = self.state.write(tok);
        if let Some(&idx_u16) = st.key_index.get(&key) {
            let idx = idx_u16 as usize;
            let was_fast =
                st.slots[idx].state == SlotState::Queued && slot_is_building_fast(&st.slots[idx]);
            st.slots[idx].refresh_flags |= flag;
            if st.slots[idx].state == SlotState::Queued
                && !was_fast
                && slot_is_building_fast(&st.slots[idx])
            {
                st.nqueued_building_fast += 1;
            }
        }
    }

    /// Seed crash/failure counters after crash recovery.
    pub fn seed_crash_counts(
        &self,
        db: Oid,
        rel: Oid,
        kind: MaintKind,
        crashes: u32,
        tok: &mut LockToken<LEVEL_NONE>,
    ) {
        let (mut st, _) = self.state.write(tok);
        for s in &mut st.slots {
            if s.state != SlotState::Free && s.db == db && s.rel == rel && s.kind == kind {
                s.failures = crashes;
                s.crashes = crashes;
                break;
            }
        }
    }

    /// Acquire a foreground VACUUM pause hold on `(db, rel)`.
    pub fn rel_hold_acquire(
        &self,
        db: Oid,
        rel: Oid,
        pid: i32,
        procno: i32,
        tok: &mut LockToken<LEVEL_NONE>,
    ) -> bool {
        let (mut st, _) = self.state.write(tok);
        if let Some(existing) = st
            .rel_holds
            .iter_mut()
            .find(|h| h.db == db && h.rel == rel && h.pid == pid)
        {
            existing.count = existing.count.saturating_add(1);
            return true;
        }
        if st.rel_holds.len() >= MAINT_REL_HOLDS_CAP {
            return false;
        }
        st.rel_holds.push(RelHold {
            db,
            rel,
            pid,
            procno,
            count: 1,
        });
        true
    }

    /// Release a foreground VACUUM pause hold on `(db, rel)`.
    pub fn rel_hold_release(&self, db: Oid, rel: Oid, pid: i32, tok: &mut LockToken<LEVEL_NONE>) {
        let (mut st, _) = self.state.write(tok);
        if let Some(pos) = st
            .rel_holds
            .iter()
            .position(|h| h.db == db && h.rel == rel && h.pid == pid)
        {
            st.rel_holds[pos].count = st.rel_holds[pos].count.saturating_sub(1);
            if st.rel_holds[pos].count == 0 {
                st.rel_holds.swap_remove(pos);
            }
        }
    }

    /// Purge all queued slots and tail cursors belonging to `(db, rel)`.
    pub fn purge_rel(&self, db: Oid, rel: Oid, tok: &mut LockToken<LEVEL_NONE>) -> usize {
        let (mut st, _) = self.state.write(tok);
        let to_drop: Vec<usize> = st
            .index
            .rel_map
            .get(&(db, rel))
            .map(|l| l.iter().copied().map(usize::from).collect())
            .unwrap_or_default();
        let n = to_drop.len();
        for idx in to_drop {
            if st.slots[idx].state == SlotState::Queued {
                st.dequeue_slot(idx);
                st.free_slot(idx);
            }
        }
        st.refused.retain(|f| !(f.req.db == db && f.req.rel == rel));
        st.tail_cursors.purge_rel(db, rel);
        st.requeue_refused();
        n
    }

    /// Purge all queued slots, DB state, tail cursors, and clean stamps for `db`.
    pub fn purge_db(&self, db: Oid, tok: &mut LockToken<LEVEL_NONE>) -> usize {
        let (mut st, _) = self.state.write(tok);
        let to_drop: Vec<usize> = st
            .index
            .db_dir
            .get(&db)
            .map(|d| d.slots.iter().copied().map(usize::from).collect())
            .unwrap_or_default();
        let n = to_drop.len();
        for idx in to_drop {
            if st.slots[idx].state == SlotState::Queued {
                st.dequeue_slot(idx);
                st.free_slot(idx);
            }
        }
        st.db_states.remove(&db);
        st.refused.retain(|f| f.req.db != db);
        st.tail_cursors.purge_db(db);
        st.clean_stamps.purge_db(db);
        st.requeue_refused();
        n
    }

    /// Read or update the shared `TailCursor` for `(db, rel)`.
    pub fn tail_cursor(&self, db: Oid, rel: Oid, tok: &LockToken<LEVEL_NONE>) -> TailCursor {
        let (st, _) = self.state.read(tok);
        st.tail_cursors.get(db, rel)
    }

    pub fn set_tail_cursor(
        &self,
        db: Oid,
        rel: Oid,
        cursor: TailCursor,
        tok: &mut LockToken<LEVEL_NONE>,
    ) {
        let (mut st, _) = self.state.write(tok);
        st.tail_cursors.set(db, rel, cursor);
    }

    /// Read or update clean-relation stamps.
    pub fn clean_stamp(
        &self,
        db: Oid,
        spc: Oid,
        relnum: Oid,
        tok: &LockToken<LEVEL_NONE>,
    ) -> Option<CleanStamp> {
        let (st, _) = self.state.read(tok);
        st.clean_stamps.get(db, spc, relnum)
    }

    pub fn set_clean_stamp(&self, stamp: CleanStamp, tok: &mut LockToken<LEVEL_NONE>) {
        let (mut st, _) = self.state.write(tok);
        st.clean_stamps.set(stamp);
    }

    /// Diagnostic summary (`sift.maint_pacer` / `sift.status`).
    pub fn status(&self, tok: &LockToken<LEVEL_NONE>) -> MaintStatus {
        let (st, _) = self.state.read(tok);
        MaintStatus {
            workers_active: self.active_workers(),
            workers_max: self.max_workers() as u32,
            queued: st.queued_tier,
            claimed: st.claimed.len() as u32,
            stats: st.stats,
        }
    }

    /// Diagnostic job rows (`sift.jobs`).
    pub fn snapshot_rows(&self, now_us: i64, tok: &LockToken<LEVEL_NONE>) -> Vec<MaintRow> {
        let (st, _) = self.state.read(tok);
        let adm = MaintAdmission::build(&st, now_us);
        let mut rows = Vec::with_capacity(st.claimed.len() + st.queued.len());

        for (pos, &ci) in st.claimed.iter().enumerate() {
            let s = &st.slots[ci as usize];
            rows.push(MaintRow {
                pid: s.pid,
                db: s.db,
                rel: s.rel,
                part_id: s.part_id,
                kind: s.kind,
                tier: s.tier,
                priority: s.score,
                phase: s.phase,
                done: s.done,
                total: s.total,
                bytes_written: s.bytes_written,
                live: st.live.get(pos).copied().unwrap_or_default(),
                started_at: s.claimed_at,
                not_before: s.not_before,
                queued: false,
                last_skip: s.last_skip,
                last_sqlstate: s.last_sqlstate,
                blocker: SkipReason::None,
                blocked_until: 0,
                first_due: s.first_due,
                tally: s.tally,
            });
        }
        for &qi in &st.queued {
            let idx = qi as usize;
            let s = &st.slots[idx];
            let blocker = adm.blocker(&st, idx);
            let blocked_until = if blocker == SkipReason::Debounce {
                s.not_before
            } else {
                0
            };
            rows.push(MaintRow {
                pid: 0,
                db: s.db,
                rel: s.rel,
                part_id: s.part_id,
                kind: s.kind,
                tier: s.tier,
                priority: s.score,
                phase: MaintPhase::Queued,
                done: s.done,
                total: s.total,
                bytes_written: s.bytes_written,
                live: MaintLive::default(),
                started_at: s.enqueued_at,
                not_before: s.not_before,
                queued: true,
                last_skip: s.last_skip,
                last_sqlstate: s.last_sqlstate,
                blocker,
                blocked_until,
                first_due: s.first_due,
                tally: s.tally,
            });
        }
        rows
    }

    /// Relation-level summary for `(db, rel)`.
    pub fn rel_state(&self, db: Oid, rel: Oid, tok: &LockToken<LEVEL_NONE>) -> RelState {
        let (st, _) = self.state.read(tok);
        let mut out = RelState::default();
        for &ci in &st.claimed {
            let s = &st.slots[ci as usize];
            if s.db == db && s.rel == rel {
                out.running = true;
            }
        }
        if let Some(list) = st.index.rel_map.get(&(db, rel)) {
            for &qi in list {
                let s = &st.slots[qi as usize];
                if s.not_before > 0 && (out.next_retry == 0 || s.not_before < out.next_retry) {
                    out.next_retry = s.not_before;
                }
                if s.last_skip != SkipReason::None {
                    out.last_skip = s.last_skip;
                    out.last_sqlstate = s.last_sqlstate;
                }
            }
        }
        out
    }

    /// Run up to `max_steps` claim -> step -> complete iterations for `db`.
    /// Returns `(steps_executed, yielded)`.
    pub fn run_steps<F>(
        &self,
        host: &dyn MaintHost,
        db: Oid,
        max_steps: usize,
        tok: &mut LockToken<LEVEL_NONE>,
        mut step_fn: F,
    ) -> (usize, bool)
    where
        F: FnMut(&MaintClaim) -> StepOutcome,
    {
        let mut executed = 0usize;
        let mut yielded = false;
        while executed < max_steps && !yielded {
            let Some(claim) = self.claim(host, db, true, true, tok) else {
                break;
            };
            let outcome = step_fn(&claim);
            let _ = self.complete(host, &claim, outcome, tok);
            host.pace(claim.tier);
            let now = host.now_us();
            if host.should_yield(claim.tier, now) {
                yielded = true;
            }
            executed += 1;
        }
        (executed, yielded)
    }
}
