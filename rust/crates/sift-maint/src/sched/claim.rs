//! What a worker does with a request: takes it, reports on it and gives it back. And requests that became useless.

use super::pick::Pick;
use super::request::{CMaintClaim, CMaintCursor, CMaintReq, TIER_P2, retry_backoff_us, score};
use super::state::MaintState;
use crate::maint_shm_consts::{SIFT_MPOOL_FAST, SIFT_MPOOL_HEAVY, SIFT_PHASE_SCAN, SIFT_SLOT_CLAIMED};
use crate::maint_shm_types::CMaintRecent;
use crate::sched_abi_types::CMaintLive;
use crate::shm_defer::{
    SIFT_MAINT_BUSY_US, SIFT_MAINT_DEFER_US, SIFT_MAINT_PACER_RECHECK_US, SIFT_MAINT_RECENT, SIFT_MK_MERGE_PART,
    SIFT_MK_SCOPE_REFRESH, SIFT_MK_TAIL_SHRINK, fast_reserve, pool_of_tier, skip_is_transient,
};
use crate::types::MAX_WORKERS;
use sift_host::pg_consts::{
    SIFT_MK_COMPACT_PART, SIFT_MK_DERIVED_REFRESH, SIFT_MK_QUARANTINE_MARK, SIFT_MSTEP_BUSY, SIFT_MSTEP_DEFERRED,
    SIFT_MSTEP_DONE, SIFT_MSTEP_FAILED, SIFT_MSTEP_GONE, SIFT_MSTEP_MORE, SIFT_SKIP_LOCK_BUSY, SIFT_SKIP_NONE,
    SIFT_SKIP_PACER_OLTP, SIFT_SKIP_STANDBY_STREAM,
};
use sift_shm::{fmix64, fold64};

impl CMaintRecent {
    pub(super) fn is_of(&self, db: u32, rel: u32, kind: u32) -> bool {
        self.db == db && self.rel == rel && self.kind == kind
    }
}

/// What a claimed step writes about itself while it runs.
#[derive(Copy, Clone, Debug)]
pub struct Progress {
    pub phase: u32,
    pub done: u64,
    pub total: u64,
    pub bytes: u64,
    pub live: CMaintLive,
}

/// The requests of a relation that a VACUUM made useless: those up to `seq`, or only those of `parts`.
#[derive(Copy, Clone)]
pub struct Settled<'a> {
    pub seq: u64,
    pub parts: Option<&'a dyn Fn(u64) -> bool>,
}

impl core::fmt::Debug for Settled<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Settled").field("seq", &self.seq).finish_non_exhaustive()
    }
}

impl Settled<'_> {
    fn covers(&self, kind: u32, part: u64, req_seq: u64, prepared_xid: u32) -> bool {
        req_seq <= self.seq
            && prepared_xid == 0
            && kind != SIFT_MK_QUARANTINE_MARK
            && self.parts.is_none_or(|has| kind == SIFT_MK_COMPACT_PART && has(part))
    }
}

fn recent_place(db: u32, rel: u32, kind: u32) -> usize {
    fmix64(fold64((u64::from(db) << 32) | u64::from(rel), u64::from(kind))) as usize & (SIFT_MAINT_RECENT - 1)
}

impl MaintState {
    pub(super) fn recent_of(&self, db: u32, rel: u32, kind: u32) -> &CMaintRecent {
        &self.recent[recent_place(db, rel, kind)]
    }

    pub fn note_recent(&mut self, run: CMaintRecent) {
        self.recent[recent_place(run.db, run.rel, run.kind)] = run;
    }

    /// When a job of this kind last ran on the relation.
    pub fn last_run(&self, db: u32, rel: u32, kind: u32) -> Option<i64> {
        Some(self.recent_of(db, rel, kind)).filter(|r| r.is_of(db, rel, kind)).map(|r| r.at)
    }

    fn pool_counts(&self) -> (i32, i32) {
        let taken = |pool: u8| self.worker.iter().filter(|w| w.state != 0 && w.pool == pool).count() as i32;
        (taken(SIFT_MPOOL_FAST), taken(SIFT_MPOOL_HEAVY))
    }

    pub(super) fn workers_taken(&self) -> i32 {
        self.worker.iter().filter(|w| w.state != 0).count() as i32
    }

