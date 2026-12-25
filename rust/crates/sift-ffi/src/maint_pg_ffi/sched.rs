//! Rust replacement for `maint_sched_host_pg.c` and `maint_sched_pg.c`:
//! Direct Rust host hooks for `tbc_rest_ffi::maint_*`, 4-heap index, 4-tier picker,
//! admission, worker lifecycle, dead-PID reaper, heat decay, tail cursors, and clean stamps.

use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};

use crate::core_runtime::maint_pick::sift_rs_maint_pick;
use crate::core_runtime::maint_pick_aux::{
    sift_rs_maint_admission, sift_rs_maint_admission_blocker, sift_rs_maint_due_soon_idx,
    sift_rs_maint_has_due_p0, sift_rs_maint_needs_worker, sift_rs_maint_pick_derived_incr,
};
use crate::core_runtime::maint_reap::{
    CReapClaimOut, CReapOwners, sift_rs_maint_collect_owner_pids, sift_rs_maint_heat,
    sift_rs_maint_heat_decay_due, sift_rs_maint_heat_note, sift_rs_maint_kind_backoff_us,
    sift_rs_maint_reap_dead, sift_rs_maint_worker_clear_starting, sift_rs_maint_worker_free,
    sift_rs_maint_worker_has_earlier, sift_rs_maint_worker_retire_excess,
    sift_rs_maint_worker_retire_throttled, sift_rs_maint_worker_started,
};
use crate::core_runtime::maint_sched::{
    CMaintCleanStamp, CMaintShmemView, CMaintSlot, CMaintTailSlot, CMaintWorkerSlot, CTailCursor,
    sift_rs_maint_clean_get, sift_rs_maint_clean_set, sift_rs_maint_evict_victim,
    sift_rs_maint_idx_init, sift_rs_maint_idx_insert, sift_rs_maint_idx_remove,
    sift_rs_maint_tail_get, sift_rs_maint_tail_set,
};
use crate::tbc_rest_ffi::maint_claim::{
    sift_maint_complete, sift_maint_db_purge, sift_rs_maint_claim_next,
    sift_rs_maint_other_db_waits,
};
use crate::tbc_rest_ffi::maint_db::{
    sift_maint_db_connect_failed, sift_maint_db_dir_acquire, sift_maint_db_dir_release,
    sift_maint_rel_hold_wakes,
};
use crate::tbc_rest_ffi::maint_kick::sift_maint_dispatch;
use crate::tbc_rest_ffi::maint_sched::{sift_maint_requeue, sift_maint_unclaim};
use crate::tbc_rest_ffi::maint_snapshot::sift_maint_tally_end;
use crate::tbc_rest_ffi::maint_types::{
    CMaintAdmission, CMaintClaim, CMaintDeferDbs, CMaintFullView, CMaintHost, CMaintTicket,
    SIFT_MAINT_COALESCED_SHARDS, SIFT_MAINT_DEFER_STARVE_US, SIFT_TIER_P0,
};

use super::runtime::sift_maint_table;
use super::{
    SIFT_MAINT_MAX_WORKERS, SIFT_MAINT_MODE_DYNAMIC, SIFT_MAINT_REAPED, SIFT_MAINT_REL_HOLDS,
    SIFT_MAINT_SLOTS, SIFT_MAINT_YIELD_CHECK_US, SIFT_SKIP_ERROR, SiftPmLeafArgs, fetch_shmem_ptrs,
    leaf_op, leaf_q, my_db_id, pg_call,
};

const PICK_STARVED: u32 = 3;
const PICK_UNSERVED: u32 = 2;
const SIFT_UNCONNECTED_TERMINATED: u32 = 0;
const SIFT_UNCONNECTED_FAILED: u32 = 1;
const SIFT_UNCONNECTED_DB_GONE: u32 = 2;

/* ---- Direct Rust host hooks for `tbc_rest_ffi::maint_types` ---- */

