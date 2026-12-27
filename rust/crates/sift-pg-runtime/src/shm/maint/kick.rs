//! Live C-ABI cutover for `src/core/maint/sched_kick.c` and `src/core/maint/sched_dispatch.c` (deleted).

use core::slice;
use core::sync::atomic::Ordering;

use crate::runtime::maint::sched::{CMaintWorkerSlot, sift_maint_rel_bucket};
use sift_maint::types::{MAINT_SLOTS, MAX_WORKERS};

use crate::shm::maint::claim::can_borrow_fast;
use crate::shm::maint::claim::kick_pool;
use crate::shm::maint::claim::pick_paced;
use crate::shm::maint::claim::pool_has_slot;
use crate::shm::maint::claim::sift_maint_worker_for;
use crate::shm::maint::claim::slot_is_derived_incr;
use crate::shm::maint::claim::workers_taken;
use crate::shm::maint::db::sift_maint_db_rescan_next;
use crate::shm::maint::sched::sift_maint_enqueue;
use crate::shm::maint::types::CMaintDeferDbs;
use crate::shm::maint::types::CMaintFullView;
use crate::shm::maint::types::CMaintHost;
use crate::shm::maint::types::CMaintReq;
use crate::shm::maint::types::CMaintTicket;
use crate::shm::maint::types::PICK_BEST;
use crate::shm::maint::types::PICK_STARVED;
use crate::shm::maint::types::PICK_UNSERVED;
use crate::shm::maint::types::SIFT_ENQ_COALESCED;
use crate::shm::maint::types::SIFT_ENQ_UNAVAILABLE;
use crate::shm::maint::types::SIFT_KICK_DEFERRED;
use crate::shm::maint::types::SIFT_KICK_NONE;
use crate::shm::maint::types::SIFT_KICK_NOSLOT;
use crate::shm::maint::types::SIFT_KICK_SPAWNED;
use crate::shm::maint::types::SIFT_KICK_WOKE;
use crate::shm::maint::types::SIFT_MAINT_COALESCE_OCCUPANCY;
use crate::shm::maint::types::SIFT_MAINT_FAIR_EVERY;
use crate::shm::maint::types::SIFT_MAINT_LEASE_US;
use crate::shm::maint::types::SIFT_MAINT_MODE_DYNAMIC;
use crate::shm::maint::types::SIFT_MAINT_MODE_LAUNCHER;
use crate::shm::maint::types::SIFT_MPOOL_FAST;
use crate::shm::maint::types::SIFT_MPOOL_HEAVY;
use crate::shm::maint::types::SIFT_TIER_P0;
use crate::shm::maint::types::SIFT_TIER_P1;
use crate::shm::maint::types::SIFT_TIER_P3;
use crate::shm::maint::types::defer_has;
use crate::shm::maint::types::fetch_full_view;
use crate::shm::maint::types::load_u32;
use crate::shm::maint::types::part_parallel;
use crate::shm::maint::types::pool_of_tier;
use crate::shm::maint::types::sift_maint_begin;
use crate::shm::maint::types::sift_maint_due_soon_idx;
use crate::shm::maint::types::sift_maint_end;
use crate::shm::maint::types::sift_maint_has_due_p0;
use crate::shm::maint::types::sift_maint_host_lock_shared;
use crate::shm::maint::types::sift_maint_host_unlock;
use crate::shm::maint::types::sift_maint_host_watch_wakes;
use crate::shm::maint::types::sift_maint_needs_worker;
use crate::shm::maint::types::sift_maint_pick;
use crate::shm::maint::types::sift_maint_pick_derived_incr;
use crate::shm::maint::types::sift_maint_reap;
use crate::shm::maint::types::sift_maint_reap_due;
use crate::shm::maint::types::sift_maint_runnable;
use crate::shm::maint::types::sift_maint_worker_free;
use crate::shm::maint::types::sift_maint_worker_starts_blocked;

unsafe fn ticket_free_locked(
    m: *mut sift_abi::HostMaintTable,
    v: &CMaintFullView,
    t: CMaintTicket,
) {
    // SAFETY: caller holds `m->lock` exclusively and `t.worker` is in range.
    unsafe {
        if t.worker >= 0 && (t.worker as usize) < MAX_WORKERS {
            let ws = &*v.worker.add(t.worker as usize);
            if ws.state == 1 && ws.generation == t.generation {
                sift_maint_worker_free(m, t.worker);
            }
        }
    }
}

