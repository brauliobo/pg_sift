//! Worker pool reservation, kick activation, and two-phase dead-PID / lapsed-lease reaper
//! (`src/core/maint/{sched_reap,sched_kick}.c`).

use sift_shm::{LEVEL_NONE, LockToken, Oid};

use crate::sched::pick::{
    DeferDbs, PickMode, can_borrow_fast, has_due_p0, has_lower_claim, is_derived_incr,
    needs_worker, p0_blocked_by_lower, pick_slot,
};
use crate::sched::{MaintQueueState, MaintScheduler};
use crate::step_fsm::{kind_backoff_us, next_connect_backoff_us};
use crate::types::{
    FAIR_EVERY, KickResult, MAINT_LEASE_US, MAX_WORKERS, MaintHost, MaintPool, MaintTally,
    PacerTier, SkipReason, UnconnectedReason, WorkerSlot, WorkerTicket, fast_reserve, pool_of_tier,
};

/// Count active (starting or running) workers in `(fast_pool, heavy_pool)`.
pub fn pool_counts(state: &MaintQueueState) -> (usize, usize) {
    let mut fast = 0usize;
    let mut heavy = 0usize;
    for w in &state.workers {
        if w.state == 0 {
            continue;
        }
        match w.pool {
            MaintPool::Fast => fast += 1,
            MaintPool::Heavy => heavy += 1,
        }
    }
    (fast, heavy)
}

/// True if `pool` can reserve a new worker slot under `limit` while respecting
/// `fast_reserve(limit)` for P0 latency-critical work.
pub fn pool_has_slot(state: &MaintQueueState, limit: usize, pool: MaintPool) -> bool {
    if limit == 0 {
        return false;
    }
    let (fast, heavy) = pool_counts(state);
    if fast + heavy >= limit {
        return false;
    }
    if pool == MaintPool::Fast {
        return true;
    }
    let reserve = fast_reserve(limit);
    heavy < limit.saturating_sub(reserve)
}

/// Choose fast vs heavy pool for launching a worker, allowing idle fast-slot borrowing
/// for bounded incremental derived refreshes when no P0 work is due.
pub fn choose_kick_pool(
    state: &MaintQueueState,
    tier: PacerTier,
    derived_incr: bool,
    limit: usize,
    now_us: i64,
) -> MaintPool {
    let pool = pool_of_tier(tier);
    let (fast, heavy) = pool_counts(state);
    let heavy_blocked = !pool_has_slot(state, limit, MaintPool::Heavy)
        || (tier.is_cold() && limit >= 2 && fast + heavy >= limit - 1);
    if pool == MaintPool::Heavy
        && derived_incr
        && heavy_blocked
        && can_borrow_fast(state, limit, now_us)
        && pool_has_slot(state, limit, MaintPool::Fast)
    {
        return MaintPool::Fast;
    }
    pool
}

/// Snapshot of active owners collected under `LEVEL_MAINT_SCHED` before probing
/// `host.pid_alive()` outside the lock (`Owners` in `sched_reap.c`).
struct OwnerSnapshot {
    gen_seen: u32,
    lapsed: bool,
    worker_gen: [Option<u16>; MAX_WORKERS],
    pids: Vec<i32>,
}

impl MaintScheduler {
    /// Reserve a worker slot for `(db, tier)` with a 30s startup lease (`MAINT_LEASE_US`).
    pub fn worker_reserve(
        &self,
        host: &dyn MaintHost,
        db: Oid,
        tier: PacerTier,
        tok: &mut LockToken<LEVEL_NONE>,
    ) -> Option<WorkerTicket> {
        let now = host.now_us();
        let configured = self.max_workers();
        let cap = host.effective_max(configured).min(configured);
        let ticket = {
            let (mut st, _) = self.state.write(tok);
            let pool = pool_of_tier(tier);
            Self::reserve_locked(&mut st, db, tier, now, cap, pool)
        }?;
        self.active_workers
            .fetch_add(1, core::sync::atomic::Ordering::AcqRel);
        if self.active_workers() as usize + host.other_workers() > configured {
            let (mut st, _) = self.state.write(tok);
            if Self::free_ticket_locked(&mut st, ticket) {
                self.active_workers
                    .fetch_sub(1, core::sync::atomic::Ordering::AcqRel);
            }
            return None;
        }
        Some(ticket)
    }

