//! Live C-ABI cutover for `sched.c` claim/complete/pool helpers and `sched_purge.c` (deleted).

use core::ffi::c_void;
use core::slice;
use core::sync::atomic::{Ordering, fence};

use crate::runtime::maint::sched::{
    CMaintLive, CMaintSlot, SIFT_MAINT_REL_HOLDS, sift_maint_rel_bucket,
};
use sift_maint::types::{MAINT_SLOTS, MAX_WORKERS};

use crate::shm::maint::db::db_dir_find_view;
use crate::shm::maint::db::sift_maint_db_clear_rescan;
use crate::shm::maint::db::sift_maint_rel_hold_wakes;
use crate::shm::maint::jobs::sift_maint_kind_backoff_us;
use crate::shm::maint::jobs::sift_maint_score;
use crate::shm::maint::sched::find_slot;
use crate::shm::maint::sched::key_hash;
use crate::shm::maint::sched::sift_maint_dequeue;
use crate::shm::maint::sched::sift_maint_requeue;
use crate::shm::maint::sched::sift_maint_requeue_refused;
use crate::shm::maint::sched::sift_maint_slot_free;
use crate::shm::maint::sched::sift_maint_unclaim;
use crate::shm::maint::snapshot::sift_maint_debounce;
use crate::shm::maint::snapshot::sift_maint_recent;
use crate::shm::maint::snapshot::sift_maint_tally_end;
use crate::shm::maint::types::CMaintClaim;
use crate::shm::maint::types::CMaintDeferDbs;
use crate::shm::maint::types::CMaintFullView;
use crate::shm::maint::types::CMaintHost;
use crate::shm::maint::types::CMaintJobErr;
use crate::shm::maint::types::CMaintRecent;
use crate::shm::maint::types::CMaintReq;
use crate::shm::maint::types::PICK_BEST;
use crate::shm::maint::types::PICK_FAIR;
use crate::shm::maint::types::SIFT_MAINT_BUSY_US;
use crate::shm::maint::types::SIFT_MAINT_DEFER_US;
use crate::shm::maint::types::SIFT_MAINT_DERIVED_INCR_BYTES;
use crate::shm::maint::types::SIFT_MAINT_FAIR_EVERY;
use crate::shm::maint::types::SIFT_MAINT_JOB_ERRS;
use crate::shm::maint::types::SIFT_MAINT_REFUSED;
use crate::shm::maint::types::SIFT_MK_COMPACT_PART;
use crate::shm::maint::types::SIFT_MK_DERIVED_REFRESH;
use crate::shm::maint::types::SIFT_MK_MERGE_PART;
use crate::shm::maint::types::SIFT_MK_QUARANTINE_MARK;
use crate::shm::maint::types::SIFT_MK_SCOPE_REFRESH;
use crate::shm::maint::types::SIFT_MK_TAIL_SHRINK;
use crate::shm::maint::types::SIFT_MPOOL_FAST;
use crate::shm::maint::types::SIFT_MPOOL_HEAVY;
use crate::shm::maint::types::SIFT_MSTEP_BUSY;
use crate::shm::maint::types::SIFT_MSTEP_DEFERRED;
use crate::shm::maint::types::SIFT_MSTEP_DONE;
use crate::shm::maint::types::SIFT_MSTEP_FAILED;
use crate::shm::maint::types::SIFT_MSTEP_GONE;
use crate::shm::maint::types::SIFT_MSTEP_MORE;
use crate::shm::maint::types::SIFT_PHASE_SCAN;
use crate::shm::maint::types::SIFT_PHASE_SCOPE_REFRESH;
use crate::shm::maint::types::SIFT_SKIP_LOCK_BUSY;
use crate::shm::maint::types::SIFT_SKIP_NONE;
use crate::shm::maint::types::SIFT_SKIP_PACER_OLTP;
use crate::shm::maint::types::SIFT_SKIP_STANDBY_STREAM;
use crate::shm::maint::types::SIFT_SLOT_CLAIMED;
use crate::shm::maint::types::SIFT_SLOT_QUEUED;
use crate::shm::maint::types::SIFT_TIER_P1;
use crate::shm::maint::types::SIFT_TIER_P2;
use crate::shm::maint::types::building_flag;
use crate::shm::maint::types::defer_add;
use crate::shm::maint::types::defer_starved;
use crate::shm::maint::types::fast_reserve;
use crate::shm::maint::types::fetch_full_view;
use crate::shm::maint::types::load_u32;
use crate::shm::maint::types::pool_of_tier;
use crate::shm::maint::types::refresh_claimed;
use crate::shm::maint::types::sift_maint_begin;
use crate::shm::maint::types::sift_maint_end;
use crate::shm::maint::types::sift_maint_has_due_p0;
use crate::shm::maint::types::sift_maint_host_lock;
use crate::shm::maint::types::sift_maint_host_lock_shared;
use crate::shm::maint::types::sift_maint_host_max_derived_workers;
use crate::shm::maint::types::sift_maint_host_u64set_has;
use crate::shm::maint::types::sift_maint_host_unlock;
use crate::shm::maint::types::sift_maint_host_watch_attempt;
use crate::shm::maint::types::sift_maint_pick;
use crate::shm::maint::types::skip_is_transient;
use crate::shm::maint::types::slot_is_building_fast;

