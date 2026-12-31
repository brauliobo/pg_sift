//! Which queued request a worker serves next, and which one deserves a new worker.

use super::databases::DbDir;
use super::heaps::{HeapKind, heap_cmp_slot};
use super::request::{REFRESH_BUILDING_FAST, REFRESH_BUILDING_SCOPE, TIER_P0, TIER_P1};
use super::state::{MaintState, Slot, SlotHeap};
use crate::maint_shm_consts::{SIFT_MPOOL_HEAVY, SIFT_PHASE_SCOPE_REFRESH, SIFT_SKIP_DEBOUNCE, SIFT_SKIP_PEER};
use crate::pick_alg::{
    CAdmission, CLAIM_HEAVY_BIT as HEAVY, CLAIM_INDEX_MASK, CLAIM_RELATION_BIT as RELATION, HeapFrontierCore,
    PICK_CLAIM_SLOTS, PICK_DB_SLOTS, claim_hash_start, db_index, defer_starved,
};
use crate::shm_defer::{DeferDbs, SIFT_MAINT_DERIVED_INCR_BYTES, SIFT_MK_L0_SETTLE, pool_of_tier};
use crate::types::{MaintKind, STARVED_NAPS};
use sift_host::pg_consts::{
    PICK_FAIR, PICK_STARVED, PICK_UNSERVED, SIFT_MK_DERIVED_REFRESH, SIFT_SKIP_CAP_REACHED, SIFT_SKIP_NONE,
    SIFT_SKIP_PAUSED,
};

/// What a pick may take. `db` 0 is any database.
#[derive(Copy, Clone, Debug, Default)]
pub struct Pick {
    pub db: u32,
    pub allow_cold: bool,
    /// Lets a cold refresh run that only adds rows, although no other cold request may.
    pub borrow_incr: bool,
    pub now: i64,
    pub mode: u32,
    /// Refreshes that may run at the same time.
    pub max_derived: i32,
}

/// The relations and partitions that workers are busy with.
struct Claims {
    table: [u32; PICK_CLAIM_SLOTS],
    mask: usize,
    derived_left: i32,
}

#[cfg(feature = "testing")]
thread_local! {
    static CANDIDATES: core::cell::Cell<u64> = const { core::cell::Cell::new(0) };
}

/// How many slots this thread has looked at to choose one.
#[cfg(feature = "testing")]
pub fn candidates() -> u64 {
    CANDIDATES.get()
}

fn is_derived(s: &Slot) -> bool {
    s.kind() == SIFT_MK_DERIVED_REFRESH
}

pub(super) fn runnable(s: &Slot, db: u32, allow_cold: bool, now: i64) -> bool {
    s.is_queued() && s.not_before <= now && (db == 0 || s.db == db) && (allow_cold || s.tier() <= TIER_P1)
}

/// The partition a claim is for, 0 for the whole relation.
fn claim_part(s: &Slot) -> u64 {
    if MaintKind::from_u8(s.kind).is_part_parallel(s.part_id) { s.part_id } else { 0 }
}

impl MaintState {
    /// Whether a refresh is one that only adds rows.
    pub(super) fn is_derived_incr(&self, s: &Slot) -> bool {
        if !is_derived(s) || s.quanta > 0 {
            return false;
        }
        if !s.is_claimed() {
            return true;
        }
        let live = &self.live[usize::from(s.active_pos)];
        s.phase != SIFT_PHASE_SCOPE_REFRESH
            && s.total <= 1
            && live.total <= 1
            && s.bytes_written.saturating_add(live.bytes_written) < SIFT_MAINT_DERIVED_INCR_BYTES
    }

    fn older(&self, i: usize, best: Option<usize>) -> bool {
        best.is_none_or(|b| (self.slot[i].enqueued_at, i) < (self.slot[b].enqueued_at, b))
    }

    fn refresh_rank(&self, i: usize) -> i32 {
        if !is_derived(&self.slot[i]) {
            return 0;
        }
        match self.part_key[i].refresh().flags {
            f if (f & REFRESH_BUILDING_FAST) != 0 => i32::from(self.slot[i].quanta == 0),
            f if (f & REFRESH_BUILDING_SCOPE) != 0 => -1,
            _ => 0,
        }
    }