fn reserve_locked(
    v: &CMaintFullView,
    db: u32,
    tier: u32,
    now: i64,
    effective_max: i32,
    pool: u8,
) -> CMaintTicket {
    let invalid = CMaintTicket {
        worker: -1,
        ..CMaintTicket::default()
    };
    // SAFETY: caller holds `m->lock` exclusively.
    unsafe {
        let limit = effective_max.min(load_u32(v.max_workers) as i32);
        if load_u32(v.incompatible) != 0
            || !pool_has_slot(v, limit, pool)
            || (pool == SIFT_MPOOL_HEAVY
                && tier > SIFT_TIER_P1
                && limit >= 2
                && workers_taken(v) >= limit - 1)
        {
            return invalid;
        }
        let workers = slice::from_raw_parts_mut(v.worker, MAX_WORKERS);
        for (w, ws) in workers.iter_mut().enumerate() {
            if ws.state != 0 {
                continue;
            }
            let next_gen = ws.generation.wrapping_add(1);
            *ws = CMaintWorkerSlot {
                state: 1,
                pool,
                generation: next_gen,
                pid: 0,
                procno: 0,
                db,
                lease_until: now.wrapping_add(SIFT_MAINT_LEASE_US),
            };
            (*v.active_workers).fetch_add(1, Ordering::Relaxed);
            return CMaintTicket {
                worker: w as i32,
                generation: next_gen,
                pool,
                session_launched: 0,
            };
        }
        invalid
    }
}

unsafe fn reserve_over_shared_limit(
    m: *mut sift_abi::HostMaintTable,
    v: &CMaintFullView,
    host: &CMaintHost,
    t: CMaintTicket,
) -> bool {
    // SAFETY: caller does not hold `m->lock`; `other_workers` is non-throwing.
    unsafe {
        let other = host.other_workers.map_or(0, |f| f());
        let over = (load_u32(v.active_workers) as i32) + other > (load_u32(v.max_workers) as i32);
        if over {
            sift_maint_begin(m);
            ticket_free_locked(m, v, t);
            sift_maint_end(m);
        }
        over
    }
}

unsafe fn effective_max_of(
    m: *mut sift_abi::HostMaintTable,
    v: &CMaintFullView,
    host: &CMaintHost,
) -> i32 {
    // SAFETY: `effective_max` is non-throwing.
    unsafe {
        host.effective_max
            .map_or_else(|| load_u32(v.max_workers) as i32, |f| f(m))
    }
}

fn has_lower_claim(v: &CMaintFullView, tier: u32) -> bool {
    // SAFETY: caller holds `m->lock`.
    unsafe {
        let nc = *v.nclaimed as usize;
        let claimed = slice::from_raw_parts(v.claimed, MAINT_SLOTS);
        let slots = slice::from_raw_parts(v.slot, MAINT_SLOTS);
        claimed[..nc]
            .iter()
            .any(|&si| u32::from(slots[usize::from(si)].tier) > tier)
    }
}

fn p0_blocked_by_lower(v: &CMaintFullView, now: i64) -> u32 {
    // SAFETY: caller holds `m->lock`.
    unsafe {
        if *v.queued_tier.add(SIFT_TIER_P0 as usize) == 0 || !has_lower_claim(v, SIFT_TIER_P0) {
            return 0;
        }
        let nc = *v.nclaimed as usize;
        let claimed = slice::from_raw_parts(v.claimed, MAINT_SLOTS);
        let slots = slice::from_raw_parts(v.slot, MAINT_SLOTS);
        for &ci in &claimed[..nc] {
            let c = &slots[usize::from(ci)];
            if u32::from(c.tier) == SIFT_TIER_P0 {
                continue;
            }
            let cpart = if part_parallel(u32::from(c.kind), c.part_id) {
                c.part_id
            } else {
                0
            };
            let mut i = *v.rel_head.add(sift_maint_rel_bucket(c.db, c.rel) as usize);
            while i >= 0 {
                let s = &slots[i as usize];
                let spart = if part_parallel(u32::from(s.kind), s.part_id) {
                    s.part_id
                } else {
                    0
                };
                if u32::from(s.tier) == SIFT_TIER_P0
                    && s.db == c.db
                    && s.rel == c.rel
                    && sift_maint_runnable(s, 0, true, now)
                    && (cpart == 0 || spart == 0 || spart == cpart)
                {
                    return s.db;
                }
                i = s.rel_next;
            }
        }
        0
    }
}

