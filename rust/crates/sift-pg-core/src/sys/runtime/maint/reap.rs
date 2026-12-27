//! C-ABI FFI exports for maintenance worker lifecycle, dead-PID/lease reaping,
//! and relation read-heat decay (`src/core/maint/sched_reap.c` -> `sift-maint::sched::reap`).

use core::cell::Cell;
use core::slice;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use sift_maint::step_fsm::kind_backoff_us;
use sift_maint::types::{MAINT_SLOTS, MAX_WORKERS, SkipReason};
use sift_shm::fmix32;

use crate::sys::runtime::maint::sched::CMaintRelHold;
use crate::sys::runtime::maint::sched::CMaintSlot;
use crate::sys::runtime::maint::sched::CMaintWorkerSlot;
use crate::sys::runtime::maint::sched::SIFT_MAINT_REL_HOLDS;
use crate::sys::runtime::maint::sched::maint_kind_from_u8;

const MAINT_HEAT_SLOTS: usize = 1024;

#[derive(Copy, Clone, Debug)]
pub struct CWorkerTicket {
    pub worker: i32,
    pub generation: u16,
    pub pool: u8,
    pub session_launched: u8,
}

#[derive(Copy, Clone, Debug)]
pub struct CReapOwners {
    pub gen_seen: u32,
    pub lapsed: bool,
    pub _pad: [u8; 3],
    pub worker_gen: [i32; MAX_WORKERS],
}

#[derive(Copy, Clone, Debug)]
pub struct CReapClaimOut {
    pub slot_idx: i32,
    pub backoff_us: i64,
}

#[inline]
unsafe fn free_worker_slot(ws: &mut CMaintWorkerSlot, active_workers: *mut u32) {
    let generation = ws.generation;
    *ws = CMaintWorkerSlot {
        generation,
        ..CMaintWorkerSlot::default()
    };
    // SAFETY: `active_workers` is a valid aligned DSM `u32` atomic.
    unsafe { (&*active_workers.cast::<AtomicU32>()).fetch_sub(1, Ordering::AcqRel) };
}

/// Free one worker slot and decrement `active_workers`.
///
/// # Safety
/// `workers` holds `MAX_WORKERS` entries; `active_workers` is a valid DSM `u32` atomic.
pub unsafe fn sift_rs_maint_worker_free(
    workers: *mut CMaintWorkerSlot,
    active_workers: *mut u32,
    w: i32,
) {
    if workers.is_null() || active_workers.is_null() || w < 0 || (w as usize) >= MAX_WORKERS {
        return;
    }
    // SAFETY: caller holds `m->lock` exclusively.
    unsafe { free_worker_slot(&mut *workers.add(w as usize), active_workers) };
}

/// Clear any starting (`state == 1`) worker slots when `incompatible != 0`.
///
/// # Safety
/// `workers` holds `MAX_WORKERS` entries; `active_workers` is a valid DSM `u32` atomic.
pub unsafe fn sift_rs_maint_worker_clear_starting(
    workers: *mut CMaintWorkerSlot,
    active_workers: *mut u32,
) {
    if workers.is_null() || active_workers.is_null() {
        return;
    }
    // SAFETY: caller holds `m->lock` exclusively.
    unsafe {
        for ws in slice::from_raw_parts_mut(workers, MAX_WORKERS) {
            if ws.state == 1 {
                free_worker_slot(ws, active_workers);
            }
        }
    }
}

/// Transition a worker slot to `state = 2` (running) on connect.
///
/// # Safety
/// `workers` holds `MAX_WORKERS` entries; `active_workers` is valid; caller holds `m->lock` exclusively.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_maint_worker_started(
    workers: *mut CMaintWorkerSlot,
    active_workers: *mut u32,
    incompatible: bool,
    maxw: i32,
    t: CWorkerTicket,
    db: u32,
    pid: i32,
    procno: i32,
) -> bool {
    if workers.is_null()
        || active_workers.is_null()
        || t.worker < 0
        || (t.worker as usize) >= MAX_WORKERS
    {
        return false;
    }
    // SAFETY: caller holds `m->lock` exclusively.
    unsafe {
        let arr = slice::from_raw_parts_mut(workers, MAX_WORKERS);
        let taken = arr.iter().filter(|w| w.state != 0).count() as i32;
        let ws = &mut arr[t.worker as usize];
        let mut ok = !incompatible && ws.generation == t.generation && ws.state != 2;
        if ok && taken + i32::from(ws.state == 0) > maxw {
            if ws.state == 1 {
                free_worker_slot(ws, active_workers);
            }
            ok = false;
        }
        if ok && ws.state == 0 {
            (&*active_workers.cast::<AtomicU32>()).fetch_add(1, Ordering::AcqRel);
        }
        if ok {
            *ws = CMaintWorkerSlot {
                state: 2,
                pool: t.pool,
                generation: t.generation,
                pid,
                procno,
                db,
                lease_until: 0,
            };
        }
        ok
    }
}