    fn serves_before(&self, i: usize, best: Option<usize>) -> bool {
        let Some(b) = best else { return true };
        let (s, other) = (&self.slot[i], &self.slot[b]);
        let urgent = s.tier() == TIER_P0;
        if urgent != (other.tier() == TIER_P0) {
            return urgent;
        }
        if urgent && s.score != other.score {
            return s.score > other.score;
        }
        if is_derived(s) && is_derived(other) {
            let (rank, best_rank) = (self.refresh_rank(i), self.refresh_rank(b));
            if rank != best_rank {
                return rank > best_rank;
            }
        }
        self.older(i, best)
    }

    /// Whether the base of a refresh is about to settle, which would make the refresh do its work twice.
    fn base_settling(&self, i: usize, now: i64) -> bool {
        let s = &self.slot[i];
        if !is_derived(s) {
            return false;
        }
        let base = self.part_key[i].refresh().base;
        let settles = |s: &Slot| s.kind() == SIFT_MK_L0_SETTLE;
        base != 0
            && (self.claimed_slots().any(|c| c.is_of(s.db, base) && settles(c))
                || self.of_rel(s.db, base).map(|i| &self.slot[i]).any(|c| settles(c) && runnable(c, 0, true, now)))
    }

    fn claim_place(&self, c: &Claims, s: &Slot, part: u64, flags: u32) -> usize {
        let mut p = claim_hash_start(s.db, s.rel, part, flags, c.mask);
        while c.table[p] != 0 {
            let held = &self.slot[((c.table[p] & CLAIM_INDEX_MASK) - 1) as usize];
            if held.is_of(s.db, s.rel)
                && (c.table[p] & !CLAIM_INDEX_MASK) == flags
                && (flags != 0 || claim_part(held) == part)
            {
                break;
            }
            p = (p + 1) & c.mask;
        }
        p
    }

    fn derived_left(&self, max_derived: i32) -> i32 {
        max_derived - self.claimed_slots().filter(|s| is_derived(s)).count() as i32
    }

    fn claims(&self, max_derived: i32) -> Claims {
        let mask = (4 * self.claimed().len()).max(1).next_power_of_two().min(PICK_CLAIM_SLOTS) - 1;
        let mut c = Claims { table: [0; PICK_CLAIM_SLOTS], mask, derived_left: self.derived_left(max_derived) };
        for (k, &i) in self.claimed().iter().enumerate() {
            let (s, entry) = (&self.slot[usize::from(i)], u32::from(i) + 1);
            let keys = [(claim_part(s), 0), (0, RELATION), (0, HEAVY)];
            for (part, flags) in keys.into_iter().take(2 + usize::from(self.live[k].pool == SIFT_MPOOL_HEAVY)) {
                let p = self.claim_place(&c, s, part, flags);
                c.table[p] = entry | flags;
            }
        }
        c
    }

    /// Whether a worker is busy with something that a claim of `s` would disturb.
    fn stepped(&self, c: &Claims, s: &Slot) -> bool {
        let taken = |part, flags| c.table[self.claim_place(c, s, part, flags)] != 0;
        if c.mask == 0 {
            return false;
        }
        if pool_of_tier(s.tier()) == SIFT_MPOOL_HEAVY && taken(0, HEAVY) {
            return true;
        }
        match claim_part(s) {
            0 => taken(0, RELATION),
            part => taken(0, 0) || taken(part, 0),
        }
    }

    fn is_free(&self, c: &Claims, i: usize, db: u32, allow_cold: bool, now: i64) -> bool {
        #[cfg(feature = "testing")]
        CANDIDATES.set(CANDIDATES.get() + 1);
        let s = &self.slot[i];
        runnable(s, db, allow_cold, now)
            && !self.rel_held(s.db, s.rel)
            && !self.stepped(c, s)
            && !self.base_settling(i, now)
    }