/// # Safety
/// `m` must point to a valid locked `SiftMaintShmem`.
pub(crate) unsafe extern "C" fn sift_maint_worker_for(
    m: *const sift_abi::HostMaintTable,
    db: u32,
) -> i32 {
    // SAFETY: caller holds `m->lock`.
    unsafe {
        let v = fetch_full_view(m.cast_mut());
        let workers = slice::from_raw_parts(v.worker, MAX_WORKERS);
        for (w, ws) in workers.iter().enumerate() {
            if ws.state != 0 && ws.db == db {
                return w as i32;
            }
        }
        -1
    }
}

pub(crate) fn pool_counts(v: &CMaintFullView) -> (i32, i32) {
    // SAFETY: caller holds `m->lock`.
    unsafe {
        let workers = slice::from_raw_parts(v.worker, MAX_WORKERS);
        let mut fast = 0;
        let mut heavy = 0;
        for ws in workers {
            if ws.state == 0 {
                continue;
            }
            if ws.pool == SIFT_MPOOL_FAST {
                fast += 1;
            } else {
                heavy += 1;
            }
        }
        (fast, heavy)
    }
}

pub(crate) fn workers_taken(v: &CMaintFullView) -> i32 {
    let (f, h) = pool_counts(v);
    f + h
}

pub(crate) fn pool_has_slot(v: &CMaintFullView, limit: i32, pool: u8) -> bool {
    if limit <= 0 {
        return false;
    }
    let (fast, heavy) = pool_counts(v);
    if fast + heavy >= limit {
        return false;
    }
    if pool == SIFT_MPOOL_FAST {
        return true;
    }
    heavy < limit - fast_reserve(limit)
}

pub(crate) unsafe fn can_borrow_fast(
    m: *const sift_abi::HostMaintTable,
    limit: i32,
    now: i64,
) -> bool {
    // SAFETY: caller holds `m->lock`.
    limit >= 2 && fast_reserve(limit) > 0 && !unsafe { sift_maint_has_due_p0(m, 0, now) }
}

pub(crate) fn slot_is_derived_incr(v: &CMaintFullView, s: &CMaintSlot) -> bool {
    if u32::from(s.kind) != SIFT_MK_DERIVED_REFRESH {
        return false;
    }
    if s.quanta > 0 {
        return false;
    }
    if s.state != SIFT_SLOT_CLAIMED {
        return true;
    }
    // SAFETY: `s.active_pos % MAX_WORKERS` indexes `v.live`.
    let lv = unsafe { &*v.live.add(usize::from(s.active_pos) % MAX_WORKERS) };
    !(s.phase == SIFT_PHASE_SCOPE_REFRESH
        || s.total > 1
        || lv.total > 1
        || s.bytes_written.saturating_add(lv.bytes_written) >= SIFT_MAINT_DERIVED_INCR_BYTES)
}