/// True if any worker slot `< worker` serves `db`.
///
/// # Safety
/// `workers` holds `MAX_WORKERS` entries; caller holds `m->lock`.
pub unsafe fn sift_rs_maint_worker_has_earlier(
    workers: *const CMaintWorkerSlot,
    worker: i32,
    db: u32,
) -> bool {
    if workers.is_null() || worker <= 0 || db == 0 {
        return false;
    }
    let lim = (worker as usize).min(MAX_WORKERS);
    // SAFETY: caller holds `m->lock`.
    let arr = unsafe { slice::from_raw_parts(workers, lim) };
    arr.iter().any(|w| w.state != 0 && w.db == db)
}

/// Retire a throttled worker if an earlier slot already serves its database.
///
/// # Safety
/// `workers` holds `MAX_WORKERS` entries; `active_workers` valid; caller holds `m->lock` exclusively.
pub unsafe fn sift_rs_maint_worker_retire_throttled(
    workers: *mut CMaintWorkerSlot,
    active_workers: *mut u32,
    worker: i32,
    pid: i32,
) -> bool {
    if workers.is_null()
        || active_workers.is_null()
        || worker <= 0
        || (worker as usize) >= MAX_WORKERS
    {
        return false;
    }
    // SAFETY: caller holds `m->lock` exclusively.
    unsafe {
        let ws = &*workers.add(worker as usize);
        if ws.state == 2
            && ws.pid == pid
            && sift_rs_maint_worker_has_earlier(workers, worker, ws.db)
        {
            sift_rs_maint_worker_free(workers, active_workers, worker);
            return true;
        }
        false
    }
}

/// Retire an excess worker when active workers exceed `maxw`.
///
/// # Safety
/// `workers` holds `MAX_WORKERS` entries; `active_workers` valid; caller holds `m->lock` exclusively.
pub unsafe fn sift_rs_maint_worker_retire_excess(
    workers: *mut CMaintWorkerSlot,
    active_workers: *mut u32,
    worker: i32,
    pid: i32,
    maxw: i32,
) -> bool {
    if workers.is_null()
        || active_workers.is_null()
        || worker < 0
        || (worker as usize) >= MAX_WORKERS
    {
        return false;
    }
    // SAFETY: caller holds `m->lock` exclusively.
    unsafe {
        let arr = slice::from_raw_parts(workers, MAX_WORKERS);
        let taken = arr.iter().filter(|w| w.state != 0).count() as i32;
        let ws = &arr[worker as usize];
        if ws.state == 2 && ws.pid == pid && taken > maxw {
            sift_rs_maint_worker_free(workers, active_workers, worker);
            return true;
        }
        false
    }
}

