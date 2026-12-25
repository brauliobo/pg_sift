//! Slot picking, `FAIR_EVERY=16` anti-starvation, admission conflict table,
//! fast/heavy worker pool rules, and deferred-DB Bloom tracking (`src/core/maint/sched_pick.c`).

use std::collections::HashSet;

use sift_shm::{Oid, fmix32};

use crate::sched::MaintQueueState;
use crate::sched::heaps::{HeapFrontier, HeapKind, MaintSlot};
use crate::types::{
    MAINT_DEFER_STARVE_US, MAINT_DERIVED_INCR_BYTES, MaintKind, MaintPool, PacerTier,
    SIFT_REFRESH_BUILDING_FAST, SIFT_REFRESH_BUILDING_SCOPE, STARVED_NAPS, SkipReason, SlotState,
    fast_reserve, pool_of_tier,
};

const DEFER_DBS_MAX: usize = 64;

/// Slot selection mode (`PickMode`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum PickMode {
    /// P0 in score order, P1..P3 FIFO.
    Best,
    /// Oldest runnable slot of any tier (`FAIR_EVERY = 16` anti-starvation).
    Fair,
    /// Oldest/best slot in a database that currently has no worker.
    Unserved,
    /// Oldest slot in another database waiting `>= STARVED_NAPS` naps without a worker.
    Starved,
}

/// Set of databases whose cold (`P2..P3`) work is currently deferred by the pacer
/// (`SiftMaintDeferDbs`: 64 exact entries + 512-bit Bloom overflow).
#[derive(Clone, Debug, Default)]
pub struct DeferDbs {
    dbs: Vec<Oid>,
    overflow: bool,
    cold_exhausted: bool,
    overflow_probes: usize,
    overflow_bloom: [u64; 8],
    pub skip_db: Oid,
    pub ready_by: i64,
}

impl DeferDbs {
    pub fn new(skip_db: Oid) -> Self {
        Self {
            skip_db,
            ..Self::default()
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.dbs.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.dbs.is_empty() && !self.overflow
    }

    pub fn has(&self, db: Oid) -> bool {
        if self.dbs.contains(&db) || self.cold_exhausted {
            return true;
        }
        if self.overflow {
            let h1 = (fmix32(db) & 511) as usize;
            let h2 = (fmix32(db ^ 0x9e37_79b9) & 511) as usize;
            let b1 = (self.overflow_bloom[h1 >> 6] >> (h1 & 63)) & 1;
            let b2 = (self.overflow_bloom[h2 >> 6] >> (h2 & 63)) & 1;
            return b1 != 0 && b2 != 0;
        }
        false
    }

    pub fn add(&mut self, db: Oid) {
        if self.has(db) {
            return;
        }
        if self.dbs.len() < DEFER_DBS_MAX {
            self.dbs.push(db);
            return;
        }
        self.overflow = true;
        let h1 = (fmix32(db) & 511) as usize;
        let h2 = (fmix32(db ^ 0x9e37_79b9) & 511) as usize;
        self.overflow_bloom[h1 >> 6] |= 1u64 << (h1 & 63);
        self.overflow_bloom[h2 >> 6] |= 1u64 << (h2 & 63);
        self.overflow_probes += 1;
        if self.overflow_probes >= DEFER_DBS_MAX {
            self.cold_exhausted = true;
        }
    }
}

/// Precomputed conflict snapshot over all currently claimed slots (`SiftMaintAdmission`).
#[derive(Clone, Debug)]
pub struct MaintAdmission {
    claimed_rels: HashSet<(Oid, Oid)>,
    claimed_rel_parts: HashSet<(Oid, Oid, u64)>,
    claimed_heavy_rels: HashSet<(Oid, Oid)>,
    pub derived_avail: i32,
    pub now_us: i64,
}

impl MaintAdmission {
    pub fn build(state: &MaintQueueState, now_us: i64) -> Self {
        let mut claimed_rels = HashSet::new();
        let mut claimed_rel_parts = HashSet::new();
        let mut claimed_heavy_rels = HashSet::new();
        let mut derived_avail = state.max_derived_workers as i32;

        for (pos, &slot_idx) in state.claimed.iter().enumerate() {
            let s = &state.slots[slot_idx as usize];
            if s.kind == MaintKind::DerivedRefresh {
                derived_avail -= 1;
            }
            let part = if s.kind.is_part_parallel(s.part_id) {
                s.part_id
            } else {
                0
            };
            claimed_rels.insert((s.db, s.rel));
            claimed_rel_parts.insert((s.db, s.rel, part));
            if let Some(lv) = state.live.get(pos)
                && lv.pool == MaintPool::Heavy
            {
                claimed_heavy_rels.insert((s.db, s.rel));
            }
        }
        Self {
            claimed_rels,
            claimed_rel_parts,
            claimed_heavy_rels,
            derived_avail,
            now_us,
        }
    }