pub(crate) unsafe fn kick_pool(
    m: *const sift_abi::HostMaintTable,
    v: &CMaintFullView,
    tier: u32,
    is_derived_incr: bool,
    limit: i32,
    now: i64,
) -> u8 {
    let pool = pool_of_tier(tier);
    // SAFETY: caller holds `m->lock`.
    unsafe {
        let heavy_blocked = !pool_has_slot(v, limit, SIFT_MPOOL_HEAVY)
            || (tier > SIFT_TIER_P1 && limit >= 2 && workers_taken(v) >= limit - 1);
        if pool == SIFT_MPOOL_HEAVY
            && is_derived_incr
            && heavy_blocked
            && can_borrow_fast(m, limit, now)
            && pool_has_slot(v, limit, SIFT_MPOOL_FAST)
        {
            return SIFT_MPOOL_FAST;
        }
    }
    pool
}

pub(crate) fn cold_claims(v: &CMaintFullView) -> u32 {
    // SAFETY: caller holds `m->lock`.
    unsafe {
        let nc = *v.nclaimed as usize;
        let claimed = slice::from_raw_parts(v.claimed, MAINT_SLOTS);
        let slots = slice::from_raw_parts(v.slot, MAINT_SLOTS);
        claimed[..nc]
            .iter()
            .filter(|&&si| u32::from(slots[usize::from(si)].tier) > SIFT_TIER_P1)
            .count() as u32
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn pick_paced(
    m: *mut sift_abi::HostMaintTable,
    v: &CMaintFullView,
    host: *const CMaintHost,
    db: u32,
    allow_cold: bool,
    now: i64,
    mode: u32,
    shared: bool,
    check_cold_cap: bool,
    defer: *mut CMaintDeferDbs,
    claim: bool,
) -> i32 {
    // SAFETY: caller holds `m->lock` (shared or exclusive); `host->defer_cold` is non-throwing.
    unsafe {
        let pick_once = |defer_p: *mut CMaintDeferDbs| -> i32 {
            let maxw = load_u32(v.max_workers) as i32;
            let reserve = fast_reserve(maxw);
            let cold_cap_hit =
                check_cold_cap && maxw >= 2 && cold_claims(v) >= (maxw - reserve) as u32;
            let cold = allow_cold && !cold_cap_hit;
            let borrow_incr = allow_cold
                && cold_cap_hit
                && sift_maint_host_max_derived_workers() > 0
                && can_borrow_fast(m, maxw, now);
            let fair = claim
                && (*v.claim_seq)
                    .wrapping_add(1)
                    .is_multiple_of(SIFT_MAINT_FAIR_EVERY);
            sift_maint_pick(
                m,
                db,
                cold,
                borrow_incr,
                now,
                if fair { PICK_FAIR } else { mode },
                defer_p,
            )
        };
        loop {
            let i = pick_once(defer);
            if i < 0
                || u32::from((*v.slot.add(i as usize)).tier) <= SIFT_TIER_P1
                || defer.is_null()
                || defer_starved(*v.first_due.add(i as usize), now)
            {
                return i;
            }
            let cand_db = (*v.slot.add(i as usize)).db;
            sift_maint_host_unlock(m);
            let deferred = (*host).defer_cold.is_some_and(|f| f(cand_db));
            if shared {
                sift_maint_host_lock_shared(m);
            } else {
                sift_maint_host_lock(m);
            }
            if !deferred {
                let i2 = pick_once(defer);
                if i2 < 0
                    || u32::from((*v.slot.add(i2 as usize)).tier) <= SIFT_TIER_P1
                    || (*v.slot.add(i2 as usize)).db == cand_db
                    || defer_starved(*v.first_due.add(i2 as usize), now)
                {
                    return i2;
                }
            } else {
                defer_add(&mut *defer, cand_db);
            }
        }
    }
}

/// Internal claim helper exported for `sched_host.c`'s `sift_maint_run` loop.
///
/// # Safety
/// `m`, `host`, and `out` must be valid.
pub(crate) unsafe fn sift_rs_maint_claim_next(
    m: *mut sift_abi::HostMaintTable,
    host: *const CMaintHost,
    db: u32,
    allow_cold: bool,
    pace: bool,
    out: *mut CMaintClaim,
) -> bool {
    // SAFETY: acquires lock on `m`; all host callbacks used here are non-throwing.
    unsafe {
        let now = (*host).now.map_or(0, |f| f());
        let v = fetch_full_view(m);
        let mut defer = CMaintDeferDbs::default();
        sift_maint_host_lock(m);
        let maxw = load_u32(v.max_workers);
        if pace && (maxw == 0 || *v.nclaimed >= maxw || workers_taken(&v) > maxw as i32) {
            sift_maint_host_unlock(m);
            return false;
        }
        let defer_ptr = if pace {
            &mut defer as *mut CMaintDeferDbs
        } else {
            core::ptr::null_mut()
        };
        let i = pick_paced(
            m, &v, host, db, allow_cold, now, PICK_BEST, false, true, defer_ptr, true,
        );
        if i < 0 {
            sift_maint_host_unlock(m);
            return false;
        }
        let iu = i as usize;
        (*v.seq).fetch_add(1, Ordering::Relaxed);
        fence(Ordering::Release);
        let s = &mut *v.slot.add(iu);
        s.state = SIFT_SLOT_CLAIMED;
        s.pid = (*host).self_pid.map_or(0, |f| f());
        *v.next_gen = (*v.next_gen).wrapping_add(1);
        s.generation = *v.next_gen;
        s.claimed_at = now;
        if u32::from(s.kind) == SIFT_MK_DERIVED_REFRESH {
            let r = refresh_claimed((*v.part_key.add(iu)).refresh());
            (*v.part_key.add(iu)).set_refresh(r);
        }
        s.phase = SIFT_PHASE_SCAN;
        s.last_skip = SIFT_SKIP_NONE as u8;
        sift_maint_dequeue(m, s);
        s.not_before = 0;
        *v.unsettled_horizon.add(iu) = 0;
        let nc = *v.nclaimed;
        s.active_pos = nc as u16;
        let maxw_now = load_u32(v.max_workers) as i32;
        let pool = kick_pool(
            m,
            &v,
            u32::from(s.tier),
            slot_is_derived_incr(&v, s),
            maxw_now,
            now,
        );
        *v.live.add(nc as usize) = CMaintLive {
            pool,
            ..CMaintLive::default()
        };
        *v.claimed.add(nc as usize) = i as u16;
        *v.nclaimed = nc + 1;
        *v.claim_seq = (*v.claim_seq).wrapping_add(1);
        (*v.stats).claimed += 1;
        (*v.tally.add(iu)).claims += 1;
        sift_maint_host_watch_attempt(m, v.slot.add(iu));
        let claim = CMaintClaim {
            slot: i,
            generation: s.generation,
            db: s.db,
            rel: s.rel,
            kind: u32::from(s.kind),
            tier: u32::from(s.tier),
            part_id: s.part_id,
            score: s.score,
            failures: s.failures,
            enqueued_at: s.enqueued_at,
            prepared_xid: *v.prepared_xid.add(iu),
            _pad0: 0,
            cursor: *v.cursor.add(iu),
            part_key: *v.part_key.add(iu),
            prior_done: s.done,
            prior_total: s.total,
            prior_bytes_written: s.bytes_written,
            quanta: s.quanta,
            _pad1: [0; 7],
            first_due: *v.first_due.add(iu),
        };
        *out = claim;
        let d = db_dir_find_view(&v, s.db);
        let db_has_tier = d >= 0 && (*v.db_dir.add(d as usize)).tier_count[usize::from(s.tier)] > 0;
        let tier_drained = *v.queued_tier.add(usize::from(s.tier)) == 0 || !db_has_tier;
        sift_maint_end(m);
        if tier_drained && let Some(clear_fn) = (*host).clear_starved {
            clear_fn(claim.tier, claim.db, now);
        }
        true
    }
}

/// # Safety
/// `m`, `host`, and `out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_claim(
    m: *mut sift_abi::HostMaintTable,
    host: *const CMaintHost,
    db: u32,
    allow_cold: bool,
    out: *mut CMaintClaim,
) -> bool {
    // SAFETY: forwards to `sift_rs_maint_claim_next`.
    unsafe { sift_rs_maint_claim_next(m, host, db, allow_cold, false, out) }
}

/// # Safety
/// `m`, `host`, and `claim` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_complete(
    m: *mut sift_abi::HostMaintTable,
    host: *const CMaintHost,
    claim: *const CMaintClaim,
    mut result: u32,
) -> bool {
    // SAFETY: acquires writer bracket on `m`.
    unsafe {
        let now = (*host).now.map_or(0, |f| f());
        let self_pid = (*host).self_pid.map_or(0, |f| f());
        let c = &*claim;
        let su = c.slot as usize;
        let v = fetch_full_view(m);
        let mut wakes = [0i32; SIFT_MAINT_REL_HOLDS];
        sift_maint_begin(m);
        let s = &mut *v.slot.add(su);
        if s.state != SIFT_SLOT_CLAIMED || s.generation != c.generation || s.pid != self_pid {
            sift_maint_end(m);
            return false;
        }
        let nwake = sift_maint_rel_hold_wakes(m, s.db, s.rel, wakes.as_mut_ptr());
        let lv = *v.live.add(usize::from(s.active_pos) % MAX_WORKERS);
        let wal_bytes = lv.wal_bytes;
        if result == SIFT_MSTEP_DONE || result == SIFT_MSTEP_MORE {
            let cum_done = s.done.saturating_add(lv.done);
            let cum_total = if lv.total > 0 {
                s.total.max(s.done.saturating_add(lv.total))
            } else {
                s.total
            };
            s.done = cum_done;
            s.total = if cum_total > 0 {
                cum_total.max(s.done)
            } else {
                0
            };
            s.bytes_written = s.bytes_written.saturating_add(lv.bytes_written);
        }
        sift_maint_unclaim(m, s);
        if result == SIFT_MSTEP_FAILED && skip_is_transient(u32::from(s.last_skip)) {
            result = if u32::from(s.last_skip) == SIFT_SKIP_LOCK_BUSY {
                SIFT_MSTEP_BUSY
            } else {
                SIFT_MSTEP_DEFERRED
            };
        }
        s.backed_off = result == SIFT_MSTEP_BUSY || result == SIFT_MSTEP_DEFERRED;
        sift_maint_tally_end(m, c.slot, result as i32, wal_bytes);
        let mut requeue = true;
        let mut not_before = 0i64;
        match result {
            SIFT_MSTEP_DONE | SIFT_MSTEP_MORE => {
                let kind = u32::from(s.kind);
                if result == SIFT_MSTEP_DONE
                    && matches!(
                        kind,
                        SIFT_MK_MERGE_PART
                            | SIFT_MK_SCOPE_REFRESH
                            | SIFT_MK_TAIL_SHRINK
                            | SIFT_MK_DERIVED_REFRESH
                    )
                {
                    *sift_maint_recent(m, s.db, s.rel, kind) = CMaintRecent {
                        db: s.db,
                        rel: s.rel,
                        at: now,
                        kind,
                        skip: u32::from(s.last_skip),
                    };
                }
                (*v.stats).completed += 1;
                s.crashes = 0;
                s.failures = s.inherited_failures;
                s.enqueued_at = now;
                if kind == SIFT_MK_DERIVED_REFRESH {
                    if result == SIFT_MSTEP_MORE {
                        s.quanta = s.quanta.saturating_add(1);
                        if u32::from(s.tier) == SIFT_TIER_P2 {
                            s.score = sift_maint_score(SIFT_TIER_P2, 0);
                        }
                    } else {
                        s.quanta = 0;
                    }
                } else {
                    s.quanta = if result == SIFT_MSTEP_MORE {
                        s.quanta.saturating_add(1)
                    } else {
                        0
                    };
                }
                requeue = result == SIFT_MSTEP_MORE
                    || (s.rerun != 0 && u32::from(s.last_skip) != SIFT_SKIP_STANDBY_STREAM);
                if result == SIFT_MSTEP_DONE && requeue {
                    (*v.tally.add(su)).reruns += 1;
                    s.done = 0;
                    s.total = 0;
                    s.bytes_written = 0;
                    *v.first_due.add(su) = now;
                    if kind == SIFT_MK_DERIVED_REFRESH {
                        let mut rf = (*v.part_key.add(su)).refresh();
                        rf.flags = 0;
                        (*v.part_key.add(su)).set_refresh(rf);
                    }
                }
                not_before = if result == SIFT_MSTEP_DONE {
                    sift_maint_debounce(m, s, now)
                } else {
                    0
                };
            }
            SIFT_MSTEP_BUSY => not_before = now.wrapping_add(SIFT_MAINT_BUSY_US),
            SIFT_MSTEP_DEFERRED => {
                let delta = if u32::from(s.last_skip) == SIFT_SKIP_PACER_OLTP {
                    SIFT_MAINT_BUSY_US
                } else {
                    SIFT_MAINT_DEFER_US
                };
                not_before = now.wrapping_add(delta);
            }
            SIFT_MSTEP_FAILED => {
                s.failures += 1;
                not_before =
                    now.wrapping_add(sift_maint_kind_backoff_us(m, u32::from(s.kind), s.failures));
            }
            SIFT_MSTEP_GONE => {
                (*v.stats).completed += 1;
                requeue = false;
            }
            _ => {}
        }
        if !requeue && result == SIFT_MSTEP_GONE {
            let errs = slice::from_raw_parts_mut(v.job_errs, SIFT_MAINT_JOB_ERRS);
            for je in errs.iter_mut() {
                if je.sqlstate != 0 && je.db == s.db && je.rel == s.rel && je.kind == s.kind {
                    core::ptr::write_bytes(je as *mut CMaintJobErr, 0, 1);
                }
            }
        }
        if requeue {
            sift_maint_requeue(m, s, not_before);
        } else {
            sift_maint_slot_free(m, c.slot);
        }
        sift_maint_requeue_refused(m);
        sift_maint_end(m);
        if let Some(wake_fn) = (*host).wake {
            for &procno in &wakes[..(nwake.max(0) as usize)] {
                wake_fn(procno);
            }
        }
        true
    }
}