/// Collect distinct sorted owner PIDs from workers, claimed slots, and relation holds.
/// Returns the number of unique PIDs written into `pids_out`.
///
/// # Safety
/// Caller holds `m->lock`; all pointers valid with stated capacities.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_maint_collect_owner_pids(
    workers: *const CMaintWorkerSlot,
    slots: *const CMaintSlot,
    claimed: *const u16,
    nclaimed: u32,
    rel_holds: *const CMaintRelHold,
    rel_holds_active: u32,
    next_gen: u32,
    now: i64,
    owners_out: &mut CReapOwners,
    pids_out: *mut i32,
    pids_cap: usize,
) -> usize {
    if workers.is_null() || slots.is_null() || pids_out.is_null() {
        return 0;
    }
    // SAFETY: caller holds `m->lock` and all slices are valid.
    unsafe {
        let w_arr = slice::from_raw_parts(workers, MAX_WORKERS);
        let s_arr = slice::from_raw_parts(slots, MAINT_SLOTS);
        let c_arr = slice::from_raw_parts(claimed, (nclaimed as usize).min(MAINT_SLOTS));
        let mut lapsed = false;
        let mut worker_gen = [-1i32; MAX_WORKERS];
        let mut pids = Vec::with_capacity(MAX_WORKERS + c_arr.len() + SIFT_MAINT_REL_HOLDS);

        for (w, ws) in w_arr.iter().enumerate() {
            let running = ws.state == 2;
            lapsed |= ws.state == 1 && ws.lease_until < now;
            worker_gen[w] = if running {
                i32::from(ws.generation)
            } else {
                -1
            };
            if running {
                pids.push(ws.pid);
            }
        }
        for &slot_u16 in c_arr {
            pids.push(s_arr[usize::from(slot_u16)].pid);
        }
        if rel_holds_active > 0 && !rel_holds.is_null() {
            for h in slice::from_raw_parts(rel_holds, SIFT_MAINT_REL_HOLDS) {
                if h.count > 0 {
                    pids.push(h.pid);
                }
            }
        }
        pids.sort_unstable();
        pids.dedup();
        let out_n = pids.len().min(pids_cap);
        for (k, &pid) in pids.iter().take(out_n).enumerate() {
            *pids_out.add(k) = pid;
        }
        *owners_out = CReapOwners {
            gen_seen: next_gen,
            lapsed,
            _pad: [0; 3],
            worker_gen,
        };
        out_n
    }
}

/// Reap lapsed worker leases, dead worker slots, dead rel_holds, and collect dead claimed slots
/// (marking their `failures`, `crashes`, `last_skip` and returning their backoff durations for C
/// to call `sift_maint_unclaim`/`sift_maint_requeue`/`sift_maint_tally_end`).
///
/// # Safety
/// Caller holds `m->lock` exclusively; all pointers valid.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_maint_reap_dead(
    workers: *mut CMaintWorkerSlot,
    active_workers: *mut u32,
    lease_lapsed_stat: *mut u64,
    rel_holds: *mut CMaintRelHold,
    rel_holds_active: *mut u32,
    slots: *mut CMaintSlot,
    claimed: *const u16,
    nclaimed: u32,
    naptime_ms: u32,
    now: i64,
    dead_pids: *const i32,
    ndead: usize,
    owners: &CReapOwners,
    reap_claims_out: *mut CReapClaimOut,
    reap_claims_cap: usize,
) -> usize {
    if workers.is_null() || active_workers.is_null() || slots.is_null() {
        return 0;
    }
    // SAFETY: caller holds `m->lock` exclusively.
    unsafe {
        let dead = if ndead == 0 || dead_pids.is_null() {
            &[][..]
        } else {
            slice::from_raw_parts(dead_pids, ndead)
        };
        let is_dead = |pid: i32| -> bool {
            if dead.len() <= 4 {
                dead.contains(&pid)
            } else {
                dead.binary_search(&pid).is_ok()
            }
        };
        let o = &*owners;
        let w_arr = slice::from_raw_parts_mut(workers, MAX_WORKERS);
        for (w, ws) in w_arr.iter_mut().enumerate() {
            if ws.state == 1 && ws.lease_until < now {
                free_worker_slot(ws, active_workers);
                if !lease_lapsed_stat.is_null() {
                    *lease_lapsed_stat += 1;
                }
            } else if ws.state == 2
                && i32::from(ws.generation) == o.worker_gen[w]
                && is_dead(ws.pid)
            {
                free_worker_slot(ws, active_workers);
            }
        }
        if !rel_holds.is_null() && !rel_holds_active.is_null() && *rel_holds_active > 0 {
            for h in slice::from_raw_parts_mut(rel_holds, SIFT_MAINT_REL_HOLDS) {
                if h.count > 0 && is_dead(h.pid) {
                    *h = CMaintRelHold::default();
                    *rel_holds_active = (*rel_holds_active).saturating_sub(1);
                }
            }
        }
        let s_arr = slice::from_raw_parts_mut(slots, MAINT_SLOTS);
        let c_arr = slice::from_raw_parts(claimed, (nclaimed as usize).min(MAINT_SLOTS));
        let mut count = 0usize;
        for &slot_u16 in c_arr.iter().rev() {
            let idx = usize::from(slot_u16);
            let s = &mut s_arr[idx];
            if s.generation <= o.gen_seen && is_dead(s.pid) {
                s.failures += 1;
                s.crashes += 1;
                s.last_skip = SkipReason::Error as u8;
                let mk = maint_kind_from_u8(s.kind);
                let backoff_us = kind_backoff_us(mk, s.failures, naptime_ms);
                if !reap_claims_out.is_null() && count < reap_claims_cap {
                    *reap_claims_out.add(count) = CReapClaimOut {
                        slot_idx: idx as i32,
                        backoff_us,
                    };
                    count += 1;
                }
            }
        }
        count
    }
}

