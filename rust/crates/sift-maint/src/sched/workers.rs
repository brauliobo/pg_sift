//! The places of the workers: reserved before the start, taken when the worker runs, and freed when it is gone.

use super::pick::runnable;
use super::request::{OUTCOME_REAPED, TIER_P0, TIER_P1};
use super::state::{MaintState, Slot};
use crate::maint_shm_consts::{SIFT_MPOOL_FAST, SIFT_MPOOL_HEAVY};
use crate::maint_shm_types::CMaintTicket;
use crate::sched_abi_types::{CMaintRelHold, CMaintWorkerSlot};
use crate::shm_defer::{SIFT_MAINT_LEASE_US, part_parallel};
use crate::step_fsm::kind_backoff_us;
use crate::types::{MAX_WORKERS, MaintKind};
use sift_host::pg_consts::SIFT_SKIP_ERROR;

const STARTING: u8 = 1;
const RUNNING: u8 = 2;

/// The processes that own something in the queue, with what tells later whether they still own it.
#[derive(Debug)]
pub(super) struct Owners {
    pub pids: Vec<i32>,
    pub lapsed: bool,
    generation: u32,
    workers: [i32; MAX_WORKERS],
}

/// A worker that starts or runs.
#[derive(Copy, Clone, Debug)]
pub struct Worker {
    pub db: u32,
    pub pid: i32,
    pub procno: i32,
}

pub(super) const NO_TICKET: CMaintTicket = CMaintTicket { worker: -1, generation: 0, pool: 0, session_launched: 0 };

impl MaintState {
    pub(super) fn worker_of_db(&self, db: u32) -> bool {
        self.worker.iter().any(|w| w.state != 0 && w.db == db)
    }

    fn free_worker(&mut self, w: usize) {
        let generation = self.worker[w].generation;
        self.worker[w] = CMaintWorkerSlot { generation, ..CMaintWorkerSlot::default() };
        self.active_workers -= 1;
    }

    fn free_starting(&mut self, gone: impl Fn(&CMaintWorkerSlot) -> bool) -> usize {
        let starting = |w: &usize| self.worker[*w].state == STARTING && gone(&self.worker[*w]);
        let gone: Vec<usize> = (0..MAX_WORKERS).filter(starting).collect();
        gone.iter().for_each(|&w| self.free_worker(w));
        gone.len()
    }

    pub(super) fn clear_starting(&mut self) {
        self.free_starting(|_| true);
    }

    /// Reserves a place for a new worker, or gives a ticket for none.
    pub(super) fn reserve(&mut self, db: u32, tier: u32, now: i64, limit: i32, pool: u8) -> CMaintTicket {
        let limit = limit.min(self.max_workers as i32);
        if !self.pool_has_slot(limit, pool)
            || (pool == SIFT_MPOOL_HEAVY && tier > TIER_P1 && self.cold_is_crowded(limit))
        {
            return NO_TICKET;
        }
        let Some(w) = self.worker.iter().position(|w| w.state == 0) else { return NO_TICKET };
        let generation = self.worker[w].generation.wrapping_add(1);
        let lease_until = now.wrapping_add(SIFT_MAINT_LEASE_US);
        self.worker[w] = CMaintWorkerSlot { state: STARTING, pool, generation, pid: 0, procno: 0, db, lease_until };
        self.active_workers += 1;
        CMaintTicket { worker: w as i32, generation, pool, session_launched: 0 }
    }

    fn place(&self, worker: i32) -> Option<usize> {
        usize::try_from(worker).ok().filter(|&w| w < MAX_WORKERS)
    }

    /// Frees the place of a worker that did not start.
    pub(super) fn cancel(&mut self, t: CMaintTicket) {
        let starts = |w: &usize| self.worker[*w].state == STARTING && self.worker[*w].generation == t.generation;
        if let Some(w) = self.place(t.worker).filter(starts) {
            self.free_worker(w);
        }
    }

    /// The worker with this ticket runs. False when it must end at once.
    pub(super) fn worker_started(&mut self, t: CMaintTicket, who: Worker, blocked: bool) -> bool {
        let Some(w) = self.place(t.worker) else { return false };
        let ws = self.worker[w];
        if blocked || ws.generation != t.generation || ws.state == RUNNING {
            return false;
        }
        if self.workers_taken() + i32::from(ws.state == 0) > self.max_workers as i32 {
            self.cancel(t);
            return false;
        }
        self.active_workers += u32::from(ws.state == 0);
        self.run_worker(w, t, who);
        true
    }