    /// The databases that need no new worker: they have one, or none may start.
    fn served_dbs(&self, now: i64) -> [u32; PICK_DB_SLOTS] {
        let mut dbs = [0; PICK_DB_SLOTS];
        let served = self.worker.iter().filter(|w| w.state != 0).map(|w| w.db);
        for db in served.chain(self.blocked_dbs(now)) {
            let p = db_index(&dbs, db);
            dbs[p] = db;
        }
        dbs
    }

    fn by_order<'a>(&'a self, heap: &'a SlotHeap, kind: HeapKind) -> InOrder<'a> {
        InOrder { slots: &self.slot, kind, core: HeapFrontierCore::new(heap.as_slice()) }
    }

    /// The slot to serve next, or none.
    pub fn pick(&self, want: &Pick, defer: Option<&DeferDbs>) -> Option<usize> {
        let mut want = *want;
        let one_db = want.db != 0 && want.mode != PICK_STARVED;
        if one_db && defer.is_some_and(|d| !d.cold_exhausted && d.has(want.db)) {
            let starved = |i: usize| self.is_cold(i) && defer_starved(self.first_due[i], want.now);
            if self.dirs_complete() && !self.of_dir(self.dir_of(want.db)).any(starved) {
                want.allow_cold = false;
                want.borrow_incr = false;
            }
        }
        let hot = self.queued_tier[TIER_P0 as usize] + self.queued_tier[TIER_P1 as usize];
        if self.nqueued == 0 || (hot == 0 && !want.allow_cold && !want.borrow_incr) {
            return None;
        }
        let claims = self.claims(want.max_derived);
        want.borrow_incr &= claims.derived_left > 0;
        let spawn = matches!(want.mode, PICK_UNSERVED | PICK_STARVED);
        let search = Search {
            q: self,
            served: spawn.then(|| self.served_dbs(want.now)),
            ready_by: defer.map(|d| d.ready_by).filter(|&at| at != 0).unwrap_or(want.now),
            min_age: if spawn { i64::from(STARVED_NAPS) * i64::from(self.naptime_ms) * 1000 } else { 0 },
            claims,
            defer,
            want,
        };
        if !one_db || !self.dirs_complete() {
            return search.run().unwrap_or_else(|| search.all(self.queued().iter().map(|&i| usize::from(i))));
        }
        let dir = self.dir_of(want.db)?;
        if !want.allow_cold && !want.borrow_incr && dir.count == dir.cold_count {
            return None;
        }
        let few = dir.count <= 128 || dir.count.saturating_mul(4) < self.nqueued;
        let found = if few { None } else { search.run() };
        found.unwrap_or_else(|| search.all(self.of_dir(Some(dir))))
    }

    pub(super) fn has_due_p0(&self, db: u32, now: i64) -> bool {
        if self.queued_tier[TIER_P0 as usize] == 0 {
            return false;
        }
        let due = |i: usize| {
            let s = &self.slot[i];
            s.tier() == TIER_P0
                && runnable(s, db, true, now)
                && !self.rel_held(s.db, s.rel)
                && !self.db_blocked(s.db, now)
        };
        let (hot, mut overflowed) = (&self.ready_max[0], false);
        if hot.top().is_some_and(|i| self.slot[i].tier() == TIER_P0) {
            if db == 0 && self.rel_holds_active == 0 && self.dbstate_active == 0 {
                return true;
            }
            let mut order = self.by_order(hot, HeapKind::ReadyMax);
            if order.by_ref().take_while(|&i| self.slot[i].tier() == TIER_P0).any(due) {
                return true;
            }
            overflowed |= order.core.overflowed;
        }
        let mut order = self.by_order(&self.delay, HeapKind::Delay);
        if order.by_ref().take_while(|&i| self.slot[i].not_before <= now).any(due) {
            return true;
        }
        overflowed |= order.core.overflowed;
        overflowed && self.queued().iter().any(|&i| due(usize::from(i)))
    }

    /// The list of one database, when the index has it. `None` in the inside: look at all queued slots.
    fn dir_scope(&self, db: u32) -> Option<Option<&DbDir>> {
        if db == 0 || !self.dirs_complete() { Some(None) } else { self.dir_of(db).map(Some) }
    }