/// Compute failure backoff in microseconds via `sift_maint::step_fsm::kind_backoff_us`.
pub fn sift_rs_maint_kind_backoff_us(kind: u8, failures: u32, naptime_ms: u32) -> i64 {
    let mk = maint_kind_from_u8(kind);
    kind_backoff_us(mk, failures, naptime_ms)
}

thread_local! {
    static HEAT_READS: Cell<u32> = const { Cell::new(0) };
}

/// Sampled 1-in-128 relation read heat increment (`sift_maint_heat_note`).
///
/// # Safety
/// `heat` must point to `MAINT_HEAT_SLOTS` (1024) aligned DSM `u32` atomics.
pub unsafe fn sift_rs_maint_heat_note(heat: *mut u32, rel: u32) {
    if heat.is_null() {
        return;
    }
    let next = HEAT_READS.with(|c| {
        let v = c.get().wrapping_add(1);
        c.set(v);
        v
    });
    if (next & 127) == 0 {
        let idx = (fmix32(rel) as usize) % MAINT_HEAT_SLOTS;
        // SAFETY: `idx < MAINT_HEAT_SLOTS` within DSM `heat[1024]`.
        unsafe { (&*heat.add(idx).cast::<AtomicU32>()).fetch_add(1, Ordering::Relaxed) };
    }
}

/// Read relation heat counter (`sift_maint_heat`).
///
/// # Safety
/// `heat` must point to `MAINT_HEAT_SLOTS` (1024) aligned DSM `u32` atomics.
pub unsafe fn sift_rs_maint_heat(heat: *const u32, rel: u32) -> u32 {
    if heat.is_null() {
        return 0;
    }
    let idx = (fmix32(rel) as usize) % MAINT_HEAT_SLOTS;
    // SAFETY: `idx < MAINT_HEAT_SLOTS` within DSM `heat[1024]`.
    unsafe { (&*heat.add(idx).cast::<AtomicU32>()).load(Ordering::Relaxed) }
}

/// Halve all heat counters once per `naptime_ms` (`sift_maint_heat_decay_due`).
///
/// # Safety
/// `heat` holds 1024 aligned DSM `u32` atomics; `heat_decayed_us` is a valid DSM `u64` atomic.
pub unsafe fn sift_rs_maint_heat_decay_due(
    heat: *mut u32,
    heat_decayed_us: *mut u64,
    naptime_ms: u32,
    now: i64,
) {
    if heat.is_null() || heat_decayed_us.is_null() {
        return;
    }
    // SAFETY: caller guarantees valid DSM atomics.
    unsafe {
        let ts_a = &*heat_decayed_us.cast::<AtomicU64>();
        let at = ts_a.load(Ordering::Relaxed);
        let period = u64::from(naptime_ms.max(1)) * 1000;
        let naps = (now.wrapping_sub(at as i64) as u64) / period;
        if naps == 0
            || ts_a
                .compare_exchange(at, now as u64, Ordering::AcqRel, Ordering::Relaxed)
                .is_err()
        {
            return;
        }
        let shift = naps.min(31) as u32;
        for i in 0..MAINT_HEAT_SLOTS {
            let cell = &*heat.add(i).cast::<AtomicU32>();
            let cur = cell.load(Ordering::Relaxed);
            cell.store(cur >> shift, Ordering::Relaxed);
        }
    }
}