    pub(crate) fn reserve_locked(
        st: &mut MaintQueueState,
        db: Oid,
        tier: PacerTier,
        now: i64,
        limit: usize,
        pool: MaintPool,
    ) -> Option<WorkerTicket> {
        let (fast, heavy) = pool_counts(st);
        if !pool_has_slot(st, limit, pool)
            || (pool == MaintPool::Heavy
                && tier.is_cold()
                && limit >= 2
                && fast + heavy >= limit - 1)
        {
            return None;
        }
        for (w, slot) in st.workers.iter_mut().enumerate() {
            if slot.state != 0 {
                continue;
            }
            let worker_gen = slot.worker_gen.wrapping_add(1);
            *slot = WorkerSlot {
                state: 1,
                pool,
                worker_gen,
                pid: 0,
                procno: 0,
                db,
                lease_until: now.saturating_add(MAINT_LEASE_US),
            };
            return Some(WorkerTicket {
                worker: w,
                worker_gen,
                pool,
            });
        }
        None
    }

    fn free_ticket_locked(st: &mut MaintQueueState, ticket: WorkerTicket) -> bool {
        if let Some(ws) = st.workers.get_mut(ticket.worker)
            && ws.state == 1
            && ws.worker_gen == ticket.worker_gen
        {
            ws.state = 0;
            ws.pid = 0;
            ws.db = 0;
            ws.lease_until = 0;
            return true;
        }
        false
    }

    /// Transition a reserved worker ticket into running state once the worker attaches.
    pub fn worker_started(
        &self,
        ticket: WorkerTicket,
        db: Oid,
        pid: i32,
        procno: i32,
        tok: &mut LockToken<LEVEL_NONE>,
    ) -> bool {
        let maxw = self.max_workers();
        let (mut st, _) = self.state.write(tok);
        let Some(ws) = st.workers.get(ticket.worker).copied() else {
            return false;
        };
        if ws.worker_gen != ticket.worker_gen || ws.state == 2 {
            return false;
        }
        let (fast, heavy) = pool_counts(&st);
        let extra = usize::from(ws.state == 0);
        if fast + heavy + extra > maxw {
            if ws.state == 1 {
                st.workers[ticket.worker] = WorkerSlot {
                    worker_gen: ws.worker_gen,
                    ..WorkerSlot::default()
                };
                self.active_workers
                    .fetch_sub(1, core::sync::atomic::Ordering::AcqRel);
            }
            return false;
        }
        if ws.state == 0 {
            self.active_workers
                .fetch_add(1, core::sync::atomic::Ordering::AcqRel);
        }
        st.workers[ticket.worker] = WorkerSlot {
            state: 2,
            pool: ticket.pool,
            worker_gen: ticket.worker_gen,
            pid,
            procno,
            db,
            lease_until: 0,
        };
        true
    }

    /// Cleanly exit a running worker, requeuing any still-claimed slots owned by `pid`.
    pub fn worker_exit(&self, worker: usize, pid: i32, tok: &mut LockToken<LEVEL_NONE>) -> usize {
        let (mut st, _) = self.state.write(tok);
        let Some(ws) = st.workers.get(worker) else {
            return 0;
        };
        if ws.state != 2 || ws.pid != pid {
            return 0;
        }
        let mut reclaimed = 0usize;
        let to_reclaim: Vec<usize> = st
            .claimed
            .iter()
            .copied()
            .map(usize::from)
            .filter(|&idx| st.slots[idx].pid == pid)
            .collect();
        for idx in to_reclaim {
            st.unclaim_slot(idx);
            st.requeue_slot(idx, 0);
            st.stats.reclaimed += 1;
            st.slots[idx]
                .tally
                .record_outcome(MaintTally::REAPED_IDX, 0);
            reclaimed += 1;
        }
        let worker_gen = st.workers[worker].worker_gen;
        st.workers[worker] = WorkerSlot {
            worker_gen,
            ..WorkerSlot::default()
        };
        self.active_workers
            .fetch_sub(1, core::sync::atomic::Ordering::AcqRel);
        reclaimed
    }

    /// Handle a reserved worker that failed before connecting to `db`.
    pub fn worker_unconnected(
        &self,
        host: &dyn MaintHost,
        ticket: WorkerTicket,
        db: Oid,
        why: UnconnectedReason,
        tok: &mut LockToken<LEVEL_NONE>,
    ) {
        match why {
            UnconnectedReason::DbGone => {
                self.purge_db(db, tok);
            }
            UnconnectedReason::Failed => {
                let now = host.now_us();
                let (mut st, _) = self.state.write(tok);
                let ds = st.db_states.entry(db).or_default();
                ds.db = db;
                ds.backoff_us = next_connect_backoff_us(ds.backoff_us);
                ds.until = now.saturating_add(i64::from(ds.backoff_us));
            }
            UnconnectedReason::Terminated => {}
        }
        let (mut st, _) = self.state.write(tok);
        if Self::free_ticket_locked(&mut st, ticket) {
            self.active_workers
                .fetch_sub(1, core::sync::atomic::Ordering::AcqRel);
        }
    }