    fn run_worker(&mut self, w: usize, t: CMaintTicket, who: Worker) {
        let Worker { db, pid, procno } = who;
        self.worker[w] = CMaintWorkerSlot {
            state: RUNNING,
            pool: t.pool,
            generation: t.generation,
            pid,
            procno,
            db,
            lease_until: 0,
        };
    }

    fn running(&self, worker: i32, pid: i32) -> Option<usize> {
        self.place(worker).filter(|&w| self.worker[w].state == RUNNING && self.worker[w].pid == pid)
    }

    /// Whether another worker of the database came before this one.
    pub fn has_earlier_worker(&self, worker: i32, db: u32) -> bool {
        let before = self.place(worker).unwrap_or(0);
        db != 0 && self.worker[..before].iter().any(|w| w.state != 0 && w.db == db)
    }

    /// Frees the place of a worker that has an earlier colleague in its database.
    pub fn retire_later(&mut self, worker: i32, pid: i32) -> bool {
        let later = self.running(worker, pid).filter(|&w| self.has_earlier_worker(worker, self.worker[w].db));
        later.map(|w| self.free_worker(w)).is_some()
    }

    /// Frees the place of a worker that is one too many.
    pub fn retire_excess(&mut self, worker: i32, pid: i32) -> bool {
        let excess = self.running(worker, pid).filter(|_| self.workers_taken() > self.max_workers as i32);
        excess.map(|w| self.free_worker(w)).is_some()
    }

    /// Frees the place of a worker that goes on elsewhere, unless it is still wanted here.
    pub(super) fn hand_over(&mut self, t: CMaintTicket) {
        if let Some(w) = self.place(t.worker).filter(|&w| self.worker[w].state != 0) {
            self.free_worker(w);
        }
    }

    /// The worker takes back the place it handed over, if that is still free.
    pub(super) fn take_back(&mut self, t: &mut CMaintTicket, who: Worker) -> bool {
        let Some(w) = self.place(t.worker).filter(|&w| self.worker[w].state == 0) else { return false };
        t.generation = self.worker[w].generation.wrapping_add(1);
        self.active_workers += 1;
        self.run_worker(w, *t, who);
        true
    }

    fn claimed_by(&self, pid: i32) -> Vec<usize> {
        self.claimed().iter().rev().map(|&i| usize::from(i)).filter(|&i| self.slot[i].pid == pid).collect()
    }

    fn reclaim(&mut self, i: usize, not_before: i64) {
        self.unclaim(i);
        self.requeue(i, not_before);
        self.stats.reclaimed += 1;
        self.tally_end(i, OUTCOME_REAPED, 0);
    }

    fn note_crash(&mut self, i: usize) {
        let s = &mut self.slot[i];
        s.failures += 1;
        s.crashes += 1;
        s.last_skip = SIFT_SKIP_ERROR as u8;
    }

    /// Gives back what a process has claimed, after an error with a delay.
    pub(super) fn release_pid(&mut self, pid: i32, failed: bool, now: i64) -> usize {
        let claimed = self.claimed_by(pid);
        for &i in &claimed {
            if failed {
                self.note_crash(i);
            }
            self.reclaim(i, if failed { self.crash_backoff(i, now) } else { 0 });
        }
        claimed.len()
    }

    /// A queued job is known to have crashed the server this many times.
    pub fn set_crashes(&mut self, db: u32, rel: u32, kind: u8, crashes: u32) {
        let job = self.of_rel(db, rel).find(|&i| self.slot[i].kind == kind);
        if let Some(i) = job {
            self.slot[i].failures = crashes;
            self.slot[i].crashes = crashes;
        }
    }

    fn crash_backoff(&self, i: usize, now: i64) -> i64 {
        let s = &self.slot[i];
        now + kind_backoff_us(MaintKind::from_u8(s.kind), s.failures, self.naptime_ms)
    }

    pub fn worker_exit(&mut self, worker: i32, pid: i32) {
        let Some(w) = self.running(worker, pid) else { return };
        for i in self.claimed_by(pid) {
            self.reclaim(i, 0);
        }
        self.free_worker(w);
    }

