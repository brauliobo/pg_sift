//! The queue with its lock and the server around it: requests come in, workers are woken or started for them.

use super::claim::Settled;
use super::pick::Pick;
use super::request::{CMaintClaim, CMaintReq, CMaintRow, CMaintStatus, TIER_P0, TIER_P3};
use super::state::MaintState;
use super::view::arrange;
use super::workers::{NO_TICKET, Worker};
use crate::horizon_ring::CStandbyHorizon;
use crate::maint_shm_consts::{
    SIFT_ENQ_COALESCED, SIFT_KICK_DEFERRED, SIFT_KICK_NONE, SIFT_KICK_NOSLOT, SIFT_KICK_WOKE, SIFT_MPOOL_FAST,
    SIFT_MPOOL_HEAVY,
};
use crate::maint_shm_types::CMaintTicket;
use crate::pick_alg::defer_starved;
use crate::shm_defer::{DeferDbs, SIFT_MAINT_DEFER_US, SIFT_MAINT_FAIR_EVERY, pool_of_tier};
use crate::types::{MAX_WORKERS, UnconnectedReason};
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicI32, AtomicU32, AtomicU64, Ordering};
use sift_host::pg_consts::{
    PICK_BEST, PICK_FAIR, PICK_STARVED, PICK_UNSERVED, SIFT_KICK_SPAWNED, SIFT_MAINT_COALESCED_SHARDS,
    SIFT_MAINT_MODE_DYNAMIC, SIFT_MAINT_MODE_LAUNCHER, SIFT_MK_DERIVED_REFRESH,
};
use sift_shm::fmix32;

const HEAT_SLOTS: usize = 1024;
const CHECK_EVERY_US: i64 = 100_000;
const BGW_SAMPLE_TTL_US: i64 = 1_000_000;

/// The lock of the queue. A guard gives the state, and many processes may read at the same time.
pub trait StateLock {
    type Write<'a>: DerefMut<Target = MaintState>
    where
        Self: 'a;
    type Read<'a>: Deref<Target = MaintState>
    where
        Self: 'a;

    fn write(&self) -> Self::Write<'_>;
    fn read(&self) -> Self::Read<'_>;
}

/// What the queue asks of the server. None of it is called while the lock is held.
pub trait MaintHost {
    fn now(&self) -> i64;
    fn pid(&self) -> i32;
    fn procno(&self) -> i32;
    fn is_alive(&self, pid: i32) -> bool;
    fn spawn(&self, db: u32, ticket: CMaintTicket) -> bool;
    fn wake(&self, procno: i32);
    /// Whether cold work of a database must wait because its users are busy.
    fn defers_cold(&self, db: u32) -> bool;
    fn note_starved(&self, tier: u32, db: u32, now: i64);
    fn clear_starved(&self, tier: u32, db: u32, now: i64);
    /// Workers of other kinds that share the limit.
    fn other_workers(&self) -> i32;
    /// The number of workers the server has room for, `configured` at most.
    fn effective_max(&self, configured: i32) -> i32;
    fn max_derived_workers(&self) -> i32;
}

#[repr(C, align(128))]
#[derive(Debug)]
struct Line<T>(T);

/// The part of the table that processes use without the lock. All bytes zero is a valid value.
#[repr(C)]
#[derive(Debug)]
pub struct MaintCounters {
    /// Set when a worker of another build found this table. It stays at offset zero for all builds.
    pub incompatible: AtomicU32,
    pub tranche: AtomicI32,
    pub active_workers: AtomicU32,
    pub max_workers: AtomicU32,
    pub naptime_ms: AtomicU32,
    /// The number of the launcher among the processes, plus 1.
    pub launcher: AtomicU32,
    pub launcher_async: AtomicU32,
    /// Counts the sessions that ask the launcher for work while it is off for the server.
    pub session_gen: AtomicU32,
    pub wal_next: AtomicU64,
    last_reap_us: AtomicU64,
    heat_decayed_us: AtomicU64,
    bgw_sampled_us: AtomicU64,
    bgw_other: AtomicU32,
    coalesced: [Line<AtomicU64>; SIFT_MAINT_COALESCED_SHARDS],
    pub horizon: CStandbyHorizon,
    pub rss: RssCounters,
    heat: [AtomicU32; HEAT_SLOTS],
}