    pub(super) fn pool_has_slot(&self, limit: i32, pool: u8) -> bool {
        let (fast, heavy) = self.pool_counts();
        fast + heavy < limit && (pool == SIFT_MPOOL_FAST || heavy < limit - fast_reserve(limit))
    }

    /// Whether a new worker for cold work would leave none for the hot.
    pub(super) fn cold_is_crowded(&self, limit: i32) -> bool {
        limit >= 2 && self.workers_taken() >= limit - 1
    }

    pub(super) fn can_borrow_fast(&self, limit: i32, now: i64) -> bool {
        limit >= 2 && !self.has_due_p0(0, now)
    }

    /// The pool that serves a request of this tier.
    pub(super) fn kick_pool(&self, tier: u32, is_incr: bool, limit: i32, now: i64) -> u8 {
        let pool = pool_of_tier(tier);
        let crowded = !self.pool_has_slot(limit, SIFT_MPOOL_HEAVY)
            || (tier > super::request::TIER_P1 && self.cold_is_crowded(limit));
        let borrows = pool == SIFT_MPOOL_HEAVY
            && is_incr
            && crowded
            && self.can_borrow_fast(limit, now)
            && self.pool_has_slot(limit, SIFT_MPOOL_FAST);
        if borrows { SIFT_MPOOL_FAST } else { pool }
    }

    /// `want` with fewer liberties when cold work has all the workers it may have.
    pub(super) fn capped(&self, mut want: Pick) -> Pick {
        let limit = self.max_workers as i32;
        let cold = self.claimed().iter().filter(|&&i| self.is_cold(usize::from(i))).count() as i32;
        if want.allow_cold && limit >= 2 && cold >= limit - fast_reserve(limit) {
            want.allow_cold = false;
            want.borrow_incr = want.max_derived > 0 && self.can_borrow_fast(limit, want.now);
        }
        want
    }

    pub(super) fn may_claim(&self) -> bool {
        self.nclaimed < self.max_workers && self.workers_taken() <= self.max_workers as i32
    }

    pub(super) fn claim_slot(&mut self, i: usize, pid: i32, now: i64) -> Option<CMaintClaim> {
        if self.nclaimed as usize == MAX_WORKERS {
            return None;
        }
        self.dequeue(i);
        self.next_gen = self.next_gen.wrapping_add(1);
        let s = &mut self.slot[i];
        s.state = SIFT_SLOT_CLAIMED;
        s.pid = pid;
        s.generation = self.next_gen;
        s.claimed_at = now;
        s.phase = SIFT_PHASE_SCAN;
        s.last_skip = SIFT_SKIP_NONE as u8;
        s.not_before = 0;
        if s.kind() == SIFT_MK_DERIVED_REFRESH {
            let mut policy = self.part_key[i].refresh();
            policy.dirty = 0;
            policy.trigger = f64::MAX;
            self.part_key[i].set_refresh(policy);
        }
        self.unsettled_horizon[i] = 0;
        let at = self.nclaimed as usize;
        self.add_claimed(i, CMaintLive::default());
        let s = self.slot[i];
        self.live[at].pool = self.kick_pool(s.tier(), self.is_derived_incr(&s), self.max_workers as i32, now);
        self.claim_seq = self.claim_seq.wrapping_add(1);
        self.stats.claimed += 1;
        self.tally[i].claims += 1;
        #[cfg(feature = "testing")]
        self.watch.claimed(&s);
        Some(CMaintClaim {
            slot: i as i32,
            generation: s.generation,
            db: s.db,
            rel: s.rel,
            kind: s.kind(),
            tier: s.tier(),
            part_id: s.part_id,
            score: s.score,
            failures: s.failures,
            enqueued_at: s.enqueued_at,
            prepared_xid: self.prepared_xid[i],
            cursor: self.cursor[i],
            part_key: self.part_key[i],
            prior_done: s.done,
            prior_total: s.total,
            prior_bytes_written: s.bytes_written,
            quanta: s.quanta,
            first_due: self.first_due[i],
            ..CMaintClaim::default()
        })
    }

    /// The slot of a claim, unless somebody took it away in the meantime.
    fn held(&self, c: &CMaintClaim) -> Option<usize> {
        let i = usize::try_from(c.slot).ok()?;
        self.slot.get(i).filter(|s| s.is_claimed() && s.generation == c.generation).map(|_| i)
    }