    /// Two-phase dead-PID and lapsed-startup-lease reaper (`sift_maint_reap`).
    ///
    /// Phase 1: Snapshot distinct active PIDs + `gen_seen` / `worker_gen` under lock.
    /// Phase 2: Probe `host.pid_alive(pid)` **outside** the lock.
    /// Phase 3: Reacquire lock and reclaim dead claims (bumping `failures` & `crashes` +
    ///          backoff), dead/lapsed workers, and dead relation holds.
    pub fn reap(&self, host: &dyn MaintHost, tok: &mut LockToken<LEVEL_NONE>) -> usize {
        let now = host.now_us();
        let snap = {
            let (st, _) = self.state.read(tok);
            if st.queued.is_empty()
                && st.claimed.is_empty()
                && self.active_workers() == 0
                && st.rel_holds.is_empty()
            {
                return 0;
            }
            let mut worker_gen = [None; MAX_WORKERS];
            let mut lapsed = false;
            let mut pids = Vec::new();
            for (w, ws) in st.workers.iter().enumerate() {
                if ws.state == 1 && ws.lease_until < now {
                    lapsed = true;
                } else if ws.state == 2 {
                    worker_gen[w] = Some(ws.worker_gen);
                    pids.push(ws.pid);
                }
            }
            for &ci in &st.claimed {
                pids.push(st.slots[ci as usize].pid);
            }
            for h in &st.rel_holds {
                if h.count > 0 {
                    pids.push(h.pid);
                }
            }
            pids.sort_unstable();
            pids.dedup();
            OwnerSnapshot {
                gen_seen: st.next_gen,
                lapsed,
                worker_gen,
                pids,
            }
        };

        // Probe liveness outside the scheduler lock!
        let dead_pids: Vec<i32> = snap
            .pids
            .into_iter()
            .filter(|&pid| !host.pid_alive(pid))
            .collect();
        if dead_pids.is_empty() && !snap.lapsed {
            return 0;
        }

        let mut reclaimed = 0usize;
        let wakes: Vec<i32> = {
            let (mut st, _) = self.state.write(tok);
            let mut lease_lapsed_delta = 0u64;
            for (w, ws) in st.workers.iter_mut().enumerate() {
                if ws.state == 1 && ws.lease_until < now {
                    let worker_gen = ws.worker_gen;
                    *ws = WorkerSlot {
                        worker_gen,
                        ..WorkerSlot::default()
                    };
                    lease_lapsed_delta += 1;
                    self.active_workers
                        .fetch_sub(1, core::sync::atomic::Ordering::AcqRel);
                } else if ws.state == 2
                    && snap.worker_gen[w] == Some(ws.worker_gen)
                    && dead_pids.binary_search(&ws.pid).is_ok()
                {
                    let worker_gen = ws.worker_gen;
                    *ws = WorkerSlot {
                        worker_gen,
                        ..WorkerSlot::default()
                    };
                    self.active_workers
                        .fetch_sub(1, core::sync::atomic::Ordering::AcqRel);
                }
            }
            st.stats.lease_lapsed += lease_lapsed_delta;
            st.rel_holds
                .retain(|h| h.count > 0 && dead_pids.binary_search(&h.pid).is_err());

            let dead_claims: Vec<usize> = st
                .claimed
                .iter()
                .copied()
                .map(usize::from)
                .filter(|&idx| {
                    let s = &st.slots[idx];
                    s.claim_gen <= snap.gen_seen && dead_pids.binary_search(&s.pid).is_ok()
                })
                .collect();

            let naptime_ms = st.naptime_ms;
            for idx in dead_claims {
                st.unclaim_slot(idx);
                let s = &mut st.slots[idx];
                s.failures = s.failures.saturating_add(1);
                s.crashes = s.crashes.saturating_add(1);
                s.last_skip = SkipReason::Error;
                let backoff = kind_backoff_us(s.kind, s.failures, naptime_ms);
                st.requeue_slot(idx, now.saturating_add(backoff));
                st.stats.reclaimed += 1;
                st.slots[idx]
                    .tally
                    .record_outcome(MaintTally::REAPED_IDX, 0);
                reclaimed += 1;
            }
            if reclaimed > 0 {
                st.rel_holds.iter().map(|h| h.procno).collect()
            } else {
                Vec::new()
            }
        };

        for procno in wakes {
            host.wake(procno);
        }
        reclaimed
    }