fn collect_wakes(
    v: &CMaintFullView,
    db: u32,
    skip: u32,
    self_pid: i32,
    wake: &mut [i32; MAX_WORKERS],
) -> usize {
    if db == skip {
        return 0;
    }
    // SAFETY: caller holds `m->lock`.
    unsafe {
        let workers = slice::from_raw_parts(v.worker, MAX_WORKERS);
        let nc = *v.nclaimed as usize;
        let claimed = slice::from_raw_parts(v.claimed, MAINT_SLOTS);
        let slots = slice::from_raw_parts(v.slot, MAINT_SLOTS);
        let mut n = 0usize;
        for ws in workers {
            if ws.state == 2 && ws.db == db && ws.pid != self_pid {
                let busy = claimed[..nc]
                    .iter()
                    .any(|&si| slots[usize::from(si)].pid == ws.pid);
                if !busy {
                    wake[n] = ws.procno;
                    n += 1;
                }
            }
        }
        n
    }
}

unsafe fn pool_needs_fast(
    m: *const sift_abi::HostMaintTable,
    v: &CMaintFullView,
    db: u32,
    now: i64,
) -> bool {
    // SAFETY: caller holds `m->lock`.
    unsafe {
        if !sift_maint_has_due_p0(m, db, now) {
            return false;
        }
        let workers = slice::from_raw_parts(v.worker, MAX_WORKERS);
        !workers
            .iter()
            .any(|ws| ws.state != 0 && ws.pool == SIFT_MPOOL_FAST && (db == 0 || ws.db == db))
    }
}

/// # Safety
/// `m` and `host` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_worker_reserve(
    m: *mut sift_abi::HostMaintTable,
    host: *const CMaintHost,
    db: u32,
    tier: u32,
) -> CMaintTicket {
    // SAFETY: acquires writer bracket on `m`.
    unsafe {
        let now = (*host).now.map_or(0, |f| f());
        let v = fetch_full_view(m);
        let cap = effective_max_of(m, &v, &*(host));
        sift_maint_begin(m);
        let t = reserve_locked(&v, db, tier, now, cap, pool_of_tier(tier));
        sift_maint_end(m);
        if t.worker >= 0 && reserve_over_shared_limit(m, &v, &*(host), t) {
            CMaintTicket {
                worker: -1,
                ..CMaintTicket::default()
            }
        } else {
            t
        }
    }
}

/// # Safety
/// `m` and `host` must be valid.
pub(crate) unsafe fn sift_maint_spawn_reserved(
    m: *mut sift_abi::HostMaintTable,
    host: *const CMaintHost,
    db: u32,
    t: CMaintTicket,
) -> bool {
    // SAFETY: `host->spawn` is non-throwing; acquires writer bracket on `m`.
    unsafe {
        let ok = (*host).spawn.is_some_and(|f| f(db, t));
        let v = fetch_full_view(m);
        sift_maint_begin(m);
        if !ok {
            ticket_free_locked(m, &v, t);
        }
        (*v.stats).spawned += u64::from(ok);
        (*v.stats).spawn_failed += u64::from(!ok);
        sift_maint_end(m);
        ok
    }
}

/// # Safety
/// `m` and `host` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_kick(
    m: *mut sift_abi::HostMaintTable,
    host: *const CMaintHost,
) -> u32 {
    // SAFETY: forwards to `sift_maint_kick_but`.
    unsafe { sift_maint_kick_but(m, host, 0) }
}