/// Helper for `sched_host.c`'s `sift_maint_run` loop.
///
/// # Safety
/// `m` and `host` must be valid.
pub(crate) unsafe fn sift_rs_maint_other_db_waits(
    m: *mut sift_abi::HostMaintTable,
    host: *const CMaintHost,
    db: u32,
    mode: u32,
) -> bool {
    // SAFETY: acquires lock on `m`.
    unsafe {
        let now = (*host).now.map_or(0, |f| f());
        let v = fetch_full_view(m);
        let mut defer = CMaintDeferDbs::default();
        sift_maint_host_lock(m);
        let waits = pick_paced(
            m, &v, host, db, true, now, mode, false, false, &mut defer, false,
        ) >= 0;
        sift_maint_host_unlock(m);
        waits
    }
}

/// # Safety
/// `m` must be null or point to a valid `SiftMaintShmem`.
pub unsafe fn sift_maint_note_derived_building(
    m: *mut sift_abi::HostMaintTable,
    db: u32,
    rel: u32,
    is_scope: bool,
) {
    if m.is_null() {
        return;
    }
    let r = CMaintReq {
        db,
        rel,
        kind: SIFT_MK_DERIVED_REFRESH,
        ..CMaintReq::default()
    };
    let flag = building_flag(is_scope);
    // SAFETY: acquires writer bracket on `m`.
    unsafe {
        let v = fetch_full_view(m);
        sift_maint_begin(m);
        let i = find_slot(&v, key_hash(&r), &r);
        if i >= 0 {
            let iu = i as usize;
            let slots = slice::from_raw_parts(v.slot, MAINT_SLOTS);
            let pkeys = slice::from_raw_parts(v.part_key, MAINT_SLOTS);
            let was_fast =
                slots[iu].state == SIFT_SLOT_QUEUED && slot_is_building_fast(slots, pkeys, iu);
            let mut rf = (*v.part_key.add(iu)).refresh();
            rf.flags |= flag;
            (*v.part_key.add(iu)).set_refresh(rf);
            let pkeys2 = slice::from_raw_parts(v.part_key, MAINT_SLOTS);
            if slots[iu].state == SIFT_SLOT_QUEUED
                && !was_fast
                && slot_is_building_fast(slots, pkeys2, iu)
            {
                *v.nqueued_building_fast += 1;
            }
        }
        sift_maint_end(m);
    }
}