    pub(super) fn owners(&self, now: i64) -> Owners {
        let runs = |w: &CMaintWorkerSlot| w.state == RUNNING;
        let mut pids: Vec<i32> = self.worker.iter().filter(|w| runs(w)).map(|w| w.pid).collect();
        pids.extend(self.claimed_slots().map(|s| s.pid));
        pids.extend(self.holds().map(|h| h.pid));
        pids.sort_unstable();
        pids.dedup();
        Owners {
            pids,
            lapsed: self.worker.iter().any(|w| w.state == STARTING && w.lease_until < now),
            generation: self.next_gen,
            workers: core::array::from_fn(|w| {
                if runs(&self.worker[w]) { i32::from(self.worker[w].generation) } else { -1 }
            }),
        }
    }

    /// Takes back what the dead processes among the owners have. `dead` is in order.
    pub(super) fn reap(&mut self, owners: &Owners, dead: &[i32], now: i64) -> usize {
        let is_dead = |pid: i32| dead.binary_search(&pid).is_ok();
        self.stats.lease_lapsed += self.free_starting(|w| w.lease_until < now) as u64;
        for w in 0..MAX_WORKERS {
            let ws = &self.worker[w];
            if ws.state == RUNNING && i32::from(ws.generation) == owners.workers[w] && is_dead(ws.pid) {
                self.free_worker(w);
            }
        }
        for h in self.rel_holds.iter_mut().filter(|h| h.count > 0 && is_dead(h.pid)) {
            *h = CMaintRelHold::default();
            self.rel_holds_active -= 1;
        }
        let lost = |s: &Slot| s.generation <= owners.generation && is_dead(s.pid);
        let lost: Vec<usize> =
            self.claimed().iter().rev().map(|&i| usize::from(i)).filter(|&i| lost(&self.slot[i])).collect();
        for &i in &lost {
            self.note_crash(i);
            self.reclaim(i, self.crash_backoff(i, now));
        }
        lost.len()
    }

    /// The processes to wake when a job of this relation ends, or of any.
    pub(super) fn holders(&self, of: Option<(u32, u32)>) -> Vec<i32> {
        let wanted = |h: &&CMaintRelHold| h.procno >= 0 && of.is_none_or(|(db, rel)| h.db == db && h.rel == rel);
        self.holds().filter(wanted).map(|h| h.procno).collect()
    }

    pub(super) fn has_lower_claim(&self, tier: u32) -> bool {
        self.claimed_slots().any(|s| s.tier() > tier)
    }

    /// The database of an urgent request that waits for a lesser one on the same partition.
    pub(super) fn p0_blocked_by_lower(&self, now: i64) -> Option<u32> {
        if self.queued_tier[TIER_P0 as usize] == 0 {
            return None;
        }
        let part = |s: &Slot| if part_parallel(s.kind(), s.part_id) { s.part_id } else { 0 };
        let blocks = |c: &&Slot| {
            let waits = |s: &Slot| {
                s.tier() == TIER_P0 && runnable(s, 0, true, now) && (part(c) == 0 || part(s) == 0 || part(s) == part(c))
            };
            c.tier() != TIER_P0 && self.of_rel(c.db, c.rel).any(|i| waits(&self.slot[i]))
        };
        self.claimed_slots().find(blocks).map(|c| c.db)
    }

    /// The idle workers of a database other than this process.
    pub(super) fn idle_workers(&self, db: u32, self_pid: i32) -> Vec<i32> {
        let idle = |w: &&CMaintWorkerSlot| {
            w.state == RUNNING && w.db == db && w.pid != self_pid && !self.claimed_slots().any(|s| s.pid == w.pid)
        };
        self.worker.iter().filter(idle).map(|w| w.procno).collect()
    }

    /// Whether urgent work of a database waits and no worker of the fast pool is there for it.
    pub(super) fn needs_fast_worker(&self, db: u32, now: i64) -> bool {
        self.has_due_p0(db, now)
            && !self.worker.iter().any(|w| w.state != 0 && w.pool == SIFT_MPOOL_FAST && (db == 0 || w.db == db))
    }

    #[cfg(feature = "testing")]
    pub(super) fn watch_wakes(&mut self, self_pid: i32, wakes: &[i32]) {
        let Some(me) = self.worker.iter().find(|w| w.state == RUNNING && w.pid == self_pid) else { return };
        let to_self = wakes.iter().filter(|&&procno| procno == me.procno).count() as u64;
        self.watch.self_wakes += to_self;
        self.watch.peer_wakes += wakes.len() as u64 - to_self;
    }
}