pub(crate) unsafe fn host_view(m: *mut c_void, out: *mut CMaintFullView) {
    let p = fetch_shmem_ptrs(m);
    let mut coalesced = [ptr::null_mut(); SIFT_MAINT_COALESCED_SHARDS];
    for (i, dst) in coalesced.iter_mut().enumerate() {
        *dst = p[87 + i].cast();
    }
    // SAFETY: `out` is writable and `p` holds exact pointers from `sift_maint_shmem_ptrs`.
    unsafe {
        *out = CMaintFullView {
            raw: p[0],
            incompatible: p[1].cast(),
            seq: p[2].cast(),
            active_workers: p[3].cast(),
            max_workers: p[4].cast(),
            launcher: p[5].cast(),
            naptime_ms: p[6].cast(),
            nqueued: p[7].cast(),
            nclaimed: p[8].cast(),
            claim_seq: p[9].cast(),
            spawn_seq: p[10].cast(),
            next_gen: p[11].cast(),
            req_seq: p[12].cast(),
            stats: p[13].cast(),
            coalesced_shards: coalesced,
            worker: p[14].cast(),
            khash: p[15].cast(),
            slot: p[16].cast(),
            slot_seq: p[17].cast(),
            prepared_xid: p[18].cast(),
            cursor: p[19].cast(),
            part_key: p[20].cast(),
            unsettled_horizon: p[21].cast(),
            first_due: p[22].cast(),
            tally: p[23].cast(),
            hash_idx: p[24].cast(),
            free_bits: p[25].cast(),
            queued: p[26].cast(),
            claimed: p[27].cast(),
            live: p[28].cast(),
            recent: p[29].cast(),
            queued_tier: p[30].cast(),
            npart_queued: p[31].cast(),
            nqueued_building_fast: p[32].cast(),
            rescan_needed: p[33].cast(),
            tail_deferred: p[34].cast(),
            dbstate: p[35].cast(),
            nrefused: p[36].cast(),
            refused: p[37].cast(),
            ndelay: p[38].cast(),
            db_dir_overflow: p[39].cast(),
            dbstate_active: p[40].cast(),
            rel_head: p[41].cast(),
            db_dir: p[42].cast(),
            db_dir_hash: p[43].cast(),
            db_dir_free: p[44].cast(),
            dbstate_hash: p[45].cast(),
            rel_holds: p[46].cast(),
            rel_holds_active: p[47].cast(),
            job_errs: p[48].cast(),
            job_errs_next: p[49].cast(),
        };
    }
}

fn sched_view(m: *const c_void) -> CMaintShmemView {
    let p = fetch_shmem_ptrs(m.cast_mut());
    // SAFETY: `p` holds exact pointers into `SiftMaintShmem`.
    let (naptime_ms, max_workers) = unsafe {
        (
            *p[6].cast::<u32>(),
            (*p[4].cast::<AtomicU32>()).load(Ordering::Relaxed) as i32,
        )
    };
    CMaintShmemView {
        slot: p[16].cast(),
        queued: p[26].cast(),
        claimed: p[27].cast(),
        live: p[28].cast(),
        worker: p[14].cast(),
        dbstate: p[35].cast(),
        db_dir: p[42].cast(),
        rel_holds: p[46].cast(),
        rel_head: p[41].cast(),
        db_dir_hash: p[43].cast(),
        db_dir_free: p[44].cast(),
        dbstate_hash: p[45].cast(),
        evict_heap: p[50].cast(),
        ready_max_hot: p[51].cast(),
        ready_max_cold: p[52].cast(),
        ready_age_hot: p[53].cast(),
        ready_age_cold: p[54].cast(),
        delay_heap: p[55].cast(),
        first_due: p[22].cast(),
        part_key: p[20].cast(),
        queued_tier: p[30].cast(),
        nevict: p[56].cast(),
        ndelay: p[38].cast(),
        nready_max: p[57].cast(),
        nready_age: p[58].cast(),
        db_dir_overflow: p[39].cast(),
        dbstate_active: p[40].cast(),
        nqueued: p[7].cast(),
        nclaimed: p[8].cast(),
        nqueued_building_fast: p[32].cast(),
        rel_holds_active: p[47].cast(),
        naptime_ms,
        max_workers,
        max_derived_workers: host_max_derived_workers(),
    }
}