    fn held_by(&self, c: &CMaintClaim, pid: i32) -> Option<usize> {
        self.held(c).filter(|&i| self.slot[i].pid == pid)
    }

    pub fn set_cursor(&mut self, c: &CMaintClaim, pid: i32, cursor: &CMaintCursor) {
        if let Some(i) = self.held_by(c, pid) {
            self.cursor[i] = *cursor;
        }
    }

    pub fn note_skip(&mut self, c: &CMaintClaim, pid: i32, why: u32, sqlstate: u32) {
        let Some(i) = self.held_by(c, pid) else { return };
        let s = &mut self.slot[i];
        s.last_skip = why as u8;
        if why == SIFT_SKIP_NONE {
            s.last_sqlstate = 0;
            self.forget_job_errs(c.db, c.rel, c.kind);
        } else if sqlstate != 0 {
            s.last_sqlstate = sqlstate;
        }
    }

    pub fn note_unsettled(&mut self, c: &CMaintClaim, pid: i32, horizon: u64) {
        if let Some(i) = self.held_by(c, pid) {
            self.unsettled_horizon[i] = horizon;
        }
    }

    pub fn progress(&mut self, c: &CMaintClaim, p: &Progress) {
        let Some(i) = self.held(c) else { return };
        let s = &mut self.slot[i];
        s.phase = p.phase as u8;
        let live = &mut self.live[usize::from(s.active_pos)];
        live.done = live.done.max(p.done);
        if p.total > 0 {
            live.total = live.total.max(p.total).max(live.done);
        }
        live.bytes_written = live.bytes_written.max(p.bytes);
        live.wal_bytes = p.live.wal_bytes;
        live.object_bytes = p.live.object_bytes;
        live.aux_workers = p.live.aux_workers;
    }

    pub(super) fn tally_end(&mut self, i: usize, outcome: u32, wal_bytes: u64) {
        let t = &mut self.tally[i];
        t.outcome[outcome as usize] += 1;
        t.last = outcome as u8;
        t.wal_bytes = t.wal_bytes.saturating_add(wal_bytes);
    }

    /// Ends a claim with the outcome of its step. False when the claim was taken away.
    pub fn complete(&mut self, c: &CMaintClaim, pid: i32, outcome: u32, now: i64) -> bool {
        let Some(i) = self.held_by(c, pid) else { return false };
        let live = self.live[usize::from(self.slot[i].active_pos)];
        let advanced = matches!(outcome, SIFT_MSTEP_DONE | SIFT_MSTEP_MORE);
        self.unclaim(i);
        let s = &mut self.slot[i];
        if advanced {
            s.total = if live.total > 0 { s.total.max(s.done.saturating_add(live.total)) } else { s.total };
            s.done = s.done.saturating_add(live.done);
            if s.total > 0 {
                s.total = s.total.max(s.done);
            }
            s.bytes_written = s.bytes_written.saturating_add(live.bytes_written);
        }
        let skip = u32::from(s.last_skip);
        let outcome = match outcome {
            SIFT_MSTEP_FAILED if skip == SIFT_SKIP_LOCK_BUSY => SIFT_MSTEP_BUSY,
            SIFT_MSTEP_FAILED if skip_is_transient(skip) => SIFT_MSTEP_DEFERRED,
            other => other,
        };
        s.backed_off = matches!(outcome, SIFT_MSTEP_BUSY | SIFT_MSTEP_DEFERRED);
        self.tally_end(i, outcome, live.wal_bytes);
        let again = match outcome {
            SIFT_MSTEP_DONE => self.finish_step(i, now),
            SIFT_MSTEP_MORE => self.continue_step(i, now),
            SIFT_MSTEP_BUSY => Some(now.wrapping_add(SIFT_MAINT_BUSY_US)),
            SIFT_MSTEP_DEFERRED if skip == SIFT_SKIP_PACER_OLTP => Some(now.wrapping_add(SIFT_MAINT_PACER_RECHECK_US)),
            SIFT_MSTEP_DEFERRED => Some(now.wrapping_add(SIFT_MAINT_DEFER_US)),
            SIFT_MSTEP_FAILED => {
                let s = &mut self.slot[i];
                s.failures += 1;
                Some(now.wrapping_add(retry_backoff_us(s.kind(), s.failures, self.naptime_ms)))
            }
            SIFT_MSTEP_GONE => {
                self.stats.completed += 1;
                self.forget_job_errs(c.db, c.rel, c.kind);
                None
            }
            _ => Some(0),
        };
        match again {
            Some(not_before) => self.requeue(i, not_before),
            None => self.free_slot(i),
        }
        self.requeue_refused();
        true
    }