/// # Safety
/// `m` and `host` must be valid.
pub(crate) unsafe fn sift_maint_kick_but(
    m: *mut sift_abi::HostMaintTable,
    host: *const CMaintHost,
    skip: u32,
) -> u32 {
    // SAFETY: `m` and `host` are valid; all host callbacks are non-throwing.
    unsafe {
        let now = (*host).now.map_or(0, |f| f());
        let mut defer = CMaintDeferDbs {
            skip,
            ..CMaintDeferDbs::default()
        };
        let mut busy = false;
        let mut rescan = false;
        let mut lower_claimed = false;
        let mut chosen_incr = false;
        let mut tier = SIFT_TIER_P0;
        let mut res = SIFT_KICK_WOKE;
        let mut db = 0u32;
        let mut t = CMaintTicket {
            worker: -1,
            ..CMaintTicket::default()
        };
        let mut j: i32 = -1;
        let self_pid = (*host).self_pid.map_or(0, |f| f());
        let mut wake = [0i32; MAX_WORKERS];
        let mut nwake = 0usize;

        if sift_maint_worker_starts_blocked(m) {
            return SIFT_KICK_NONE;
        }
        sift_maint_reap_due(m, host, now);
        let v = fetch_full_view(m);
        sift_maint_host_lock_shared(m);
        let i = pick_paced(
            m, &v, host, 0, true, now, PICK_BEST, true, true, &mut defer, false,
        );
        let mut p0_blocked = p0_blocked_by_lower(&v, now);
        if i < 0 {
            let next_db = if *v.rescan_needed
                && *v.nrefused == 0
                && (*v.nqueued + *v.nclaimed) < SIFT_MAINT_COALESCE_OCCUPANCY
            {
                sift_maint_db_rescan_next(m, now, skip)
            } else {
                0
            };
            if next_db != 0 {
                db = next_db;
                tier = SIFT_TIER_P3;
                rescan = true;
            } else {
                let out = if defer.n > 0 {
                    SIFT_KICK_DEFERRED
                } else {
                    SIFT_KICK_NONE
                };
                sift_maint_host_unlock(m);
                if p0_blocked != 0
                    && let Some(note_fn) = (*host).note_starved
                {
                    note_fn(SIFT_TIER_P0, p0_blocked, now);
                }
                return out;
            }
        }
        if !rescan {
            let best_slot = &*v.slot.add(i as usize);
            nwake = collect_wakes(&v, best_slot.db, skip, self_pid, &mut wake);
            let best_db = best_slot.db;
            let best_tier = u32::from(best_slot.tier);
            let mw = load_u32(v.max_workers) as i32;
            let unserved_cold = mw < 2 || workers_taken(&v) + 1 < mw;
            let turn = (*v.spawn_seq)
                .wrapping_add(1)
                .is_multiple_of(SIFT_MAINT_FAIR_EVERY)
                && {
                    j = pick_paced(
                        m,
                        &v,
                        host,
                        best_db,
                        true,
                        now,
                        PICK_STARVED,
                        true,
                        true,
                        &mut defer,
                        false,
                    );
                    j >= 0
                };
            let mut chosen: i32 = -1;
            if !turn {
                j = pick_paced(
                    m,
                    &v,
                    host,
                    0,
                    unserved_cold,
                    now,
                    PICK_UNSERVED,
                    true,
                    true,
                    &mut defer,
                    false,
                );
            }
            if j >= 0
                && (turn
                    || best_tier > SIFT_TIER_P0
                    || u32::from((*v.slot.add(j as usize)).tier) == SIFT_TIER_P0)
            {
                chosen = j;
            } else if best_db != skip
                && sift_maint_needs_worker(m, best_db, !defer_has(Some(&defer), best_db), now)
            {
                j = 0;
                busy = true;
                chosen = i;
            } else if j >= 0 {
                chosen = j;
            } else if best_tier == SIFT_TIER_P0 && has_lower_claim(&v, SIFT_TIER_P0) {
                p0_blocked = best_db;
            }
            if chosen >= 0 {
                let cs = &*v.slot.add(chosen as usize);
                db = cs.db;
                tier = u32::from(cs.tier);
                chosen_incr = slot_is_derived_incr(&v, cs);
            }
            if (chosen < 0 || (tier > SIFT_TIER_P0 && !chosen_incr))
                && !pool_has_slot(&v, mw, SIFT_MPOOL_HEAVY)
                && can_borrow_fast(m, mw, now)
                && pool_has_slot(&v, mw, SIFT_MPOOL_FAST)
            {
                let di = sift_maint_pick_derived_incr(m, now, &defer);
                if di >= 0 {
                    let ds = &*v.slot.add(di as usize);
                    if sift_maint_worker_for(m, ds.db) < 0
                        || sift_maint_needs_worker(m, ds.db, !defer_has(Some(&defer), ds.db), now)
                    {
                        j = di;
                        db = ds.db;
                        tier = u32::from(ds.tier);
                        chosen_incr = true;
                        busy = sift_maint_worker_for(m, db) >= 0;
                    }
                }
            }
        }
        let has_worker = busy || (!rescan && j >= 0 && sift_maint_worker_for(m, db) >= 0);
        sift_maint_host_unlock(m);

        if rescan || j >= 0 {
            let db_deferred = !rescan
                && (defer_has(Some(&defer), db)
                    || (has_worker && (*host).defer_cold.is_some_and(|f| f(db))));
            let cap = effective_max_of(m, &v, &*(host));
            sift_maint_begin(m);
            lower_claimed = has_lower_claim(&v, tier);
            if rescan {
                if !*v.rescan_needed || sift_maint_worker_for(m, db) >= 0 {
                    res = SIFT_KICK_NONE;
                } else {
                    t = reserve_locked(&v, db, tier, now, cap, SIFT_MPOOL_HEAVY);
                    res = if t.worker >= 0 {
                        SIFT_KICK_SPAWNED
                    } else {
                        SIFT_KICK_NOSLOT
                    };
                }
            } else {
                let pool = kick_pool(m, &v, tier, chosen_incr, cap, now);
                let need = sift_maint_needs_worker(m, db, !db_deferred, now)
                    || (pool == SIFT_MPOOL_FAST
                        && tier == SIFT_TIER_P0
                        && !db_deferred
                        && pool_needs_fast(m, &v, db, now));
                if !need {
                    res = SIFT_KICK_WOKE;
                } else {
                    t = reserve_locked(&v, db, tier, now, cap, pool);
                    res = if t.worker >= 0 {
                        SIFT_KICK_SPAWNED
                    } else {
                        SIFT_KICK_NOSLOT
                    };
                }
            }
            if res == SIFT_KICK_SPAWNED {
                *v.spawn_seq = (*v.spawn_seq).wrapping_add(1);
            }
            sift_maint_end(m);
        }
        if res == SIFT_KICK_SPAWNED && reserve_over_shared_limit(m, &v, &*(host), t) {
            res = SIFT_KICK_NOSLOT;
        }
        if nwake > 0 {
            sift_maint_host_watch_wakes(m, self_pid, wake.as_ptr(), nwake as i32);
            if let Some(wake_fn) = (*host).wake {
                for &procno in &wake[..nwake] {
                    wake_fn(procno);
                }
            }
        }
        if p0_blocked != 0
            && let Some(note_fn) = (*host).note_starved
        {
            note_fn(SIFT_TIER_P0, p0_blocked, now);
        }
        if res == SIFT_KICK_NOSLOT {
            if (!busy || (tier == SIFT_TIER_P0 && lower_claimed))
                && let Some(note_fn) = (*host).note_starved
            {
                note_fn(tier, db, now);
            }
            return if busy {
                SIFT_KICK_WOKE
            } else {
                SIFT_KICK_NOSLOT
            };
        }
        if res != SIFT_KICK_SPAWNED || sift_maint_spawn_reserved(m, host, db, t) {
            return res;
        }
        if (!busy || (tier == SIFT_TIER_P0 && lower_claimed))
            && let Some(note_fn) = (*host).note_starved
        {
            note_fn(tier, db, now);
        }
        if busy {
            SIFT_KICK_WOKE
        } else {
            SIFT_KICK_NOSLOT
        }
    }
}