    /// True if running `s` would conflict with an already claimed peer slot.
    pub fn is_stepped(&self, s: &MaintSlot) -> bool {
        if pool_of_tier(s.tier) == MaintPool::Heavy
            && self.claimed_heavy_rels.contains(&(s.db, s.rel))
        {
            return true;
        }
        let part = if s.kind.is_part_parallel(s.part_id) {
            s.part_id
        } else {
            0
        };
        if part == 0 {
            self.claimed_rels.contains(&(s.db, s.rel))
        } else {
            self.claimed_rel_parts.contains(&(s.db, s.rel, 0))
                || self.claimed_rel_parts.contains(&(s.db, s.rel, part))
        }
    }

    /// First blocker preventing queued slot `idx` from being picked right now
    /// (`sift_maint_admission_blocker`).
    pub fn blocker(&self, state: &MaintQueueState, idx: usize) -> SkipReason {
        let s = &state.slots[idx];
        if s.not_before > self.now_us {
            return SkipReason::Debounce;
        }
        if state.is_rel_held(s.db, s.rel) {
            return SkipReason::Paused;
        }
        if self.is_stepped(s) || base_settling(state, s, self.now_us) {
            return SkipReason::Peer;
        }
        if s.kind == MaintKind::DerivedRefresh && self.derived_avail <= 0 {
            return SkipReason::CapReached;
        }
        SkipReason::None
    }
}

#[inline]
pub const fn defer_starved(first_due: i64, now_us: i64) -> bool {
    now_us.saturating_sub(first_due) >= MAINT_DEFER_STARVE_US
}

#[inline]
pub fn slot_runnable(s: &MaintSlot, db: Oid, allow_cold: bool, now_us: i64) -> bool {
    s.state == SlotState::Queued
        && s.not_before <= now_us
        && (db == 0 || s.db == db)
        && (allow_cold || !s.is_cold())
}

/// True if `s` is a multi-quantum / heavy derived rebuild rather than a single-quantum
/// fast incremental refresh (`sift_maint_slot_is_derived_rebuild`).
pub fn is_derived_rebuild(state: &MaintQueueState, s: &MaintSlot) -> bool {
    if s.kind != MaintKind::DerivedRefresh {
        return false;
    }
    if s.quanta > 0 {
        return true;
    }
    if s.state != SlotState::Claimed {
        return false;
    }
    let lv_bytes = state
        .live
        .get(s.active_pos as usize)
        .map_or(0, |l| l.bytes_written);
    let lv_total = state.live.get(s.active_pos as usize).map_or(0, |l| l.total);
    s.phase == crate::types::MaintPhase::ScopeRefresh
        || s.total > 1
        || lv_total > 1
        || s.bytes_written.saturating_add(lv_bytes) >= MAINT_DERIVED_INCR_BYTES
}

#[inline]
pub fn is_derived_incr(state: &MaintQueueState, s: &MaintSlot) -> bool {
    s.kind == MaintKind::DerivedRefresh && !is_derived_rebuild(state, s)
}

/// True when a `DerivedRefresh` must wait because an `L0Settle` on its base relation
/// is currently claimed or due.
pub fn base_settling(state: &MaintQueueState, s: &MaintSlot, now_us: i64) -> bool {
    if s.kind != MaintKind::DerivedRefresh || s.base_rel == 0 {
        return false;
    }
    let base = s.base_rel;
    for &ci in &state.claimed {
        let c = &state.slots[ci as usize];
        if c.db == s.db && c.rel == base && c.kind == MaintKind::L0Settle {
            return true;
        }
    }
    if let Some(list) = state.index.rel_map.get(&(s.db, base)) {
        for &qi in list {
            let q = &state.slots[qi as usize];
            if q.kind == MaintKind::L0Settle && slot_runnable(q, 0, true, now_us) {
                return true;
            }
        }
    }
    false
}

/// True if any due P0 slot is waiting (for `db`, or any db if `db == 0`).
pub fn has_due_p0(state: &MaintQueueState, db: Oid, now_us: i64) -> bool {
    if state.queued_tier[PacerTier::P0.index()] == 0 {
        return false;
    }
    if db != 0 {
        let Some(dir) = state.index.db_dir.get(&db) else {
            return false;
        };
        if dir.tier_count[PacerTier::P0.index()] == 0 {
            return false;
        }
        return dir.slots.iter().any(|&i| {
            state.slots[i as usize].tier == PacerTier::P0
                && slot_runnable(&state.slots[i as usize], db, true, now_us)
        });
    }
    state.queued.iter().any(|&i| {
        let s = &state.slots[i as usize];
        s.tier == PacerTier::P0 && slot_runnable(s, 0, true, now_us)
    })
}

/// Idle fast-slot borrowing: when `limit >= 2` and no P0 demand is due, a bounded
/// incremental derived refresh may borrow an idle fast-pool slot.
#[inline]
pub fn can_borrow_fast(state: &MaintQueueState, limit: usize, now_us: i64) -> bool {
    limit >= 2 && fast_reserve(limit) > 0 && !has_due_p0(state, 0, now_us)
}

#[inline]
pub fn cold_claims(state: &MaintQueueState) -> usize {
    state
        .claimed
        .iter()
        .filter(|&&i| state.slots[i as usize].is_cold())
        .count()
}

#[inline]
pub fn has_lower_claim(state: &MaintQueueState, tier: PacerTier) -> bool {
    state
        .claimed
        .iter()
        .any(|&i| state.slots[i as usize].tier > tier)
}

/// Database of a runnable P0 slot blocked behind a lower-tier claim on the same rel/part.
pub fn p0_blocked_by_lower(state: &MaintQueueState, now_us: i64) -> Oid {
    if state.queued_tier[PacerTier::P0.index()] == 0 || !has_lower_claim(state, PacerTier::P0) {
        return 0;
    }
    for &ci in &state.claimed {
        let c = &state.slots[ci as usize];
        if c.tier <= PacerTier::P0 {
            continue;
        }
        let cpart = if c.kind.is_part_parallel(c.part_id) {
            c.part_id
        } else {
            0
        };
        if let Some(list) = state.index.rel_map.get(&(c.db, c.rel)) {
            for &qi in list {
                let s = &state.slots[qi as usize];
                let spart = if s.kind.is_part_parallel(s.part_id) {
                    s.part_id
                } else {
                    0
                };
                if s.tier == PacerTier::P0
                    && slot_runnable(s, 0, true, now_us)
                    && (cpart == 0 || spart == 0 || spart == cpart)
                {
                    return s.db;
                }
            }
        }
    }
    0
}

#[inline]
fn older(slots: &[MaintSlot], i: usize, best: Option<usize>) -> bool {
    match best {
        None => true,
        Some(b) => {
            slots[i].enqueued_at < slots[b].enqueued_at
                || (slots[i].enqueued_at == slots[b].enqueued_at && i < b)
        }
    }
}

#[inline]
pub(crate) fn derived_rebuild_rank(s: &MaintSlot) -> i8 {
    if s.kind != MaintKind::DerivedRefresh {
        return 0;
    }
    if (s.refresh_flags & SIFT_REFRESH_BUILDING_FAST) != 0 {
        return 1;
    }
    if (s.refresh_flags & SIFT_REFRESH_BUILDING_SCOPE) != 0 {
        return -1;
    }
    0
}

/// P0 by highest score; building preagg/proj ahead of building scope; otherwise FIFO (`serves_before`).
#[inline]
fn serves_before(slots: &[MaintSlot], i: usize, best: Option<usize>) -> bool {
    let Some(b) = best else {
        return true;
    };
    let a = &slots[i];
    let sb = &slots[b];
    if (a.tier == PacerTier::P0) != (sb.tier == PacerTier::P0) {
        return a.tier == PacerTier::P0;
    }
    if a.tier == PacerTier::P0 && a.score != sb.score {
        return a.score > sb.score;
    }
    if a.kind == MaintKind::DerivedRefresh && sb.kind == MaintKind::DerivedRefresh {
        let ra = derived_rebuild_rank(a);
        let rb = derived_rebuild_rank(sb);
        if ra != rb {
            return ra > rb;
        }
    }
    older(slots, i, Some(b))
}

struct PickCtx<'a> {
    state: &'a MaintQueueState,
    adm: &'a MaintAdmission,
    busy_dbs: &'a HashSet<Oid>,
    defer: Option<&'a DeferDbs>,
    db: Oid,
    allow_cold: bool,
    borrow_incr: bool,
    mode: PickMode,
    now_us: i64,
    ready_by: i64,
    min_age: i64,
}