    fn note_advance(&mut self, i: usize, now: i64) {
        self.stats.completed += 1;
        let s = &mut self.slot[i];
        s.crashes = 0;
        s.failures = s.inherited_failures;
        s.enqueued_at = now;
    }

    fn continue_step(&mut self, i: usize, now: i64) -> Option<i64> {
        self.note_advance(i, now);
        let s = &mut self.slot[i];
        s.quanta = s.quanta.saturating_add(1);
        if s.kind() == SIFT_MK_DERIVED_REFRESH && s.tier() == TIER_P2 {
            s.score = score(TIER_P2, 0);
        }
        Some(0)
    }

    /// The work is done. Gives when it runs again, if somebody asked for it in the meantime.
    fn finish_step(&mut self, i: usize, now: i64) -> Option<i64> {
        self.note_advance(i, now);
        self.slot[i].quanta = 0;
        let s = self.slot[i];
        let (kind, skip) = (s.kind(), u32::from(s.last_skip));
        if matches!(kind, SIFT_MK_MERGE_PART | SIFT_MK_SCOPE_REFRESH | SIFT_MK_TAIL_SHRINK | SIFT_MK_DERIVED_REFRESH) {
            self.note_recent(CMaintRecent { db: s.db, rel: s.rel, at: now, kind, skip });
        }
        if !s.rerun || skip == SIFT_SKIP_STANDBY_STREAM {
            return None;
        }
        self.tally[i].reruns += 1;
        self.first_due[i] = now;
        let s = &mut self.slot[i];
        (s.done, s.total, s.bytes_written) = (0, 0, 0);
        if kind == SIFT_MK_DERIVED_REFRESH {
            let mut policy = self.part_key[i].refresh();
            policy.flags = 0;
            self.part_key[i].set_refresh(policy);
        }
        Some(self.debounce(i, now))
    }

    /// A refresh began to build, with `flag` telling what.
    pub fn note_building(&mut self, db: u32, rel: u32, flag: u8) {
        let Some(i) = self.find(&CMaintReq { db, rel, kind: SIFT_MK_DERIVED_REFRESH, ..CMaintReq::default() }) else {
            return;
        };
        let was_fast = self.is_building_fast(i);
        let mut policy = self.part_key[i].refresh();
        policy.flags |= flag;
        self.part_key[i].set_refresh(policy);
        let now_fast = self.slot[i].is_queued() && !was_fast && self.is_building_fast(i);
        self.nqueued_building_fast += u32::from(now_fast);
    }

    /// Drops the queued requests of a database.
    pub fn purge_db(&mut self, db: u32) {
        for i in self.queued_of_db(db) {
            self.drop_queued(i);
        }
        self.drop_refused(|f| f.db == db);
        self.clear_rescan(db);
        self.rescan_needed = self.any_rescan();
        self.requeue_refused();
    }

    /// Drops the queued requests of a relation, only the settled ones if there is `settled`.
    pub fn purge_rel(&mut self, db: u32, rel: u32, settled: Option<Settled<'_>>) {
        let queued: Vec<usize> = self.of_rel(db, rel).collect();
        for i in queued {
            let s = &self.slot[i];
            if settled.is_none_or(|v| v.covers(s.kind(), s.part_id, self.slot_seq[i], self.prepared_xid[i])) {
                self.drop_queued(i);
            }
        }
        self.drop_refused(|f| {
            f.db == db
                && f.rel == rel
                && settled.is_none_or(|v| v.covers(u32::from(f.kind), f.part_id, f.req_seq, f.prepared_xid))
        });
        self.requeue_refused();
    }

    fn drop_refused(&mut self, useless: impl Fn(&super::state::Refused) -> bool) {
        let mut kept = 0;
        for k in 0..self.nrefused as usize {
            if !useless(&self.refused[k]) {
                self.refused.swap(kept, k);
                kept += 1;
            }
        }
        self.nrefused = kept as u32;
    }
}