/// What the workers measured of their memory.
#[repr(C)]
#[derive(Debug, Default)]
pub struct RssCounters {
    pub checks: AtomicU64,
    pub trims: AtomicU64,
    pub released_bytes: AtomicU64,
    pub peak_bytes: AtomicU64,
    pub last_before: AtomicU64,
    pub last_after: AtomicU64,
    pub last_budget: AtomicU64,
}

impl RssCounters {
    /// In the order of the columns of the view.
    pub fn all(&self) -> [&AtomicU64; 7] {
        [
            &self.checks,
            &self.trims,
            &self.released_bytes,
            &self.peak_bytes,
            &self.last_before,
            &self.last_after,
            &self.last_budget,
        ]
    }
}

impl MaintCounters {
    fn heat_of(&self, rel: u32) -> &AtomicU32 {
        &self.heat[fmix32(rel) as usize % HEAT_SLOTS]
    }

    /// A relation was read.
    pub fn note_heat(&self, rel: u32) {
        self.heat_of(rel).fetch_add(1, Ordering::Relaxed);
    }

    /// Halves the reads of all relations once for each nap since the last time.
    fn cool_down(&self, now: i64) {
        let at = self.heat_decayed_us.load(Ordering::Relaxed);
        let nap = u64::from(self.naptime_ms.load(Ordering::Relaxed).max(1)) * 1000;
        let naps = now.wrapping_sub(at.cast_signed()).cast_unsigned() / nap;
        let mine =
            |at| self.heat_decayed_us.compare_exchange(at, now.cast_unsigned(), Ordering::AcqRel, Ordering::Relaxed);
        if naps == 0 || mine(at).is_err() {
            return;
        }
        for cell in &self.heat {
            cell.store(cell.load(Ordering::Relaxed) >> naps.min(31), Ordering::Relaxed);
        }
    }

    pub fn launcher(&self) -> Option<i32> {
        self.launcher.load(Ordering::Relaxed).checked_sub(1).map(|procno| procno as i32)
    }

    /// The background workers of others, counted by `count` when the last count is old.
    pub fn other_bgworkers(&self, now: i64, count: impl FnOnce() -> i32) -> i32 {
        let at = self.bgw_sampled_us.load(Ordering::Acquire).cast_signed();
        if at != 0 && (0..BGW_SAMPLE_TTL_US).contains(&(now - at)) {
            return self.bgw_other.load(Ordering::Relaxed).cast_signed();
        }
        let other = count();
        self.bgw_other.store(other.cast_unsigned(), Ordering::Relaxed);
        self.bgw_sampled_us.store(now.cast_unsigned(), Ordering::Release);
        other
    }

    fn max_workers(&self) -> i32 {
        self.max_workers.load(Ordering::Relaxed) as i32
    }

    fn coalesced(&self) -> u64 {
        self.coalesced.iter().map(|n| n.0.load(Ordering::Relaxed)).fold(0, u64::wrapping_add)
    }
}

/// The maintenance table in shared memory.
#[repr(C)]
#[derive(Debug)]
pub struct MaintShared<L> {
    pub counters: MaintCounters,
    pub lock: L,
}

/// The table as one process uses it.
#[derive(Debug)]
pub struct MaintTable<'a, L, H> {
    shared: &'a MaintShared<L>,
    host: H,
}

/// The state for writing. What others read without the lock is brought up to date at the end.
#[derive(Debug)]
pub struct Held<'a, L: StateLock + 'a> {
    state: L::Write<'a>,
    counters: &'a MaintCounters,
}

impl<'a, L: StateLock> Deref for Held<'a, L> {
    type Target = MaintState;