pub(crate) unsafe fn host_lock(m: *mut c_void) {
    let _ = leaf_q(4, m, ptr::null(), 2);
}
pub(crate) unsafe fn host_lock_shared(m: *mut c_void) {
    let _ = leaf_q(4, m, ptr::null(), 3);
}
pub(crate) unsafe fn host_unlock(m: *mut c_void) {
    let _ = leaf_q(4, m, ptr::null(), 4);
}
pub(crate) fn host_my_procno() -> i32 {
    leaf_q(4, ptr::null(), ptr::null(), 5) as i64 as i32
}
pub(crate) fn host_max_derived_workers() -> i32 {
    leaf_q(2, ptr::null(), ptr::null(), 10) as i64 as i32
}
pub(crate) fn host_workers_limit() -> i32 {
    leaf_q(2, ptr::null(), ptr::null(), 7) as i64 as i32
}
pub(crate) unsafe fn host_u64set_has(parts: *const c_void, key: u64) -> bool {
    leaf_q(4, parts, key as usize as *const c_void, 7) != 0
}
pub(crate) unsafe fn host_watch_enqueued(m: *mut c_void, slot: *const CMaintSlot) {
    let _ = leaf_q(4, m, slot.cast(), 8);
}
pub(crate) unsafe fn host_watch_attempt(m: *mut c_void, slot: *const CMaintSlot) {
    let _ = leaf_q(4, m, slot.cast(), 9);
}
pub(crate) unsafe fn host_watch_wakes(
    m: *mut c_void,
    self_pid: i32,
    wakes: *const i32,
    nwake: i32,
) {
    let args = [
        self_pid as i64 as u64,
        wakes as usize as u64,
        nwake as i64 as u64,
    ];
    let _ = leaf_q(4, m, args.as_ptr().cast(), 10);
}