    fn in_scope(&self, dir: Option<&DbDir>, mut f: impl FnMut(usize) -> bool) -> bool {
        match dir {
            Some(_) => self.of_dir(dir).any(f),
            None => self.queued().iter().any(|&i| f(usize::from(i))),
        }
    }

    /// Whether the scope is the whole queue and no refresh or pause limits it.
    fn is_plain(&self, db: u32, dir: Option<&DbDir>, derived_left: i32) -> bool {
        derived_left > 0 && self.rel_holds_active == 0 && (db == 0 || dir.is_some_and(|d| d.count == self.nqueued))
    }

    pub(super) fn due_soon(&self, db: u32, horizon: i64, max_derived: i32) -> bool {
        let Some(dir) = self.dir_scope(db).filter(|_| self.nqueued > 0) else { return false };
        let derived_left = self.derived_left(max_derived);
        if self.is_plain(db, dir, derived_left) {
            return self.ready_max.iter().any(|h| h.top().is_some())
                || self.delay.top().is_some_and(|i| self.slot[i].not_before <= horizon);
        }
        self.in_scope(dir, |i| {
            let s = &self.slot[i];
            (!is_derived(s) || derived_left > 0) && runnable(s, db, true, horizon) && !self.rel_held(s.db, s.rel)
        })
    }

    /// The first time between `now` and `horizon` at which a delayed request may run.
    pub fn next_due(&self, db: u32, now: i64, horizon: i64, max_derived: i32) -> Option<i64> {
        let first = self.slot[self.delay.top()?].not_before;
        let dir = self.dir_scope(db).filter(|_| first < horizon)?;
        let derived_left = self.derived_left(max_derived);
        if first > now && self.is_plain(db, dir, derived_left) {
            return Some(first);
        }
        let due = |i: usize| {
            let s = &self.slot[i];
            (s.not_before > now
                && s.not_before < horizon
                && (!is_derived(s) || derived_left > 0)
                && runnable(s, db, true, horizon)
                && !self.rel_held(s.db, s.rel))
            .then_some(s.not_before)
        };
        match dir {
            Some(_) => self.of_dir(dir).filter_map(due).min(),
            None => self.delay.as_slice().iter().filter_map(|&i| due(usize::from(i))).min(),
        }
    }

    /// Whether the workers of a database are fewer than the requests they could serve now.
    pub(super) fn needs_worker(&self, db: u32, allow_cold: bool, now: i64, max_derived: i32) -> bool {
        let Some(dir) = self.dir_scope(db).filter(|_| !self.db_blocked(db, now)) else { return false };
        let workers = self.db_workers(db);
        if !allow_cold && (workers > 0 || dir.is_some_and(|d| d.count == d.cold_count)) {
            return false;
        }
        let claims = self.claims(max_derived);
        let mut derived_left = claims.derived_left;
        let mut idle = workers - self.claimed_slots().filter(|s| s.db == db).count() as i32;
        idle < 0
            || self.in_scope(dir, |i| {
                if self.is_free(&claims, i, db, allow_cold, now) {
                    let derived = is_derived(&self.slot[i]);
                    idle -= i32::from(!derived || derived_left > 0);
                    derived_left -= i32::from(derived);
                }
                idle < 0
            })
    }

    /// The oldest refresh that only adds rows, first of a database without a worker.
    pub(super) fn pick_derived_incr(&self, now: i64, defer: &DeferDbs, max_derived: i32) -> Option<usize> {
        if self.nqueued == 0 || max_derived <= 0 {
            return None;
        }
        let claims = self.claims(max_derived);
        if claims.derived_left <= 0 {
            return None;
        }
        let served = self.served_dbs(now);
        let mut oldest = [None; 2];
        for i in self.queued().iter().map(|&i| usize::from(i)) {
            let s = &self.slot[i];
            if !self.is_derived_incr(s)
                || !self.is_free(&claims, i, 0, true, now)
                || s.db == defer.skip
                || (!defer_starved(self.first_due[i], now) && defer.has(s.db))
            {
                continue;
            }
            let best = &mut oldest[usize::from(served[db_index(&served, s.db)] != 0)];
            if self.older(i, *best) {
                *best = Some(i);
            }
        }
        oldest[0].or(oldest[1])
    }