    fn deref(&self) -> &MaintState {
        &self.state
    }
}

impl<'a, L: StateLock> DerefMut for Held<'a, L> {
    fn deref_mut(&mut self) -> &mut MaintState {
        &mut self.state
    }
}

impl<'a, L: StateLock + 'a> Drop for Held<'a, L> {
    fn drop(&mut self) {
        self.counters.active_workers.store(self.state.active_workers, Ordering::Relaxed);
        self.counters.max_workers.store(self.state.max_workers, Ordering::Relaxed);
        self.counters.naptime_ms.store(self.state.naptime_ms, Ordering::Relaxed);
    }
}

/// How the choice of a kick ends.
enum Chosen {
    Nothing(u32),
    Rescan(u32),
    /// Only idle workers are woken.
    Wake,
    Request {
        db: u32,
        tier: u32,
        is_incr: bool,
        busy: bool,
    },
}

struct Choice {
    chosen: Chosen,
    wake: Vec<i32>,
    p0_blocked: Option<u32>,
    has_worker: bool,
}

/// How [`MaintTable::choose`] looks for a slot.
#[derive(Clone, Copy)]
struct Search {
    want: Pick,
    /// Counts against the limit of cold work.
    capped: bool,
    /// Every so often a claim goes to the oldest request.
    claims: bool,
}

impl<L: StateLock> MaintShared<L> {
    pub fn write(&self) -> Held<'_, L> {
        Held { state: self.lock.write(), counters: &self.counters }
    }

    pub fn read(&self) -> L::Read<'_> {
        self.lock.read()
    }
}

impl<'a, L: StateLock, H: MaintHost> MaintTable<'a, L, H> {
    pub fn new(shared: &'a MaintShared<L>, host: H) -> Self {
        Self { shared, host }
    }