/* ---- Core scheduler lock / limits / run loop ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_set_limits(m: *mut c_void, max_workers: u32, naptime_ms: u32) {
    let p = fetch_shmem_ptrs(m);
    let cap = (host_workers_limit().max(0)) as u32;
    // SAFETY: `p[4]` is `&m->max_workers` and `p[6]` is `&m->naptime_ms`.
    unsafe {
        (*p[4].cast::<AtomicU32>()).store(max_workers.min(cap), Ordering::Relaxed);
        *p[6].cast::<u32>() = naptime_ms;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_begin(m: *mut c_void) {
    // SAFETY: acquires maint lock and bumps seqlock.
    unsafe {
        host_lock(m);
        let seq = &*fetch_shmem_ptrs(m)[2].cast::<AtomicU32>();
        seq.store(
            seq.load(Ordering::Relaxed).wrapping_add(1),
            Ordering::Relaxed,
        );
        fence(Ordering::Release);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_end(m: *mut c_void) {
    // SAFETY: bumps seqlock and releases maint lock.
    unsafe {
        fence(Ordering::Release);
        let seq = &*fetch_shmem_ptrs(m)[2].cast::<AtomicU32>();
        seq.store(
            seq.load(Ordering::Relaxed).wrapping_add(1),
            Ordering::Relaxed,
        );
        host_unlock(m);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_run(
    m: *mut c_void,
    host: *const CMaintHost,
    db: u32,
    max_steps: c_int,
    step: *const c_void,
    arg: *mut c_void,
    yielded: *mut bool,
) -> c_int {
    let mut n = 0 as c_int;
    // SAFETY: `yielded` is writable.
    unsafe { *yielded = false };
    pg_call(|| {
        // SAFETY: `CMaintClaim` is POD.
        let mut c: CMaintClaim = unsafe { core::mem::zeroed() };
        let mut next_check = 0i64;
        // SAFETY: `host` is valid.
        let h = unsafe { &*host };
        while n < max_steps
            && !unsafe { *yielded }
            && unsafe { sift_rs_maint_claim_next(m, host, db, true, true, &mut c) }
        {
            let mut sa = SiftPmLeafArgs::default();
            sa.i[0] = 2;
            sa.p[0] = step.cast_mut();
            sa.p[1] = (&raw mut c).cast();
            sa.p[2] = arg;
            sa.u[0] = 20;
            leaf_op(4, &mut sa)?;
            // SAFETY: `m`, `host`, `c` are valid.
            let _ = unsafe { sift_maint_complete(m, host, &c, sa.u[1] as u32) };
            if let Some(pace_fn) = h.pace {
                let mut pa = SiftPmLeafArgs::default();
                pa.i[0] = 3;
                pa.i[1] = i64::from(c.tier);
                pa.p[0] = (pace_fn as usize) as *mut c_void;
                pa.u[0] = 2;
                leaf_op(4, &mut pa)?;
            }
            // SAFETY: `host->now` and `host->should_yield` are valid callbacks.
            let now = unsafe { h.now.map_or(0, |f| f()) };
            let y = unsafe { h.should_yield.is_some_and(|f| f(c.tier, now)) };
            // SAFETY: `yielded` is writable.
            unsafe { *yielded = y };
            if !y && now >= next_check {
                // SAFETY: `m` and `host` are valid.
                unsafe { *yielded = sift_rs_maint_other_db_waits(m, host, db, PICK_STARVED) };
                next_check = now + SIFT_MAINT_YIELD_CHECK_US;
            }
            n += 1;
        }
        if n == 0 {
            // SAFETY: `m` and `host` are valid.
            unsafe { *yielded = sift_rs_maint_other_db_waits(m, host, 0, PICK_UNSERVED) };
        }
        Ok(())
    });
    n
}

/* ---- 1. Index / 4-Heap Bridge ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_idx_init(m: *mut c_void) {
    let v = sched_view(m);
    // SAFETY: `v` points to valid shmem arrays.
    unsafe { sift_rs_maint_idx_init(&v) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_idx_insert(m: *mut c_void, i: c_int) {
    let v = sched_view(m);
    // SAFETY: `v.slot` has `SIFT_MAINT_SLOTS` entries.
    let db = unsafe { (*v.slot.add(i as usize)).db };
    // SAFETY: `m` is locked by caller.
    let d = unsafe { sift_maint_db_dir_acquire(m, db) };
    // SAFETY: `v` is valid.
    unsafe { sift_rs_maint_idx_insert(&v, i, d) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_idx_remove(m: *mut c_void, i: c_int) {
    let v = sched_view(m);
    // SAFETY: `v` is valid.
    let rel_dir = unsafe { sift_rs_maint_idx_remove(&v, i) };
    if rel_dir >= 0 {
        // SAFETY: `m` is locked by caller.
        unsafe { sift_maint_db_dir_release(m, rel_dir) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_evict_victim(m: *const c_void, score: u32) -> c_int {
    let v = sched_view(m);
    // SAFETY: `v` is valid.
    unsafe { sift_rs_maint_evict_victim(&v, score) }
}

/* ---- 2. Picker & Admission Bridge ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_pick(
    m: *const c_void,
    db: u32,
    allow_cold: bool,
    borrow_incr: bool,
    now: i64,
    mode: u32,
    defer: *const CMaintDeferDbs,
) -> c_int {
    let v = sched_view(m);
    // SAFETY: `v` and `defer` are valid.
    unsafe { sift_rs_maint_pick(&v, db, allow_cold, borrow_incr, now, mode, defer.cast()) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_has_due_p0(m: *const c_void, db: u32, now: i64) -> bool {
    let v = sched_view(m);
    // SAFETY: `v` is valid.
    unsafe { sift_rs_maint_has_due_p0(&v, db, now) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_due_soon_idx(m: *const c_void, db: u32, horizon: i64) -> bool {
    let v = sched_view(m);
    // SAFETY: `v` is valid.
    unsafe { sift_rs_maint_due_soon_idx(&v, db, horizon) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_needs_worker(
    m: *const c_void,
    db: u32,
    allow_cold: bool,
    now: i64,
) -> bool {
    let v = sched_view(m);
    // SAFETY: `v` is valid.
    unsafe { sift_rs_maint_needs_worker(&v, db, allow_cold, now) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_pick_derived_incr(
    m: *const c_void,
    now: i64,
    defer: *const CMaintDeferDbs,
) -> c_int {
    let v = sched_view(m);
    // SAFETY: `v` and `defer` are valid.
    unsafe { sift_rs_maint_pick_derived_incr(&v, now, defer.cast()) }
}

pub(crate) fn maint_p0_starving(m: *const c_void, now: i64) -> bool {
    let p = fetch_shmem_ptrs(m.cast_mut());
    // SAFETY: `p[30]` is `queued_tier`, `p[53]` is `ready_age[0]`, `p[58]` is `nready_age`, `p[22]` is `first_due`, `p[16]` is `slot`, `p[6]` is `naptime_ms`.
    unsafe {
        if *p[30].cast::<u32>() == 0 {
            return false;
        }
        let n_age = *p[58].cast::<u32>();
        if n_age == 0 {
            return false;
        }
        let idx = *p[53].cast::<u16>() as usize;
        let sl = &*p[16].cast::<CMaintSlot>().add(idx);
        let fd = *p[22].cast::<i64>().add(idx);
        let nap = i64::from(*p[6].cast::<u32>()) * 1000;
        let thresh = (nap * 2).min(SIFT_MAINT_DEFER_STARVE_US);
        u32::from(sl.tier) == SIFT_TIER_P0 && sl.not_before <= now && now - fd >= thresh
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_step_interrupted(
    m: *const c_void,
    tier: u32,
    progressed: bool,
    now: i64,
) -> bool {
    progressed && tier > SIFT_TIER_P0 && maint_p0_starving(m, now)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_admission(m: *const c_void, now: i64, a: *mut CMaintAdmission) {
    let v = sched_view(m);
    // SAFETY: `v` and `a` are valid.
    unsafe { sift_rs_maint_admission(&v, now, a.cast()) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_admission_blocker(
    m: *const c_void,
    a: *const CMaintAdmission,
    i: c_int,
) -> u32 {
    let v = sched_view(m);
    // SAFETY: `v` and `a` are valid.
    unsafe { sift_rs_maint_admission_blocker(&v, a.cast(), i) }
}

/* ---- 3. Worker Lifecycle, Reaper & Heat ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_worker_starts_blocked(m: *mut c_void) -> bool {
    let p = fetch_shmem_ptrs(m);
    // SAFETY: `p[1]` is `&m->incompatible`.
    if unsafe { (*p[1].cast::<AtomicU32>()).load(Ordering::Relaxed) } == 0 {
        return false;
    }
    // SAFETY: `m` is valid.
    unsafe {
        sift_maint_begin(m);
        sift_rs_maint_worker_clear_starting(p[14].cast(), p[3].cast());
        sift_maint_end(m);
    }
    true
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_worker_free(m: *mut c_void, w: c_int) {
    let p = fetch_shmem_ptrs(m);
    // SAFETY: `p[14]` is `m->worker`, `p[3]` is `&m->active_workers`.
    unsafe { sift_rs_maint_worker_free(p[14].cast(), p[3].cast(), w) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_worker_started(
    m: *mut c_void,
    t: CMaintTicket,
    db: u32,
    pid: c_int,
    procno: c_int,
) -> bool {
    let p = fetch_shmem_ptrs(m);
    // SAFETY: acquires maint lock and updates worker table.
    unsafe {
        sift_maint_begin(m);
        let ok = sift_rs_maint_worker_started(
            p[14].cast(),
            p[3].cast(),
            (*p[1].cast::<AtomicU32>()).load(Ordering::Relaxed) != 0,
            (*p[4].cast::<AtomicU32>()).load(Ordering::Relaxed) as i32,
            crate::core_runtime::maint_reap::CWorkerTicket {
                worker: t.worker,
                generation: t.generation,
                pool: t.pool,
                session_launched: t.session_launched,
            },
            db,
            pid,
            procno,
        );
        sift_maint_end(m);
        ok
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_worker_has_earlier(
    m: *mut c_void,
    worker: c_int,
    db: u32,
) -> bool {
    if worker <= 0 || db == 0 {
        return false;
    }
    let p = fetch_shmem_ptrs(m);
    // SAFETY: acquires maint lock.
    unsafe {
        host_lock(m);
        let earlier = sift_rs_maint_worker_has_earlier(p[14].cast(), worker, db);
        host_unlock(m);
        earlier
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_worker_retire_throttled(
    m: *mut c_void,
    worker: c_int,
    pid: c_int,
) -> bool {
    if worker <= 0 {
        return false;
    }
    let p = fetch_shmem_ptrs(m);
    // SAFETY: acquires maint lock.
    unsafe {
        sift_maint_begin(m);
        let r = sift_rs_maint_worker_retire_throttled(p[14].cast(), p[3].cast(), worker, pid);
        sift_maint_end(m);
        r
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_worker_retire_excess(
    m: *mut c_void,
    worker: c_int,
    pid: c_int,
) -> bool {
    let p = fetch_shmem_ptrs(m);
    // SAFETY: acquires maint lock.
    unsafe {
        sift_maint_begin(m);
        let maxw = (*p[4].cast::<AtomicU32>()).load(Ordering::Relaxed) as i32;
        let r = sift_rs_maint_worker_retire_excess(p[14].cast(), p[3].cast(), worker, pid, maxw);
        sift_maint_end(m);
        r
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_worker_exit(m: *mut c_void, worker: c_int, pid: c_int) {
    let p = fetch_shmem_ptrs(m);
    // SAFETY: acquires maint lock and releases any claims held by `pid`.
    unsafe {
        sift_maint_begin(m);
        let ws = &*p[14].cast::<CMaintWorkerSlot>().add(worker as usize);
        if ws.state == 2 && ws.pid == pid {
            let mut at = (*p[8].cast::<u32>()) as i32 - 1;
            let slots = p[16].cast::<CMaintSlot>();
            let claimed = p[27].cast::<u16>();
            while at >= 0 {
                let idx = *claimed.add(at as usize) as usize;
                let s = slots.add(idx);
                if (*s).pid == pid {
                    sift_maint_unclaim(m, s);
                    sift_maint_requeue(m, s, 0);
                    *p[86].cast::<u64>() += 1;
                    sift_maint_tally_end(m, idx as i32, SIFT_MAINT_REAPED, 0);
                }
                at -= 1;
            }
            sift_maint_worker_free(m, worker);
        }
        sift_maint_end(m);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_worker_unconnected(
    m: *mut c_void,
    host: *const CMaintHost,
    t: CMaintTicket,
    db: u32,
    why: u32,
) {
    // SAFETY: `m` and `host` are valid.
    unsafe {
        if why == SIFT_UNCONNECTED_DB_GONE {
            sift_maint_db_purge(m, db);
        } else if why == SIFT_UNCONNECTED_FAILED {
            let now = (*host).now.map_or(0, |f| f());
            sift_maint_db_connect_failed(m, now, db);
        }
        let p = fetch_shmem_ptrs(m);
        sift_maint_begin(m);
        let ws = &*p[14].cast::<CMaintWorkerSlot>().add(t.worker as usize);
        if ws.state == 1 && ws.generation == t.generation {
            sift_maint_worker_free(m, i32::from(t.worker));
        }
        sift_maint_end(m);
        sift_maint_dispatch(
            m,
            host,
            SIFT_MAINT_MODE_DYNAMIC,
            if why == SIFT_UNCONNECTED_TERMINATED {
                db
            } else {
                0
            },
        );
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_request_seq(m: *mut c_void) -> u64 {
    let p = fetch_shmem_ptrs(m);
    // SAFETY: shared lock read of `m->req_seq`.
    unsafe {
        host_lock_shared(m);
        let seq = *p[12].cast::<u64>();
        host_unlock(m);
        seq
    }
}

unsafe fn finish_reap_wakes(m: *mut c_void, host: *const CMaintHost, n: c_int) {
    let mut wakes = [0i32; SIFT_MAINT_REL_HOLDS];
    // SAFETY: caller holds `sift_maint_begin(m)`.
    let nwake = if n > 0 {
        unsafe { sift_maint_rel_hold_wakes(m, 0, 0, wakes.as_mut_ptr()) }
    } else {
        0
    };
    // SAFETY: matches caller's `sift_maint_begin(m)`.
    unsafe { sift_maint_end(m) };
    // SAFETY: `host` is valid.
    if let Some(wake_fn) = unsafe { (*host).wake } {
        for &w in wakes.iter().take(nwake.max(0) as usize) {
            // SAFETY: wakes waiting procno.
            unsafe { wake_fn(w) };
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_release_pid(
    m: *mut c_void,
    host: *const CMaintHost,
    pid: c_int,
    failed: bool,
) -> c_int {
    // SAFETY: `host` is valid.
    let now = unsafe { (*host).now.map_or(0, |f| f()) };
    let p = fetch_shmem_ptrs(m);
    let mut n = 0 as c_int;
    // SAFETY: acquires maint lock and releases claims for `pid`.
    unsafe {
        sift_maint_begin(m);
        let nap = *p[6].cast::<u32>();
        let slots = p[16].cast::<CMaintSlot>();
        let claimed = p[27].cast::<u16>();
        let mut at = (*p[8].cast::<u32>()) as i32 - 1;
        while at >= 0 {
            let idx = *claimed.add(at as usize) as usize;
            let s = slots.add(idx);
            if (*s).pid == pid {
                sift_maint_unclaim(m, s);
                if failed {
                    (*s).failures += 1;
                    (*s).crashes += 1;
                    (*s).last_skip = SIFT_SKIP_ERROR as u8;
                }
                let nb = if failed {
                    now + sift_rs_maint_kind_backoff_us((*s).kind, (*s).failures, nap)
                } else {
                    0
                };
                sift_maint_requeue(m, s, nb);
                *p[86].cast::<u64>() += 1;
                sift_maint_tally_end(m, idx as i32, SIFT_MAINT_REAPED, 0);
                n += 1;
            }
            at -= 1;
        }
        finish_reap_wakes(m, host, n);
    }
    n
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_reap(m: *mut c_void, host: *const CMaintHost) -> c_int {
    let p = fetch_shmem_ptrs(m);
    // SAFETY: `m` and `host` are valid.
    if unsafe { sift_maint_idle(m) } && unsafe { *p[47].cast::<u32>() } == 0 {
        return 0;
    }
    // SAFETY: `host` is valid.
    let now = unsafe { (*host).now.map_or(0, |f| f()) };
    let cap = SIFT_MAINT_SLOTS + SIFT_MAINT_MAX_WORKERS + SIFT_MAINT_REL_HOLDS;
    let mut owners = vec![0i32; cap];
    let mut dead = Vec::new();
    let mut o = CReapOwners {
        gen_seen: 0,
        lapsed: false,
        _pad: [0; 3],
        worker_gen: [0; 256],
    };
    // SAFETY: acquires maint lock to snapshot owner PIDs.
    let nowners = unsafe {
        host_lock(m);
        let n = sift_rs_maint_collect_owner_pids(
            p[14].cast(),
            p[16].cast(),
            p[27].cast(),
            *p[8].cast::<u32>(),
            p[46].cast(),
            *p[47].cast::<u32>(),
            *p[11].cast::<u32>(),
            now,
            &mut o,
            owners.as_mut_ptr(),
            cap,
        );
        host_unlock(m);
        n
    };
    for &pid in owners.iter().take(nowners) {
        // SAFETY: `host->pid_alive` is valid.
        if !unsafe { (*host).pid_alive.is_some_and(|f| f(pid)) } {
            dead.push(pid);
        }
    }
    let mut n = 0 as c_int;
    if !dead.is_empty() || o.lapsed {
        // SAFETY: `p[8]` is `&m->nclaimed`.
        let cap_r = (unsafe { *p[8].cast::<u32>() }).max(1) as usize;
        let mut reaped = vec![
            CReapClaimOut {
                slot_idx: 0,
                backoff_us: 0
            };
            cap_r
        ];
        // SAFETY: acquires maint lock and reaps dead owners.
        unsafe {
            sift_maint_begin(m);
            let nreaped = sift_rs_maint_reap_dead(
                p[14].cast(),
                p[3].cast(),
                &mut (*p[13].cast::<crate::tbc_rest_ffi::maint_types::CMaintStats>()).lease_lapsed,
                p[46].cast(),
                p[47].cast(),
                p[16].cast(),
                p[27].cast(),
                *p[8].cast::<u32>(),
                *p[6].cast::<u32>(),
                now,
                dead.as_ptr(),
                dead.len(),
                &o,
                reaped.as_mut_ptr(),
                cap_r,
            );
            let slots = p[16].cast::<CMaintSlot>();
            for item in reaped.iter().take(nreaped) {
                let s = slots.add(item.slot_idx as usize);
                sift_maint_unclaim(m, s);
                sift_maint_requeue(m, s, now + item.backoff_us);
                *p[86].cast::<u64>() += 1;
                sift_maint_tally_end(m, item.slot_idx, SIFT_MAINT_REAPED, 0);
                n += 1;
            }
            finish_reap_wakes(m, host, n);
        }
    }
    n
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_reap_due(m: *mut c_void, host: *const CMaintHost, now: i64) {
    let p = fetch_shmem_ptrs(m);
    // SAFETY: `p[78]` is `&m->last_reap_us`.
    let lr = unsafe { &*p[78].cast::<AtomicU64>() };
    let last = lr.load(Ordering::Relaxed);
    if (last == 0 || now - (last as i64) >= SIFT_MAINT_YIELD_CHECK_US)
        && lr
            .compare_exchange(last, now as u64, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
    {
        // SAFETY: `m` and `host` are valid.
        let _ = unsafe { sift_maint_reap(m, host) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_heat_note(m: *mut c_void, rel: u32) {
    let p = fetch_shmem_ptrs(m);
    // SAFETY: `p[76]` is `m->heat`.
    unsafe { sift_rs_maint_heat_note(p[76].cast(), rel) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_heat(m: *mut c_void, rel: u32) -> u32 {
    let p = fetch_shmem_ptrs(m);
    // SAFETY: `p[76]` is `m->heat`.
    unsafe { sift_rs_maint_heat(p[76].cast(), rel) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_heat_decay_due(m: *mut c_void, now: i64) {
    let p = fetch_shmem_ptrs(m);
    // SAFETY: `p[76]` is `m->heat`, `p[77]` is `&m->heat_decayed_us`, `p[6]` is `&m->naptime_ms`.
    unsafe { sift_rs_maint_heat_decay_due(p[76].cast(), p[77].cast(), *p[6].cast::<u32>(), now) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_idle(m: *mut c_void) -> bool {
    let p = fetch_shmem_ptrs(m);
    // SAFETY: reads `nqueued`, `nclaimed`, `active_workers`, `rescan_needed`.
    unsafe {
        *p[7].cast::<u32>() == 0
            && *p[8].cast::<u32>() == 0
            && (*p[3].cast::<AtomicU32>()).load(Ordering::Relaxed) == 0
            && !*p[33].cast::<bool>()
    }
}

/* ---- 4. Tail Cursors & Clean-Relation Stamps ---- */