/// # Safety
/// `m`, `host`, and `req` must be valid (or `m` null).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_request(
    m: *mut sift_abi::HostMaintTable,
    host: *const CMaintHost,
    mode: u32,
    req: *const CMaintReq,
) -> u32 {
    // SAFETY: forwards to `sift_maint_enqueue` and `sift_maint_dispatch`.
    unsafe {
        let res = sift_maint_enqueue(m, host, req);
        if mode >= SIFT_MAINT_MODE_DYNAMIC
            && res != SIFT_ENQ_UNAVAILABLE
            && (mode == SIFT_MAINT_MODE_DYNAMIC || res != SIFT_ENQ_COALESCED)
        {
            sift_maint_dispatch(m, host, mode, 0);
        }
        res
    }
}

// ============================================================================
// Dispatch & Handoff (`src/core/maint/sched_dispatch.c`)
// ============================================================================

unsafe fn kick_deferred(
    m: *mut sift_abi::HostMaintTable,
    host: *const CMaintHost,
    skip: u32,
    kick: u32,
) -> u32 {
    // SAFETY: acquires shared lock on `m` then reserves/spawns.
    unsafe {
        let now = (*host).now.map_or(0, |f| f());
        let defer = CMaintDeferDbs {
            skip,
            ready_by: i64::MAX,
            ..CMaintDeferDbs::default()
        };
        let v = fetch_full_view(m);
        sift_maint_host_lock_shared(m);
        let i = if kick == SIFT_KICK_DEFERRED || *v.ndelay > 0 {
            sift_maint_pick(m, 0, true, false, now, PICK_UNSERVED, &defer)
        } else {
            -1
        };
        if i < 0 {
            sift_maint_host_unlock(m);
            return SIFT_KICK_NONE;
        }
        let s = &*v.slot.add(i as usize);
        let db = s.db;
        let tier = u32::from(s.tier);
        sift_maint_host_unlock(m);
        let t = sift_maint_worker_reserve(m, host, db, tier);
        if t.worker >= 0 && sift_maint_spawn_reserved(m, host, db, t) {
            SIFT_KICK_SPAWNED
        } else {
            SIFT_KICK_NOSLOT
        }
    }
}