impl PickCtx<'_> {
    fn is_spawn_mode(&self) -> bool {
        matches!(self.mode, PickMode::Unserved | PickMode::Starved)
    }

    fn eligible(&self, idx: usize) -> bool {
        let s = &self.state.slots[idx];
        let is_derived = s.kind == MaintKind::DerivedRefresh;
        let is_incr = is_derived && !is_derived_rebuild(self.state, s);
        let allow_cold = self.allow_cold || (self.borrow_incr && is_incr);
        if is_derived && self.adm.derived_avail <= 0 {
            return false;
        }
        let target_db = if self.mode == PickMode::Starved {
            0
        } else {
            self.db
        };
        if !slot_runnable(s, target_db, allow_cold, self.ready_by) {
            return false;
        }
        if self.state.is_rel_held(s.db, s.rel)
            || self.adm.is_stepped(s)
            || base_settling(self.state, s, self.ready_by)
        {
            return false;
        }
        if s.is_cold()
            && !defer_starved(s.first_due, self.now_us)
            && self.defer.is_some_and(|d| d.has(s.db))
        {
            return false;
        }
        if self.is_spawn_mode() {
            if self.busy_dbs.contains(&s.db) {
                return false;
            }
            if self.mode == PickMode::Starved && s.db == self.db {
                return false;
            }
            if self
                .defer
                .is_some_and(|d| d.skip_db != 0 && s.db == d.skip_db)
            {
                return false;
            }
        }
        true
    }

    fn consider(&self, idx: usize, best: &mut Option<usize>, aged: &mut Option<usize>) {
        let s = &self.state.slots[idx];
        if (self.mode == PickMode::Fair || self.is_spawn_mode())
            && self.now_us.saturating_sub(s.enqueued_at) >= self.min_age
            && older(&self.state.slots, idx, *aged)
        {
            *aged = Some(idx);
        }
        if self.mode != PickMode::Starved && serves_before(&self.state.slots, idx, *best) {
            *best = Some(idx);
        }
    }
}