#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_tail_cursor(rel: u32) -> CTailCursor {
    let m = sift_maint_table();
    let mut cursor = CTailCursor::default();
    if m.is_null() {
        return cursor;
    }
    let p = fetch_shmem_ptrs(m);
    // SAFETY: `p[81]` is `m->tail`.
    unsafe {
        sift_maint_begin(m);
        sift_rs_maint_tail_get(p[81].cast::<CMaintTailSlot>(), my_db_id(), rel, &mut cursor);
        sift_maint_end(m);
    }
    cursor
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_tail_cursor_set(rel: u32, cursor: *const CTailCursor) {
    let m = sift_maint_table();
    if m.is_null() {
        return;
    }
    let p = fetch_shmem_ptrs(m);
    // SAFETY: `p[81]` is `m->tail`, `p[82]` is `&m->tail_next`.
    unsafe {
        sift_maint_begin(m);
        sift_rs_maint_tail_set(p[81].cast(), p[82].cast(), my_db_id(), rel, cursor);
        sift_maint_end(m);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_clean_get(
    db: u32,
    spc: u32,
    relnum: u32,
    out: *mut CMaintCleanStamp,
) -> bool {
    if relnum == 0 {
        return false;
    }
    let m = sift_maint_table();
    if m.is_null() {
        // SAFETY: `sift_rs_maint_clean_get` accepts null slots (uses backend fallback).
        return unsafe { sift_rs_maint_clean_get(ptr::null(), db, spc, relnum, out) };
    }
    let p = fetch_shmem_ptrs(m);
    // SAFETY: `p[83]` is `m->clean`.
    unsafe {
        sift_maint_begin(m);
        let found = sift_rs_maint_clean_get(p[83].cast(), db, spc, relnum, out);
        sift_maint_end(m);
        found
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_clean_set(stamp: *const CMaintCleanStamp) {
    // SAFETY: `stamp` is valid.
    if unsafe { (*stamp).relnum } == 0 {
        return;
    }
    let m = sift_maint_table();
    if m.is_null() {
        // SAFETY: null slots uses backend fallback.
        unsafe { sift_rs_maint_clean_set(ptr::null_mut(), ptr::null_mut(), stamp) };
        return;
    }
    let p = fetch_shmem_ptrs(m);
    // SAFETY: `p[83]` is `m->clean`, `p[84]` is `&m->clean_next`.
    unsafe {
        sift_maint_begin(m);
        sift_rs_maint_clean_set(p[83].cast(), p[84].cast(), stamp);
        sift_maint_end(m);
    }
}