    pub(super) fn admission(&self, now: i64, max_derived: i32) -> CAdmission {
        let c = self.claims(max_derived);
        CAdmission { claims: c.table, mask: c.mask as u32, derived_avail: c.derived_left, now }
    }

    /// Why a queued slot does not run now.
    pub(super) fn admission_blocker(&self, a: &CAdmission, i: usize) -> u32 {
        let s = &self.slot[i];
        let claims = Claims { table: a.claims, mask: a.mask as usize, derived_left: a.derived_avail };
        if s.not_before > a.now {
            SIFT_SKIP_DEBOUNCE
        } else if self.rel_held(s.db, s.rel) {
            SIFT_SKIP_PAUSED
        } else if self.stepped(&claims, s) {
            SIFT_SKIP_PEER
        } else if is_derived(s) && a.derived_avail <= 0 {
            SIFT_SKIP_CAP_REACHED
        } else {
            SIFT_SKIP_NONE
        }
    }

    /// The limit of workers, and how many urgent requests and refreshes are claimed.
    pub fn claimed_now(&self) -> (u32, u32, u32) {
        let urgent = self.claimed_slots().filter(|s| s.tier() == TIER_P0).count();
        let refreshes = self.claimed_slots().filter(|s| is_derived(s)).count();
        (self.max_workers, urgent as u32, refreshes as u32)
    }

    /// Whether a request that waits for its turn must go before the step of a worker of a lower tier.
    pub fn p0_starving(&self, now: i64) -> bool {
        self.max_workers > 0 && self.nclaimed >= self.max_workers && self.has_due_p0(0, now)
    }
}

/// The slots of a heap in order, without changing it. Stops early when it cannot remember enough.
struct InOrder<'a> {
    slots: &'a [Slot],
    kind: HeapKind,
    core: HeapFrontierCore<'a>,
}

impl Iterator for InOrder<'_> {
    type Item = usize;

    fn next(&mut self) -> Option<usize> {
        self.core.pop_by(|a, b| heap_cmp_slot(self.slots, self.kind, a, b))
    }
}

struct Search<'a> {
    q: &'a MaintState,
    want: Pick,
    claims: Claims,
    /// Set when the pick is for a new worker.
    served: Option<[u32; PICK_DB_SLOTS]>,
    defer: Option<&'a DeferDbs>,
    ready_by: i64,
    min_age: i64,
}

/// The order of a heap was lost; only a look at every slot can tell.
struct Lost;