    pub fn counters(&self) -> &'a MaintCounters {
        &self.shared.counters
    }

    pub fn write(&self) -> Held<'a, L> {
        self.shared.write()
    }

    pub fn read(&self) -> L::Read<'a> {
        self.shared.read()
    }

    fn want(&self, db: u32, allow_cold: bool, now: i64, mode: u32) -> Pick {
        Pick { db, allow_cold, borrow_incr: false, now, mode, max_derived: self.host.max_derived_workers() }
    }

    /// Puts a request into the queue.
    pub fn enqueue(&self, req: &CMaintReq) -> u32 {
        let (now, counters) = (self.host.now(), self.counters());
        counters.cool_down(now);
        let heat = counters.heat_of(req.rel).load(Ordering::Relaxed);
        if req.kind != SIFT_MK_DERIVED_REFRESH && self.read().covers(req, heat, now) {
            let shard = self.host.procno().unsigned_abs() as usize % SIFT_MAINT_COALESCED_SHARDS;
            counters.coalesced[shard].0.fetch_add(1, Ordering::Relaxed);
            return SIFT_ENQ_COALESCED;
        }
        self.write().enqueue(req, heat, now)
    }

    /// Finds a slot to serve. Asks the server about busy databases, without the lock in the meantime.
    fn choose<G: Deref<Target = MaintState>>(
        &self,
        lock: impl Fn() -> G,
        mut held: G,
        search: Search,
        defer: &mut DeferDbs,
    ) -> (G, Option<usize>) {
        let now = search.want.now;
        let pick = |q: &MaintState, defer: &DeferDbs| {
            let mut want = if search.capped { q.capped(search.want) } else { search.want };
            if search.claims && q.claim_seq.wrapping_add(1).is_multiple_of(SIFT_MAINT_FAIR_EVERY) {
                want.mode = PICK_FAIR;
            }
            q.pick(&want, Some(defer))
        };
        let settled = |q: &MaintState, i: usize| !q.is_cold(i) || defer_starved(q.first_due[i], now);
        loop {
            let Some(i) = pick(&held, defer) else { return (held, None) };
            if settled(&held, i) {
                return (held, Some(i));
            }
            let db = held.slot[i].db;
            drop(held);
            let deferred = self.host.defers_cold(db);
            held = lock();
            if deferred {
                defer.add(db);
                continue;
            }
            let again = pick(&held, defer);
            if again.is_none_or(|i| settled(&held, i) || held.slot[i].db == db) {
                return (held, again);
            }
        }
    }

    /// Takes the next request for this process, within the limits of the pacer if `pace`.
    pub fn claim(&self, db: u32, allow_cold: bool, pace: bool) -> Option<CMaintClaim> {
        let now = self.host.now();
        let mut held = self.write();
        let want = self.want(db, allow_cold, now, PICK_BEST);
        let found;
        if pace {
            if !held.may_claim() {
                return None;
            }
            let search = Search { want, capped: true, claims: true };
            (held, found) = self.choose(|| self.write(), held, search, &mut DeferDbs::default());
        } else {
            let mut want = held.capped(want);
            if held.claim_seq.wrapping_add(1).is_multiple_of(SIFT_MAINT_FAIR_EVERY) {
                want.mode = PICK_FAIR;
            }
            found = held.pick(&want, None);
        }
        let claim = held.claim_slot(found?, self.host.pid(), now)?;
        let drained = held.tier_drained(claim.db, claim.tier as u8);
        drop(held);
        if drained {
            self.host.clear_starved(claim.tier, claim.db, now);
        }
        Some(claim)
    }

    /// Ends a claim. False when it was taken away from this process.
    pub fn complete(&self, claim: &CMaintClaim, outcome: u32) -> bool {
        let (now, pid) = (self.host.now(), self.host.pid());
        let mut held = self.write();
        let wakes = held.holders(Some((claim.db, claim.rel)));
        let done = held.complete(claim, pid, outcome, now);
        drop(held);
        if done {
            wakes.into_iter().for_each(|procno| self.host.wake(procno));
        }
        done
    }

    /// Whether another database has work for a worker that serves `db`.
    pub fn other_db_waits(&self, db: u32, mode: u32) -> bool {
        let search = Search { want: self.want(db, true, self.host.now(), mode), capped: false, claims: false };
        self.choose(|| self.read(), self.read(), search, &mut DeferDbs::default()).1.is_some()
    }

    /// Serves requests of `db` until there is none, `max_steps` ran or others need the worker. `pause` runs after
    /// each step and tells whether to stop. Gives the number of steps and whether the worker shall yield.
    pub fn run<E>(
        &self,
        db: u32,
        max_steps: u32,
        mut step: impl FnMut(&CMaintClaim) -> Result<u32, E>,
        mut pause: impl FnMut(u32) -> Result<bool, E>,
    ) -> Result<(u32, bool), E> {
        let mut next_check = 0;
        for steps in 1..=max_steps {
            let Some(claim) = self.claim(db, true, true) else {
                return Ok((steps - 1, steps == 1 && self.other_db_waits(0, PICK_UNSERVED)));
            };
            self.complete(&claim, step(&claim)?);
            let pauses = pause(claim.tier)?;
            let now = self.host.now();
            if pauses || (now >= next_check && self.other_db_waits(db, PICK_STARVED)) {
                return Ok((steps, true));
            }
            if now >= next_check {
                next_check = now + CHECK_EVERY_US;
            }
        }
        Ok((max_steps, false))
    }

    pub fn has_work(&self, db: u32, allow_cold: bool) -> bool {
        let (now, max_derived) = (self.host.now(), self.host.max_derived_workers());
        self.read().has_work(db, allow_cold, now, max_derived)
    }

    pub fn due_soon(&self, db: u32) -> bool {
        let (now, max_derived) = (self.host.now(), self.host.max_derived_workers());
        self.read().due_soon(db, now.wrapping_add(SIFT_MAINT_DEFER_US), max_derived)
    }

    /// How long a worker of `db` may sleep, `nap_ms` at most.
    pub fn next_nap_ms(&self, db: u32, nap_ms: i64) -> i64 {
        if nap_ms <= 1 {
            return nap_ms;
        }
        let (now, max_derived) = (self.host.now(), self.host.max_derived_workers());
        let horizon = now.saturating_add(nap_ms.saturating_mul(1000));
        let next = self.read().next_due(db, now, horizon, max_derived);
        next.filter(|at| (now + 1..horizon).contains(at)).map_or(nap_ms, |at| ((at - now + 999) / 1000).max(1))
    }

    fn starts_blocked(&self) -> bool {
        self.counters().incompatible.load(Ordering::Relaxed) != 0
    }

    /// Whether the table belongs to another build, so that no worker may start.
    pub fn refuses_workers(&self) -> bool {
        let blocked = self.starts_blocked();
        if blocked {
            self.write().clear_starting();
        }
        blocked
    }

    fn effective_max(&self) -> i32 {
        self.host.effective_max(self.counters().max_workers())
    }

    pub fn worker_started(&self, ticket: CMaintTicket, who: Worker) -> bool {
        let blocked = self.starts_blocked();
        self.write().worker_started(ticket, who, blocked)
    }

    /// Reserves a place for a worker of `db`. The ticket has no place when there is no room.
    pub fn reserve(&self, db: u32, tier: u32) -> CMaintTicket {
        let (now, limit) = (self.host.now(), self.effective_max());
        if self.starts_blocked() {
            return NO_TICKET;
        }
        let ticket = self.write().reserve(db, tier, now, limit, pool_of_tier(tier));
        self.within_shared_limit(ticket)
    }

    /// Cancels a ticket when the workers of other kinds left no room for it.
    fn within_shared_limit(&self, ticket: CMaintTicket) -> CMaintTicket {
        let active = self.counters().active_workers.load(Ordering::Relaxed) as i32;
        if ticket.worker < 0 || active + self.host.other_workers() <= self.counters().max_workers() {
            return ticket;
        }
        self.write().cancel(ticket);
        NO_TICKET
    }

    fn spawn(&self, db: u32, ticket: CMaintTicket) -> bool {
        let started = self.host.spawn(db, ticket);
        let mut held = self.write();
        if started {
            held.stats.spawned += 1;
        } else {
            held.stats.spawn_failed += 1;
            held.cancel(ticket);
        }
        started
    }

    /// Wakes or starts a worker for the best request.
    pub fn kick(&self) -> u32 {
        self.kick_but(0)
    }

    fn choose_kick(&self, now: i64, defer: &mut DeferDbs) -> Choice {
        let skip = defer.skip;
        let max_derived = self.host.max_derived_workers();
        let search =
            |db, allow_cold, mode| Search { want: self.want(db, allow_cold, now, mode), capped: true, claims: false };
        let (held, best) = self.choose(|| self.read(), self.read(), search(0, true, PICK_BEST), defer);
        let mut choice = Choice {
            chosen: Chosen::Wake,
            wake: Vec::new(),
            p0_blocked: held.p0_blocked_by_lower(now),
            has_worker: false,
        };
        let Some(best) = best else {
            let none = if !defer.is_empty() { SIFT_KICK_DEFERRED } else { SIFT_KICK_NONE };
            choice.chosen = held.next_rescan(now, skip).map_or(Chosen::Nothing(none), Chosen::Rescan);
            return choice;
        };
        let (best_db, best_tier) = (held.slot[best].db, held.slot[best].tier());
        if best_db != skip {
            choice.wake = held.idle_workers(best_db, self.host.pid());
        }
        let limit = held.max_workers as i32;
        let cold_has_room = limit < 2 || held.workers_taken() + 1 < limit;
        let mut turn = held.spawn_seq.wrapping_add(1).is_multiple_of(SIFT_MAINT_FAIR_EVERY);
        let (mut held, mut other) = (held, None);
        if turn {
            (held, other) = self.choose(|| self.read(), held, search(best_db, true, PICK_STARVED), defer);
            turn = other.is_some();
        }
        if !turn {
            (held, other) = self.choose(|| self.read(), held, search(0, cold_has_room, PICK_UNSERVED), defer);
        }
        let mut busy = false;
        let mut chosen = other.filter(|&i| turn || best_tier > TIER_P0 || held.slot[i].tier() == TIER_P0);
        let may_go_cold = |defer: &DeferDbs, db: u32| !defer.has(db);
        if chosen.is_none() {
            if best_db != skip && held.needs_worker(best_db, may_go_cold(defer, best_db), now, max_derived) {
                busy = true;
                chosen = Some(best).filter(|&i| held.slot[i].is_queued());
            } else if other.is_some() {
                chosen = other;
            } else if best_tier == TIER_P0 && held.has_lower_claim(TIER_P0) {
                choice.p0_blocked = Some(best_db);
            }
        }
        let request = |q: &MaintState, i: usize, busy: bool| {
            let s = &q.slot[i];
            Chosen::Request { db: s.db, tier: s.tier(), is_incr: q.is_derived_incr(s), busy }
        };
        if let Some(i) = chosen {
            choice.chosen = request(&held, i, busy);
        }
        let hot =
            matches!(choice.chosen, Chosen::Request { tier: TIER_P0, .. } | Chosen::Request { is_incr: true, .. });
        if !hot
            && !held.pool_has_slot(limit, SIFT_MPOOL_HEAVY)
            && held.can_borrow_fast(limit, now)
            && held.pool_has_slot(limit, SIFT_MPOOL_FAST)
            && let Some(i) = held.pick_derived_incr(now, defer, max_derived)
        {
            let db = held.slot[i].db;
            let served = held.worker_of_db(db);
            if !served || held.needs_worker(db, may_go_cold(defer, db), now, max_derived) {
                choice.chosen = request(&held, i, served);
            }
        }
        if let Chosen::Request { db, busy, .. } = choice.chosen {
            choice.has_worker = busy || held.worker_of_db(db);
        }
        choice
    }

    fn note_starved(&self, tier: u32, db: Option<u32>, now: i64) {
        if let Some(db) = db {
            self.host.note_starved(tier, db, now);
        }
    }

    fn kick_but(&self, skip: u32) -> u32 {
        let now = self.host.now();
        if self.refuses_workers() {
            return SIFT_KICK_NONE;
        }
        self.reap_due(now);
        let mut defer = DeferDbs::but(skip, 0);
        let choice = self.choose_kick(now, &mut defer);
        if let Chosen::Nothing(result) = choice.chosen {
            self.note_starved(TIER_P0, choice.p0_blocked, now);
            return result;
        }
        let (mut result, mut ticket, mut lower_claimed) = (SIFT_KICK_WOKE, NO_TICKET, false);
        let (db, tier, busy) = match choice.chosen {
            Chosen::Request { db, tier, busy, .. } => (db, tier, busy),
            Chosen::Rescan(db) => (db, TIER_P3, false),
            _ => (0, TIER_P0, false),
        };
        if db != 0 {
            let deferred = matches!(choice.chosen, Chosen::Request { .. })
                && (defer.has(db) || (choice.has_worker && self.host.defers_cold(db)));
            let (limit, max_derived) = (self.effective_max(), self.host.max_derived_workers());
            let mut held = self.write();
            lower_claimed = held.has_lower_claim(tier);
            let pool = match choice.chosen {
                Chosen::Request { is_incr, .. } => {
                    let pool = held.kick_pool(tier, is_incr, limit, now);
                    let urgent = pool == SIFT_MPOOL_FAST && tier == TIER_P0 && !deferred;
                    let needed = held.needs_worker(db, !deferred, now, max_derived)
                        || (urgent && held.needs_fast_worker(db, now));
                    needed.then_some(pool)
                }
                _ => {
                    let needed = held.rescan_needed && !held.worker_of_db(db);
                    result = if needed { result } else { SIFT_KICK_NONE };
                    needed.then_some(SIFT_MPOOL_HEAVY)
                }
            };
            if let Some(pool) = pool {
                ticket = held.reserve(db, tier, now, limit, pool);
                result = if ticket.worker >= 0 { SIFT_KICK_SPAWNED } else { SIFT_KICK_NOSLOT };
                held.spawn_seq = held.spawn_seq.wrapping_add(u32::from(ticket.worker >= 0));
            }
        }
        if result == SIFT_KICK_SPAWNED {
            ticket = self.within_shared_limit(ticket);
            result = if ticket.worker >= 0 { SIFT_KICK_SPAWNED } else { SIFT_KICK_NOSLOT };
        }
        #[cfg(feature = "testing")]
        if !choice.wake.is_empty() {
            self.write().watch_wakes(self.host.pid(), &choice.wake);
        }
        choice.wake.iter().for_each(|&procno| self.host.wake(procno));
        self.note_starved(TIER_P0, choice.p0_blocked, now);
        if result == SIFT_KICK_SPAWNED && !self.spawn(db, ticket) {
            result = SIFT_KICK_NOSLOT;
        }
        if result != SIFT_KICK_NOSLOT {
            return result;
        }
        if !busy || (tier == TIER_P0 && lower_claimed) {
            self.host.note_starved(tier, db, now);
        }
        if busy { SIFT_KICK_WOKE } else { SIFT_KICK_NOSLOT }
    }

    /// Puts a request into the queue and sees to it that a worker comes.
    pub fn request(&self, mode: u32, req: &CMaintReq) -> u32 {
        let result = self.enqueue(req);
        if mode == SIFT_MAINT_MODE_DYNAMIC || (mode > SIFT_MAINT_MODE_DYNAMIC && result != SIFT_ENQ_COALESCED) {
            self.dispatch(mode, 0);
        }
        result
    }

    /// Starts a worker for a request that is delayed or whose database is busy, so that it is there in time.
    fn kick_deferred(&self, skip: u32, kick: u32) -> u32 {
        let now = self.host.now();
        let defer = DeferDbs::but(skip, i64::MAX);
        let held = self.read();
        let waits = kick == SIFT_KICK_DEFERRED || held.delay.top().is_some();
        let want = self.want(0, true, now, PICK_UNSERVED);
        let found = if waits { held.pick(&want, Some(&defer)) } else { None };
        let Some((db, tier)) = found.map(|i| (held.slot[i].db, held.slot[i].tier())) else { return SIFT_KICK_NONE };
        drop(held);
        let ticket = self.reserve(db, tier);
        if ticket.worker >= 0 && self.spawn(db, ticket) { SIFT_KICK_SPAWNED } else { SIFT_KICK_NOSLOT }
    }

    fn dispatch_one(&self, mode: u32, skip: u32) -> u32 {
        let kick = self.kick_but(skip);
        if mode != SIFT_MAINT_MODE_DYNAMIC {
            return kick;
        }
        let active = || self.counters().active_workers.load(Ordering::Relaxed);
        let before = active();
        let kick = if matches!(kick, SIFT_KICK_WOKE | SIFT_KICK_NOSLOT) && before > 0 {
            self.reap();
            if active() < before { self.kick_but(skip) } else { kick }
        } else {
            kick
        };
        if matches!(kick, SIFT_KICK_DEFERRED | SIFT_KICK_NONE) { self.kick_deferred(skip, kick) } else { kick }
    }

    /// Sees to it that workers serve the queue: the launcher does, or this process starts them. None for `skip`.
    pub fn dispatch(&self, mode: u32, skip: u32) {
        if mode == SIFT_MAINT_MODE_LAUNCHER
            && let Some(procno) = self.counters().launcher()
        {
            return self.host.wake(procno);
        }
        for _ in 0..MAX_WORKERS {
            if self.dispatch_one(mode, skip) != SIFT_KICK_SPAWNED {
                break;
            }
        }
    }

    /// A worker that could end asks whether it shall. If so its place is free or has a successor.
    pub fn hand_over(&self, ticket: &mut CMaintTicket, who: Worker, yielded: bool) -> bool {
        let max_derived = self.host.max_derived_workers();
        let mut held = self.write();
        let due = held.due_soon(who.db, i64::MAX, max_derived);
        if due && !yielded {
            return false;
        }
        held.hand_over(*ticket);
        drop(held);
        if !due || self.dispatch_one(SIFT_MAINT_MODE_DYNAMIC, who.db) == SIFT_KICK_SPAWNED {
            return true;
        }
        !self.write().take_back(ticket, who)
    }

    /// A worker ends before it reached its database.
    pub fn unconnected(&self, ticket: CMaintTicket, db: u32, why: UnconnectedReason) {
        let now = self.host.now();
        let mut held = self.write();
        match why {
            UnconnectedReason::DbGone => held.purge_db(db),
            UnconnectedReason::Failed => held.db_connect_failed(now, db),
            UnconnectedReason::Terminated => {}
        }
        held.cancel(ticket);
        drop(held);
        self.dispatch(SIFT_MAINT_MODE_DYNAMIC, if why == UnconnectedReason::Terminated { db } else { 0 });
    }

    fn wake_holders(&self, held: Held<'_, L>, reclaimed: usize) -> usize {
        let wakes = if reclaimed > 0 { held.holders(None) } else { Vec::new() };
        drop(held);
        wakes.into_iter().for_each(|procno| self.host.wake(procno));
        reclaimed
    }

    /// Gives back what a process has claimed.
    pub fn release_pid(&self, pid: i32, failed: bool) -> usize {
        let now = self.host.now();
        let mut held = self.write();
        let reclaimed = held.release_pid(pid, failed, now);
        self.wake_holders(held, reclaimed)
    }

    /// Takes back what dead processes have.
    pub fn reap(&self) -> usize {
        let now = self.host.now();
        let held = self.read();
        if held.is_idle() && held.rel_holds_active == 0 {
            return 0;
        }
        let owners = held.owners(now);
        drop(held);
        let dead: Vec<i32> = owners.pids.iter().copied().filter(|&pid| !self.host.is_alive(pid)).collect();
        if dead.is_empty() && !owners.lapsed {
            return 0;
        }
        let mut held = self.write();
        let reclaimed = held.reap(&owners, &dead, now);
        self.wake_holders(held, reclaimed)
    }

    /// Looks for dead processes when the last look is old.
    pub fn reap_due(&self, now: i64) {
        let last_reap = &self.counters().last_reap_us;
        let last = last_reap.load(Ordering::Relaxed);
        let due = last == 0 || now - last.cast_signed() >= CHECK_EVERY_US;
        if due && last_reap.compare_exchange(last, now.cast_unsigned(), Ordering::AcqRel, Ordering::Relaxed).is_ok() {
            self.reap();
        }
    }

    /// Drops the requests of a relation that `settled` tells useless, or all.
    pub fn purge_rel(&self, db: u32, rel: u32, settled: Option<Settled<'_>>) {
        self.write().purge_rel(db, rel, settled);
    }

    pub fn status(&self) -> CMaintStatus {
        self.read().status(self.counters().coalesced())
    }

    /// The rows of the queue in the order of the views.
    pub fn snapshot(&self) -> (Vec<CMaintRow>, CMaintStatus) {
        let (now, max_derived) = (self.host.now(), self.host.max_derived_workers());
        let held = self.read();
        let (mut rows, status) = (held.rows(now, max_derived), held.status(self.counters().coalesced()));
        drop(held);
        arrange(&mut rows, now, |db| self.host.defers_cold(db));
        (rows, status)
    }

    /// Whether a step of this tier shall stop because urgent work has no worker.
    pub fn interrupts(&self, tier: u32, progressed: bool) -> bool {
        let now = self.host.now();
        progressed && tier > TIER_P0 && self.read().p0_starving(now)
    }
}