// ============================================================================
// Purge (`src/core/maint/sched_purge.c`)
// ============================================================================

unsafe fn vacuum_covers(
    kind: u32,
    part: u64,
    req_seq: u64,
    prepared_xid: u32,
    settled_seq: u64,
    parts: *const c_void,
) -> bool {
    if settled_seq == u64::MAX {
        return true;
    }
    if req_seq > settled_seq || prepared_xid != 0 || kind == SIFT_MK_QUARANTINE_MARK {
        return false;
    }
    if parts.is_null() {
        return true;
    }
    if kind != SIFT_MK_COMPACT_PART {
        return false;
    }
    // SAFETY: `parts` is a valid non-null `SiftU64Set`.
    unsafe { sift_maint_host_u64set_has(parts, part) }
}

unsafe fn purge_impl(
    m: *mut sift_abi::HostMaintTable,
    db: u32,
    rel: u32,
    settled_seq: u64,
    parts: *const c_void,
) {
    // SAFETY: acquires writer bracket on `m`.
    unsafe {
        let v = fetch_full_view(m);
        sift_maint_begin(m);
        if rel != 0 {
            let rb = sift_maint_rel_bucket(db, rel) as usize;
            let mut i = *v.rel_head.add(rb);
            while i >= 0 {
                let iu = i as usize;
                let next = (*v.slot.add(iu)).rel_next;
                let s = &*v.slot.add(iu);
                if s.db == db
                    && s.rel == rel
                    && vacuum_covers(
                        u32::from(s.kind),
                        s.part_id,
                        *v.slot_seq.add(iu),
                        *v.prepared_xid.add(iu),
                        settled_seq,
                        parts,
                    )
                {
                    sift_maint_dequeue(m, v.slot.add(iu));
                    sift_maint_slot_free(m, i);
                }
                i = next;
            }
        } else if *v.db_dir_overflow == 0 {
            let d = db_dir_find_view(&v, db);
            let mut i = if d >= 0 {
                (*v.db_dir.add(d as usize)).head
            } else {
                -1
            };
            while i >= 0 {
                let iu = i as usize;
                let next = (*v.slot.add(iu)).db_next;
                sift_maint_dequeue(m, v.slot.add(iu));
                sift_maint_slot_free(m, i);
                i = next;
            }
        } else {
            let mut at = (*v.nqueued as i32) - 1;
            while at >= 0 {
                let si = i32::from(*v.queued.add(at as usize));
                if (*v.slot.add(si as usize)).db == db {
                    sift_maint_dequeue(m, v.slot.add(si as usize));
                    sift_maint_slot_free(m, si);
                }
                at -= 1;
            }
        }
        let nref = *v.nrefused as usize;
        let refused = slice::from_raw_parts_mut(v.refused, SIFT_MAINT_REFUSED);
        let mut kept = 0usize;
        for k in 0..nref {
            let f = refused[k];
            let drop_it = f.db == db
                && (rel == 0
                    || (f.rel == rel
                        && vacuum_covers(
                            u32::from(f.kind),
                            f.part_id,
                            f.req_seq,
                            f.prepared_xid,
                            settled_seq,
                            parts,
                        )));
            if !drop_it {
                refused[kept] = f;
                kept += 1;
            }
        }
        *v.nrefused = kept as u32;
        if rel == 0 {
            sift_maint_db_clear_rescan(m, db);
        }
        sift_maint_requeue_refused(m);
        sift_maint_end(m);
    }
}