impl Search<'_> {
    fn cold_scan(&self) -> bool {
        self.want.allow_cold || self.want.borrow_incr
    }

    fn eligible(&self, i: usize) -> bool {
        let (q, want, s) = (self.q, &self.want, &self.q.slot[i]);
        if is_derived(s) && self.claims.derived_left <= 0 {
            return false;
        }
        let db = if want.mode == PICK_STARVED { 0 } else { want.db };
        let allow_cold = want.allow_cold || (want.borrow_incr && q.is_derived_incr(s));
        if !q.is_free(&self.claims, i, db, allow_cold, self.ready_by)
            || (q.is_cold(i) && !defer_starved(q.first_due[i], want.now) && self.defer.is_some_and(|d| d.has(s.db)))
        {
            return false;
        }
        self.served.as_ref().is_none_or(|served| {
            served[db_index(served, s.db)] == 0
                && !(want.mode == PICK_STARVED && s.db == want.db)
                && s.db != self.defer.map_or(0, |d| d.skip)
        })
    }

    fn age(&self, i: usize) -> i64 {
        self.want.now.saturating_sub(self.q.slot[i].enqueued_at)
    }

    fn consider(&self, i: usize, best: &mut Option<usize>, aged: &mut Option<usize>) {
        let by_age = self.want.mode == PICK_FAIR || self.served.is_some();
        if by_age && self.age(i) >= self.min_age && self.q.older(i, *aged) {
            *aged = Some(i);
        }
        if self.want.mode != PICK_STARVED && self.q.serves_before(i, *best) {
            *best = Some(i);
        }
    }

    fn all(&self, slots: impl Iterator<Item = usize>) -> Option<usize> {
        let (mut best, mut aged) = (None, None);
        slots.filter(|&i| self.eligible(i)).for_each(|i| self.consider(i, &mut best, &mut aged));
        aged.or(best)
    }

    fn delayed(&self, best: &mut Option<usize>, aged: &mut Option<usize>) -> Result<(), Lost> {
        let mut order = self.q.by_order(&self.q.delay, HeapKind::Delay);
        for i in order.by_ref().take_while(|&i| self.q.slot[i].not_before <= self.ready_by) {
            if self.eligible(i) {
                self.consider(i, best, aged);
            }
        }
        if order.core.overflowed { Err(Lost) } else { Ok(()) }
    }

    fn oldest(&self, bucket: usize, min_age: i64, oldest: &mut Option<usize>) -> Result<(), Lost> {
        let mut order = self.q.by_order(&self.q.ready_age[bucket], HeapKind::ReadyAge);
        let old = |&i: &usize| self.age(i) >= min_age && self.q.older(i, *oldest);
        let found = order.by_ref().take_while(old).find(|&i| self.eligible(i));
        if found.is_none() && order.core.overflowed {
            return Err(Lost);
        }
        *oldest = found.or(*oldest);
        Ok(())
    }

    fn oldest_by_rank(&self, bucket: usize, best: &mut Option<usize>) -> Result<(), Lost> {
        let mut order = self.q.by_order(&self.q.ready_age[bucket], HeapKind::ReadyAge);
        while let Some(i) = order.next() {
            if !self.eligible(i) {
                continue;
            }
            if self.q.serves_before(i, *best) {
                *best = Some(i);
            }
            let rank = best.map_or(0, |b| self.q.refresh_rank(b));
            let none_ranks_higher = bucket == 0 || self.claims.derived_left <= 0 || self.q.nqueued_building_fast == 0;
            if rank > 0 || (rank == 0 && none_ranks_higher) {
                return Ok(());
            }
        }
        if order.core.overflowed { Err(Lost) } else { Ok(()) }
    }

    fn best(&self, bucket: usize, best: &mut Option<usize>) -> Result<(), Lost> {
        let urgent = |i: usize| self.q.slot[i].tier() == TIER_P0;
        let heap = &self.q.ready_max[bucket];
        if heap.top().is_some_and(urgent) {
            let mut order = self.q.by_order(heap, HeapKind::ReadyMax);
            if let Some(i) = order.by_ref().take_while(|&i| urgent(i)).find(|&i| self.eligible(i)) {
                if self.q.serves_before(i, *best) {
                    *best = Some(i);
                }
                return Ok(());
            }
            if order.core.overflowed {
                return Err(Lost);
            }
        }
        if best.is_some_and(urgent) { Ok(()) } else { self.oldest_by_rank(bucket, best) }
    }

    /// The pick by the heaps, or `None` when a look at every slot is needed.
    fn run(&self) -> Option<Option<usize>> {
        self.by_heaps().ok()
    }

    fn by_heaps(&self) -> Result<Option<usize>, Lost> {
        let (mut best, mut aged) = (None, None);
        self.delayed(&mut best, &mut aged)?;
        let unserved_p0 = self.want.mode == PICK_UNSERVED && self.q.queued_tier[TIER_P0 as usize] > 0;
        if unserved_p0 {
            self.best(0, &mut best)?;
            if best.is_some_and(|b| self.q.slot[b].tier() == TIER_P0) {
                return Ok(best);
            }
        }
        if self.want.mode == PICK_FAIR || self.served.is_some() {
            self.oldest(0, self.min_age, &mut aged)?;
            if self.cold_scan() {
                self.oldest(1, self.min_age, &mut aged)?;
            }
            if aged.is_some() || self.want.mode == PICK_STARVED {
                return Ok(aged);
            }
        }
        if !unserved_p0 {
            self.best(0, &mut best)?;
        }
        if self.cold_scan() {
            self.best(1, &mut best)?;
        }
        Ok(best)
    }
}