fn pick_scan_delay(ctx: &PickCtx<'_>, best: &mut Option<usize>, aged: &mut Option<usize>) -> bool {
    let mut f = HeapFrontier::new(
        &ctx.state.slots,
        &ctx.state.index.delay_heap,
        HeapKind::Delay,
    );
    while let Some(idx) = f.pop() {
        if ctx.state.slots[idx].not_before > ctx.ready_by {
            break;
        }
        if ctx.eligible(idx) {
            ctx.consider(idx, best, aged);
        }
    }
    !f.overflowed
}

/// Oldest eligible slot of bucket `b` waiting at least `min_age`; when `by_rank`
/// is set, prefer higher `derived_rebuild_rank` (`pick_bucket_oldest`).
fn pick_bucket_oldest(
    ctx: &PickCtx<'_>,
    b: usize,
    min_age: i64,
    by_rank: bool,
    oldest: &mut Option<usize>,
) -> bool {
    let heap = &ctx.state.index.ready_age[b];
    if heap.is_empty() {
        return true;
    }
    let mut f = HeapFrontier::new(&ctx.state.slots, heap, HeapKind::ReadyAge);
    while let Some(idx) = f.pop() {
        if !by_rank
            && (ctx.now_us.saturating_sub(ctx.state.slots[idx].enqueued_at) < min_age
                || !older(&ctx.state.slots, idx, *oldest))
        {
            break;
        }
        if !ctx.eligible(idx) {
            continue;
        }
        if !by_rank {
            *oldest = Some(idx);
            return true;
        }
        if serves_before(&ctx.state.slots, idx, *oldest) {
            *oldest = Some(idx);
        }
        if let Some(best_idx) = *oldest {
            let bs = &ctx.state.slots[best_idx];
            let rank = derived_rebuild_rank(bs);
            if rank > 0 || bs.kind != MaintKind::DerivedRefresh {
                return true;
            }
            if rank == 0 && (ctx.adm.derived_avail <= 0 || ctx.state.nqueued_building_fast == 0) {
                return true;
            }
        }
    }
    !f.overflowed
}