/// # Safety
/// `m` must point to a valid `SiftMaintShmem`.
pub unsafe fn sift_maint_db_purge(m: *mut sift_abi::HostMaintTable, db: u32) {
    // SAFETY: `m` is valid.
    unsafe { purge_impl(m, db, 0, u64::MAX, core::ptr::null()) }
}

/// # Safety
/// `m` must point to a valid `SiftMaintShmem`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_rel_purge(m: *mut sift_abi::HostMaintTable, db: u32, rel: u32) {
    // SAFETY: `m` is valid.
    unsafe { purge_impl(m, db, rel, u64::MAX, core::ptr::null()) }
}

/// # Safety
/// `m` must point to a valid `SiftMaintShmem`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_rel_purge_vacuum(
    m: *mut sift_abi::HostMaintTable,
    db: u32,
    rel: u32,
    settled_seq: u64,
) {
    // SAFETY: `m` is valid.
    unsafe { purge_impl(m, db, rel, settled_seq, core::ptr::null()) }
}

/// # Safety
/// `m` must point to a valid `SiftMaintShmem`, and `parts` may be null or a valid `SiftU64Set`.
pub unsafe fn sift_maint_part_purge_vacuum(
    m: *mut sift_abi::HostMaintTable,
    db: u32,
    rel: u32,
    parts: *const c_void,
    settled_seq: u64,
) {
    if settled_seq != 0 {
        // SAFETY: `m` and `parts` are valid.
        unsafe { purge_impl(m, db, rel, settled_seq, parts) }
    }
}