    /// Activate or wake background workers for pending maintenance work (`sift_maint_kick_but`).
    ///
    /// Enforces multi-DB fairness: every `FAIR_EVERY`-th spawn targets the database with
    /// the oldest request waiting `>= STARVED_NAPS` naps without a worker.
    pub fn kick(
        &self,
        host: &dyn MaintHost,
        skip_db: Oid,
        tok: &mut LockToken<LEVEL_NONE>,
    ) -> KickResult {
        let now = host.now_us();
        let _ = self.reap(host, tok);

        let mut defer = DeferDbs::new(skip_db);
        let configured = self.max_workers();
        let cap = host.effective_max(configured).min(configured);

        let (chosen_db, chosen_tier, chosen_incr, wakes, p0_blocked) = {
            let (st, _) = self.state.read(tok);
            let p0_blk = p0_blocked_by_lower(&st, now);
            let Some(best_idx) = pick_slot(&st, 0, true, false, now, PickMode::Best, Some(&defer))
            else {
                let res = if !defer.is_empty() {
                    KickResult::Deferred
                } else {
                    KickResult::None
                };
                drop(st);
                if p0_blk != 0 {
                    host.note_starved(PacerTier::P0, p0_blk, now);
                }
                return res;
            };
            let best_slot = &st.slots[best_idx];
            let best_db = best_slot.db;
            let best_tier = best_slot.tier;

            // Collect idle running workers on `best_db` to wake.
            let self_pid = host.self_pid();
            let wakes: Vec<i32> = st
                .workers
                .iter()
                .filter(|w| {
                    w.state == 2
                        && w.db == best_db
                        && w.db != skip_db
                        && w.pid != self_pid
                        && !st
                            .claimed
                            .iter()
                            .any(|&ci| st.slots[ci as usize].pid == w.pid)
                })
                .map(|w| w.procno)
                .collect();

            // Multi-DB anti-starvation: every FAIR_EVERY-th spawn goes to a starved DB.
            let turn = (st.spawn_seq.wrapping_add(1)).is_multiple_of(FAIR_EVERY);
            let mut chosen = if turn {
                pick_slot(
                    &st,
                    best_db,
                    true,
                    false,
                    now,
                    PickMode::Starved,
                    Some(&defer),
                )
            } else {
                None
            };
            if chosen.is_none() {
                let (fast, heavy) = pool_counts(&st);
                let unserved_cold = cap < 2 || fast + heavy + 1 < cap;
                let unserved = pick_slot(
                    &st,
                    0,
                    unserved_cold,
                    false,
                    now,
                    PickMode::Unserved,
                    Some(&defer),
                );
                if let Some(u) = unserved
                    && (best_tier > PacerTier::P0 || st.slots[u].tier == PacerTier::P0)
                {
                    chosen = Some(u);
                } else if best_db != skip_db && needs_worker(&st, best_db, !defer.has(best_db), now)
                {
                    chosen = Some(best_idx);
                } else {
                    chosen = unserved;
                }
            }
            let Some(cidx) = chosen else {
                drop(st);
                for procno in wakes {
                    host.wake(procno);
                }
                if p0_blk != 0 {
                    host.note_starved(PacerTier::P0, p0_blk, now);
                }
                return KickResult::Woke;
            };
            let cs = &st.slots[cidx];
            (cs.db, cs.tier, is_derived_incr(&st, cs), wakes, p0_blk)
        };

        for procno in wakes {
            host.wake(procno);
        }
        if p0_blocked != 0 {
            host.note_starved(PacerTier::P0, p0_blocked, now);
        }

        // Check pacer deferral outside lock.
        let db_deferred = chosen_tier.is_cold() && host.defer_cold(chosen_db);
        if db_deferred {
            defer.add(chosen_db);
            return KickResult::Deferred;
        }

        let (ticket, lower_claimed) = {
            let (mut st, _) = self.state.write(tok);
            let lower = has_lower_claim(&st, chosen_tier);
            let pool = choose_kick_pool(&st, chosen_tier, chosen_incr, cap, now);
            let need = needs_worker(&st, chosen_db, !db_deferred, now)
                || (pool == MaintPool::Fast
                    && chosen_tier == PacerTier::P0
                    && has_due_p0(&st, chosen_db, now));
            if !need {
                return KickResult::Woke;
            }
            let t = Self::reserve_locked(&mut st, chosen_db, chosen_tier, now, cap, pool);
            if t.is_some() {
                st.spawn_seq = st.spawn_seq.wrapping_add(1);
                self.active_workers
                    .fetch_add(1, core::sync::atomic::Ordering::AcqRel);
            }
            (t, lower)
        };

        let Some(t) = ticket else {
            if chosen_tier == PacerTier::P0 || lower_claimed {
                host.note_starved(chosen_tier, chosen_db, now);
            }
            return KickResult::NoSlot;
        };

        let spawned = host.spawn_worker(chosen_db, t);
        {
            let (mut st, _) = self.state.write(tok);
            if spawned {
                st.stats.spawned += 1;
            } else {
                st.stats.spawn_failed += 1;
                if Self::free_ticket_locked(&mut st, t) {
                    self.active_workers
                        .fetch_sub(1, core::sync::atomic::Ordering::AcqRel);
                }
            }
        }
        if spawned {
            KickResult::Spawned
        } else {
            host.note_starved(chosen_tier, chosen_db, now);
            KickResult::NoSlot
        }
    }
}