unsafe fn dispatch_one(
    m: *mut sift_abi::HostMaintTable,
    host: *const CMaintHost,
    mode: u32,
    skip: u32,
) -> u32 {
    // SAFETY: `m` and `host` are valid.
    unsafe {
        let mut kick = sift_maint_kick_but(m, host, skip);
        if mode == SIFT_MAINT_MODE_DYNAMIC && (kick == SIFT_KICK_WOKE || kick == SIFT_KICK_NOSLOT) {
            let v = fetch_full_view(m);
            let before = load_u32(v.active_workers);
            if before > 0 {
                let _ = sift_maint_reap(m, host);
                if load_u32(v.active_workers) < before {
                    kick = sift_maint_kick_but(m, host, skip);
                }
            }
        }
        if mode == SIFT_MAINT_MODE_DYNAMIC && (kick == SIFT_KICK_DEFERRED || kick == SIFT_KICK_NONE)
        {
            kick = kick_deferred(m, host, skip, kick);
        }
        kick
    }
}

/// # Safety
/// `m`, `host`, and `ticket` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_worker_handoff(
    m: *mut sift_abi::HostMaintTable,
    host: *const CMaintHost,
    ticket: *mut CMaintTicket,
    db: u32,
    pid: i32,
    procno: i32,
    yielded: bool,
) -> bool {
    // SAFETY: acquires writer bracket on `m`.
    unsafe {
        let t = &mut *ticket;
        sift_maint_begin(m);
        let due = sift_maint_due_soon_idx(m, db, i64::MAX);
        if due && !yielded {
            sift_maint_end(m);
            return false;
        }
        sift_maint_worker_free(m, t.worker);
        sift_maint_end(m);
        if !due {
            return true;
        }
        if dispatch_one(m, host, SIFT_MAINT_MODE_DYNAMIC, db) == SIFT_KICK_SPAWNED {
            return true;
        }
        let v = fetch_full_view(m);
        sift_maint_begin(m);
        let ws = &mut *v.worker.add(t.worker as usize);
        if ws.state == 0 {
            let next_gen = ws.generation.wrapping_add(1);
            *ws = CMaintWorkerSlot {
                state: 2,
                pool: t.pool,
                generation: next_gen,
                pid,
                procno,
                db,
                lease_until: 0,
            };
            t.generation = next_gen;
            (*v.active_workers).fetch_add(1, Ordering::Relaxed);
            sift_maint_end(m);
            return false;
        }
        sift_maint_end(m);
        true
    }
}

/// # Safety
/// `m` and `host` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_dispatch(
    m: *mut sift_abi::HostMaintTable,
    host: *const CMaintHost,
    mode: u32,
    skip: u32,
) {
    // SAFETY: `m` and `host` are valid.
    unsafe {
        let v = fetch_full_view(m);
        let launcher = if mode == SIFT_MAINT_MODE_LAUNCHER {
            load_u32(v.launcher)
        } else {
            0
        };
        if launcher != 0 {
            if let Some(wake_fn) = (*host).wake {
                wake_fn((launcher as i32) - 1);
            }
            return;
        }
        for _ in 0..MAX_WORKERS {
            if dispatch_one(m, host, mode, skip) != SIFT_KICK_SPAWNED {
                break;
            }
        }
    }
}