/// Best eligible P0 in bucket `b` by `ready_max`, else best non-P0 via `pick_bucket_oldest`.
fn pick_bucket_best(ctx: &PickCtx<'_>, b: usize, best: &mut Option<usize>) -> bool {
    let heap = &ctx.state.index.ready_max[b];
    if let Some(&top) = heap.first()
        && ctx.state.slots[top as usize].tier == PacerTier::P0
    {
        let mut f = HeapFrontier::new(&ctx.state.slots, heap, HeapKind::ReadyMax);
        while let Some(idx) = f.pop() {
            if ctx.state.slots[idx].tier != PacerTier::P0 {
                break;
            }
            if ctx.eligible(idx) {
                if serves_before(&ctx.state.slots, idx, *best) {
                    *best = Some(idx);
                }
                return true;
            }
        }
        if f.overflowed {
            return false;
        }
    }
    if best.is_some_and(|i| ctx.state.slots[i].tier == PacerTier::P0) {
        return true;
    }
    pick_bucket_oldest(ctx, b, 0, true, best)
}

/// Pick the next runnable slot using the 4 intrusive binary heaps (with linear fallback
/// on frontier overflow or per-DB chain walk).
pub fn pick_slot(
    state: &MaintQueueState,
    db: Oid,
    allow_cold: bool,
    borrow_incr: bool,
    now_us: i64,
    mode: PickMode,
    defer: Option<&DeferDbs>,
) -> Option<usize> {
    if state.queued.is_empty() {
        return None;
    }
    let adm = MaintAdmission::build(state, now_us);
    let mut busy_dbs = HashSet::new();
    if matches!(mode, PickMode::Unserved | PickMode::Starved) {
        for w in &state.workers {
            if w.state != 0 {
                busy_dbs.insert(w.db);
            }
        }
        for ds in state.db_states.values() {
            if ds.blocks(now_us) {
                busy_dbs.insert(ds.db);
            }
        }
    }
    let ready_by = defer.map_or(now_us, |d| d.ready_by.max(now_us));
    let min_age = if mode == PickMode::Starved {
        i64::from(STARVED_NAPS) * i64::from(state.naptime_ms.max(1)) * 1_000
    } else {
        0
    };

    let ctx = PickCtx {
        state,
        adm: &adm,
        busy_dbs: &busy_dbs,
        defer,
        db,
        allow_cold,
        borrow_incr,
        mode,
        now_us,
        ready_by,
        min_age,
    };

    let mut best: Option<usize> = None;
    let mut aged: Option<usize> = None;

    // If filtering to a specific database, walk its per-DB directory directly.
    if db != 0 && mode != PickMode::Starved {
        let dir = state.index.db_dir.get(&db)?;
        for &idx in &dir.slots {
            let i = idx as usize;
            if ctx.eligible(i) {
                ctx.consider(i, &mut best, &mut aged);
            }
        }
        return if mode == PickMode::Fair { aged } else { best };
    }

    // Use intrusive heaps in O(log N) for cluster-wide picks.
    let cold_scan = allow_cold || borrow_incr;
    let mut ok = pick_scan_delay(&ctx, &mut best, &mut aged);
    if ok && (mode == PickMode::Fair || ctx.is_spawn_mode()) {
        ok &= pick_bucket_oldest(&ctx, 0, ctx.min_age, false, &mut aged);
        if ok && cold_scan {
            ok &= pick_bucket_oldest(&ctx, 1, ctx.min_age, false, &mut aged);
        }
        if ok && (aged.is_some() || mode == PickMode::Starved) {
            return aged;
        }
    }
    if ok && !matches!(mode, PickMode::Fair | PickMode::Starved) {
        ok &= pick_bucket_best(&ctx, 0, &mut best);
        if ok && cold_scan && !best.is_some_and(|i| state.slots[i].tier == PacerTier::P0) {
            ok &= pick_bucket_best(&ctx, 1, &mut best);
        }
    }

    if !ok {
        // Fallback linear scan if frontier overflowed.
        for &idx in &state.queued {
            let i = idx as usize;
            if ctx.eligible(i) {
                ctx.consider(i, &mut best, &mut aged);
            }
        }
    }

    match mode {
        PickMode::Fair | PickMode::Starved => aged,
        PickMode::Unserved => aged.or(best),
        PickMode::Best => best,
    }
}

/// True when `db` has at least one runnable queued slot that needs a worker.
pub fn needs_worker(state: &MaintQueueState, db: Oid, allow_cold: bool, now_us: i64) -> bool {
    pick_slot(state, db, allow_cold, false, now_us, PickMode::Best, None).is_some()
}
