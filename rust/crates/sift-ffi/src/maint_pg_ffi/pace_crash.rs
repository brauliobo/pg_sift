//! Rust replacement for standby evaluation, horizon ring, F2 WAL/page pacing, and
//! crash tracker host bridge (formerly in `maint_pg_exec.c`).

use core::cell::RefCell;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use crate::core_runtime::maint_policy::{
    CCrashReapEvent, CStandbyHorizon, CStandbyResult, CWalSenderSample, sift_f2_pace_deadline_us,
    sift_horizon_ring_record, sift_rs_crash_begin, sift_rs_crash_count_delete, sift_rs_crash_end,
    sift_rs_crash_reap_leftovers, sift_rs_crash_walk_rel, sift_rs_f2_pace_units,
    sift_rs_f2_step_budget, sift_rs_horizon_ring_lagged, sift_rs_horizon_wraparound_urgent,
    sift_rs_standby_evaluate, sift_rs_wal_reserve,
};
use crate::r3_ajsp_ffi::maint_orch_ext::sift_maint_async_enabled;
use crate::r3_core_ffi::worker::{sift_worker_paced, sift_worker_tier};
use crate::tbc_rest_ffi::maint_sched::sift_maint_enqueue;
use crate::tbc_rest_ffi::maint_types::{
    CMaintClaim, CMaintHost, CMaintReq, SIFT_MAINT_TIER_DEFAULT, SIFT_MK_QUARANTINE_MARK,
    SIFT_SLOT_FREE, SIFT_TIER_P2,
};

use super::pacer::{
    sift_pacer_get_worker_state, sift_pacer_pause_ms, sift_pacer_queue_relation,
    sift_pacer_rel_wal_bucket, sift_pacer_reset_options, sift_pacer_set_worker_state,
    sift_pacer_wal_bucket, sift_pacer_wal_rate_kbps,
};
use super::runtime::{sift_maint_step_active, sift_maint_table, sift_maint_waiting_pace};
use super::sched::{sift_maint_begin, sift_maint_end};
use super::step_drain::{sift_maint_step_cap_yield, sift_maint_step_lock_waiter};
use super::{
    B_BG_WORKER, SIFT_MAINT_MAX_WORKERS, SIFT_MAINT_SLOTS, SiftPmLeafArgs, fetch_shmem_ptrs,
    leaf_op, leaf_q, my_proc_pid, now_ts, pg_call, sift_part_lock_held, wal_bytes_now,
};

/// Mirror of `SiftParPace` (`src/core/maint/pace.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CParPace {
    pub paced: bool,
    pub wal_only: bool,
    pub _pad: [u8; 2],
    pub tier: c_int,
    pub delay: c_int,
    pub wal_rate: c_int,
    pub bucket_rel: u32,
    pub queue_rel: u32,
}

struct PaceState {
    local_ring: CStandbyHorizon,
    ring: *mut CStandbyHorizon,
    wal_base: u64,
    charged: u64,
    wal_due: u64,
    owed: u32,
    wal_started: bool,
    par_paced: bool,
    fg_wal_only: bool,
    par_wal_only: bool,
    par_tier: c_int,
    explicit_wal_rate: c_int,
    explicit_bucket_rel: u32,
    exit_hooked: bool,
}

thread_local! {
    static PACE: RefCell<PaceState> = const {
        RefCell::new(PaceState {
            local_ring: CStandbyHorizon {
                version: core::sync::atomic::AtomicU32::new(0),
                head: core::sync::atomic::AtomicU32::new(0),
                slot: [const {
                    crate::core_runtime::maint_policy::CHorizonSample {
                        ts: core::sync::atomic::AtomicI64::new(0),
                        horizon: core::sync::atomic::AtomicU64::new(0),
                    }
                }; 8],
            },
            ring: ptr::null_mut(),
            wal_base: 0,
            charged: 0,
            wal_due: 0,
            owed: 0,
            wal_started: false,
            par_paced: false,
            fg_wal_only: false,
            par_wal_only: false,
            par_tier: 0,
            explicit_wal_rate: 0,
            explicit_bucket_rel: 0,
            exit_hooked: false,
        })
    };
}

/* ---- 1. Standby Sender Evaluation ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_standby_sender_active(w: *const c_void) -> bool {
    leaf_q(4, w, ptr::null(), 14) != 0
}

fn standby_eval(sync_only: bool, need_insert: bool) -> CStandbyResult {
    let mut res = CStandbyResult {
        found: false,
        blocks_tail: false,
        max_lag_bytes: 0,
        replay_floor_lsn: u64::MAX,
    };
    let mut ti = [0u64; 6];
    let _ = leaf_q(3, ptr::null(), ti.as_mut_ptr().cast(), 14);
    if ti[1] != 0 {
        return res;
    }
    let n = leaf_q(1, ptr::null(), ptr::null(), 12) as i64 as i32;
    if n <= 0 || (sync_only && leaf_q(1, ptr::null(), ptr::null(), 13) == 0) {
        return res;
    }
    let insert = if need_insert {
        leaf_q(2, ptr::null(), ptr::null(), 13)
    } else {
        0
    };
    let mut buf = Vec::with_capacity(n as usize);
    for i in 0..n {
        let mut s = CWalSenderSample {
            pid: 0,
            is_physical: false,
            is_catchup_or_streaming: false,
            sync_priority: 0,
            apply_lsn: 0,
            write_lsn: 0,
            flush_lsn: 0,
        };
        let _ = leaf_q(3, i as usize as *const c_void, (&raw mut s).cast(), 10);
        buf.push(s);
    }
    let conflicts = leaf_q(2, ptr::null(), ptr::null(), 4) != 0;
    // SAFETY: `buf` and `res` are valid.
    unsafe {
        sift_rs_standby_evaluate(
            insert,
            buf.as_ptr(),
            n as u32,
            sync_only,
            conflicts,
            &mut res,
        )
    };
    res
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_standby_info(
    lag_bytes: *mut u64,
    replay_floor: *mut u64,
) -> bool {
    let r = standby_eval(false, !lag_bytes.is_null());
    if !lag_bytes.is_null() {
        // SAFETY: `lag_bytes` is writable.
        unsafe { *lag_bytes = r.max_lag_bytes };
    }
    if !replay_floor.is_null() {
        // SAFETY: `replay_floor` is writable.
        unsafe { *replay_floor = r.replay_floor_lsn };
    }
    r.found
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_sync_standby_lag(lag_bytes: *mut u64) -> bool {
    let r = standby_eval(true, !lag_bytes.is_null());
    if !lag_bytes.is_null() {
        // SAFETY: `lag_bytes` is writable.
        unsafe { *lag_bytes = r.max_lag_bytes };
    }
    r.found
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_standby_blocks_tail() -> bool {
    standby_eval(false, true).blocks_tail
}

/* ---- 2. Standby Horizon Ring & F2 WAL/Page Pacing ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_standby_horizon_attach(shared: *mut CStandbyHorizon) {
    PACE.with(|p| p.borrow_mut().ring = shared);
}

fn with_ring<R>(f: impl FnOnce(*mut CStandbyHorizon) -> R) -> R {
    let has_shared = PACE.with(|p| !p.borrow().ring.is_null());
    if !has_shared {
        let _ = sift_maint_table();
    }
    PACE.with(|p| {
        let mut st = p.borrow_mut();
        let ptr = if !st.ring.is_null() {
            st.ring
        } else {
            &raw mut st.local_ring
        };
        f(ptr)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_standby_safe_horizon(index: *mut c_void, urgent_freeze: bool) -> u64 {
    let mut raw = 0u64;
    let mut urgent_wrap = false;
    pg_call(|| {
        let mut ha = SiftPmLeafArgs::default();
        ha.i[0] = 3;
        ha.p[0] = index;
        leaf_op(3, &mut ha)?;
        raw = ha.u[0];
        let mut wa = SiftPmLeafArgs::default();
        wa.i[0] = 6;
        wa.p[0] = index;
        leaf_op(3, &mut wa)?;
        if wa.u[0] != 0 {
            urgent_wrap =
                sift_rs_horizon_wraparound_urgent(wa.u[1] as u32, wa.u[2] as u32, wa.i[1] as i32);
        }
        Ok(())
    });
    let now = now_ts();
    let lagged = with_ring(|r| {
        // SAFETY: `r` is valid.
        let _ = unsafe { sift_horizon_ring_record(r, now, raw) };
        if leaf_q(1, ptr::null(), ptr::null(), 14) == 0
            || leaf_q(2, ptr::null(), ptr::null(), 4) == 0
            || urgent_freeze
            || !unsafe { sift_maint_standby_info(ptr::null_mut(), ptr::null_mut()) }
            || urgent_wrap
        {
            raw
        } else {
            // SAFETY: `r` is valid.
            unsafe { sift_rs_horizon_ring_lagged(r, now, raw) }
        }
    });
    lagged
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_standby_horizon_streaming() -> bool {
    leaf_q(1, ptr::null(), ptr::null(), 14) != 0
        && leaf_q(2, ptr::null(), ptr::null(), 4) != 0
        && unsafe { sift_maint_standby_info(ptr::null_mut(), ptr::null_mut()) }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_standby_horizon_watchable() -> bool {
    leaf_q(1, ptr::null(), ptr::null(), 14) != 0
        && leaf_q(2, ptr::null(), ptr::null(), 4) != 0
        && (leaf_q(1, ptr::null(), ptr::null(), 12) as i64) > 0
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_standby_horizon_heartbeat() {
    if !sift_standby_horizon_streaming() {
        return;
    }
    let mut fxid = 0u64;
    pg_call(|| {
        let mut a = SiftPmLeafArgs::default();
        a.i[0] = 4;
        leaf_op(3, &mut a)?;
        fxid = a.u[0];
        Ok(())
    });
    with_ring(|r| {
        // SAFETY: `r` is valid.
        let _ = unsafe { sift_horizon_ring_record(r, now_ts(), fxid) };
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_f2_step_budget() -> u64 {
    // SAFETY: null out pointer is allowed.
    sift_rs_f2_step_budget(unsafe { sift_maint_sync_standby_lag(ptr::null_mut()) })
}

fn pace_active() -> bool {
    sift_worker_paced()
        || leaf_q(1, ptr::null(), ptr::null(), 9) != 0
        || PACE.with(|p| {
            let s = p.borrow();
            s.par_paced || s.fg_wal_only
        })
}

fn pace_wal_only() -> bool {
    PACE.with(|p| {
        let s = p.borrow();
        s.fg_wal_only || s.par_wal_only
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_f2_pace_active() -> bool {
    pace_active()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pace_capture(out: *mut CParPace) -> bool {
    // SAFETY: `out` is writable.
    unsafe { *out = CParPace::default() };
    if !pace_active() {
        return false;
    }
    // SAFETY: `out` is writable.
    let o = unsafe { &mut *out };
    o.paced = true;
    if pace_wal_only() {
        o.wal_only = true;
        o.tier = SIFT_TIER_P2 as c_int;
        o.delay = -1;
        PACE.with(|p| {
            let s = p.borrow();
            o.wal_rate = s.explicit_wal_rate;
            o.bucket_rel = s.explicit_bucket_rel;
        });
    } else {
        o.tier = if sift_worker_paced() {
            sift_worker_tier() as c_int
        } else {
            PACE.with(|p| {
                let s = p.borrow();
                if s.par_paced {
                    s.par_tier
                } else {
                    SIFT_TIER_P2 as c_int
                }
            })
        };
        // SAFETY: out pointers are writable.
        unsafe {
            sift_pacer_get_worker_state(
                &mut o.delay,
                &mut o.wal_rate,
                &mut o.bucket_rel,
                &mut o.queue_rel,
            );
        }
    }
    true
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_maint_helper_exit_cb() {
    if PACE.with(|p| p.borrow().par_paced) {
        sift_f2_pace_reset();
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pace_attach_parallel(p: *const CParPace) {
    // SAFETY: `p` is checked for null.
    if p.is_null() || !unsafe { (*p).paced } {
        return;
    }
    // SAFETY: `p` is non-null.
    let pp = unsafe { &*p };
    let need_hook = PACE.with(|st| !st.borrow().exit_hooked);
    if need_hook {
        pg_call(|| {
            let mut a = SiftPmLeafArgs::default();
            a.i[0] = 8;
            a.i[1] = 0;
            a.u[0] = 2;
            leaf_op(3, &mut a)
        });
        PACE.with(|st| st.borrow_mut().exit_hooked = true);
    }
    PACE.with(|st| {
        let mut s = st.borrow_mut();
        s.par_paced = true;
        s.par_wal_only = pp.wal_only;
        s.par_tier = pp.tier;
        if pp.wal_only {
            s.explicit_wal_rate = pp.wal_rate;
            s.explicit_bucket_rel = pp.bucket_rel;
        }
    });
    if !pp.wal_only {
        sift_pacer_set_worker_state(pp.delay, pp.wal_rate, pp.bucket_rel, pp.queue_rel);
    }
    sift_f2_pace_reset();
    sift_f2_pace_begin();
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_f2_pace_detach_parallel() {
    let (was_par, was_wo) = PACE.with(|p| {
        let s = p.borrow();
        (s.par_paced, s.par_wal_only)
    });
    if !was_par {
        return;
    }
    sift_f2_pace_pay();
    if !was_wo {
        sift_pacer_reset_options();
        sift_pacer_queue_relation(0);
    }
    PACE.with(|p| {
        let mut s = p.borrow_mut();
        s.par_paced = false;
        s.par_wal_only = false;
        s.par_tier = SIFT_TIER_P2 as c_int;
        s.explicit_wal_rate = 0;
        s.explicit_bucket_rel = 0;
    });
    sift_f2_pace_reset();
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_f2_pace_advance_wal(bytes: u64) {
    PACE.with(|p| {
        let mut s = p.borrow_mut();
        if s.wal_started {
            s.wal_base = s.wal_base.wrapping_add(bytes);
        }
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_f2_pace_fg_enter(wal_rate_kbps: c_int, bucket_rel: u32) -> bool {
    if wal_rate_kbps <= 0 || pace_active() {
        return false;
    }
    PACE.with(|p| {
        let mut s = p.borrow_mut();
        s.fg_wal_only = true;
        s.explicit_wal_rate = wal_rate_kbps;
        s.explicit_bucket_rel = bucket_rel;
    });
    sift_f2_pace_reset();
    sift_f2_pace_begin();
    true
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_f2_pace_fg_leave() {
    if !PACE.with(|p| p.borrow().fg_wal_only) {
        return;
    }
    sift_f2_pace_reset();
    PACE.with(|p| {
        let mut s = p.borrow_mut();
        s.fg_wal_only = false;
        s.explicit_wal_rate = 0;
        s.explicit_bucket_rel = 0;
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_f2_pace_begin() {
    if !pace_active() {
        return;
    }
    PACE.with(|p| {
        let mut s = p.borrow_mut();
        if !s.wal_started {
            s.wal_started = true;
            s.wal_base = wal_bytes_now();
        }
    });
}

fn wal_debit(now_us: u64) {
    let cur = wal_bytes_now();
    let (bytes, wo, brel, erate) = PACE.with(|p| {
        let mut s = p.borrow_mut();
        let b = cur.saturating_sub(s.wal_base);
        s.wal_base = cur;
        (
            b,
            s.fg_wal_only || s.par_wal_only,
            s.explicit_bucket_rel,
            s.explicit_wal_rate,
        )
    });
    if bytes == 0 {
        return;
    }
    let m = sift_maint_table();
    if m.is_null() {
        return;
    }
    // SAFETY: `m` is valid.
    let bucket = if wo {
        unsafe { sift_pacer_rel_wal_bucket(m, brel) }
    } else {
        unsafe { sift_pacer_wal_bucket(m) }
    };
    let kbps = if wo {
        erate
    } else {
        sift_pacer_wal_rate_kbps()
    };
    // SAFETY: `bucket` points to an atomic `u64`.
    let due = unsafe { sift_rs_wal_reserve(bucket.cast(), now_us, bytes, kbps) };
    PACE.with(|p| {
        let mut s = p.borrow_mut();
        s.wal_due = s.wal_due.max(due);
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_f2_pace_reset() {
    if PACE.with(|p| p.borrow().wal_started) && pace_active() {
        wal_debit(leaf_q(3, ptr::null(), ptr::null(), 3));
    }
    PACE.with(|p| {
        let mut s = p.borrow_mut();
        s.charged = 0;
        s.owed = 0;
        s.wal_due = 0;
        s.wal_started = false;
        s.wal_base = 0;
    });
}

fn pace_should_yield() -> bool {
    let in_par = leaf_q(1, ptr::null(), ptr::null(), 7) != 0;
    let par_p = PACE.with(|p| p.borrow().par_paced);
    sift_maint_step_lock_waiter()
        || (!in_par && sift_maint_step_cap_yield())
        || (!sift_maint_async_enabled() && (sift_worker_paced() || par_p))
}

fn reload_pending() -> Result<(), sift_host::SiftError> {
    let reload = leaf_q(1, ptr::null(), ptr::null(), 17) != 0;
    let in_par = leaf_q(1, ptr::null(), ptr::null(), 7) != 0;
    let btype = leaf_q(1, ptr::null(), ptr::null(), 4) as i64;
    let is_av = leaf_q(1, ptr::null(), ptr::null(), 9) != 0;
    if reload && !in_par && (btype == B_BG_WORKER || is_av) {
        let mut a = SiftPmLeafArgs::default();
        a.i[0] = 8;
        a.u[0] = 0;
        a.u[1] = 1;
        leaf_op(3, &mut a)?;
    }
    Ok(())
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_f2_pace_pay() {
    if !pace_active() {
        return;
    }
    sift_f2_pace_begin();
    let now_us = leaf_q(3, ptr::null(), ptr::null(), 3);
    wal_debit(now_us);
    // SAFETY: pure check.
    if unsafe { sift_part_lock_held() } {
        return;
    }
    pg_call(|| {
        reload_pending()?;
        let (units, mut due, wo, par_p, par_t) = PACE.with(|p| {
            let mut s = p.borrow_mut();
            let u = s.owed;
            let d = s.wal_due;
            s.owed = 0;
            s.wal_due = 0;
            (
                u,
                d,
                s.fg_wal_only || s.par_wal_only,
                s.par_paced,
                s.par_tier,
            )
        });
        if pace_should_yield() {
            return Ok(());
        }
        let mut delay_ms = 0 as c_int;
        if units > 0 && !wo {
            let tier = if sift_worker_paced() {
                sift_worker_tier() as u32
            } else if par_p {
                par_t as u32
            } else {
                SIFT_TIER_P2
            };
            delay_ms = sift_pacer_pause_ms(tier, 0);
            if delay_ms > 0 {
                for _ in 0..units {
                    let mut ta = SiftPmLeafArgs::default();
                    ta.i[0] = 5;
                    ta.u[0] = 2;
                    leaf_op(2, &mut ta)?;
                }
            }
        }
        due = sift_f2_pace_deadline_us(now_us, due, units, delay_ms);
        let mut wait = (due as i64) - (now_us as i64);
        if wait <= 0 {
            return Ok(());
        }
        sift_maint_waiting_pace(true);
        let res = (|| -> Result<(), sift_host::SiftError> {
            loop {
                let slice = if sift_maint_step_active() { 100 } else { 1000 };
                let mut wa = SiftPmLeafArgs::default();
                wa.i[0] = 8;
                wa.i[1] = ((wait + 999) / 1000).min(slice);
                wa.u[0] = 1;
                leaf_op(3, &mut wa)?;
                reload_pending()?;
                if pace_should_yield() {
                    break;
                }
                wait = (due as i64) - (leaf_q(3, ptr::null(), ptr::null(), 3) as i64);
                if wait <= 0 {
                    break;
                }
            }
            Ok(())
        })();
        sift_maint_waiting_pace(false);
        res
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_f2_pace_pages(npages: u64) {
    if !pace_active() {
        return;
    }
    PACE.with(|p| {
        let mut s = p.borrow_mut();
        // SAFETY: `&mut s.charged` is valid.
        s.owed += unsafe { sift_rs_f2_pace_units(&mut s.charged, npages) };
    });
    sift_f2_pace_pay();
}

/* ---- 3. Crash Tracker Host Bridge ---- */

fn crash_raise(rc: i32, err: &[c_char]) -> Result<(), sift_host::SiftError> {
    let mut a = SiftPmLeafArgs::default();
    a.i[0] = 9;
    a.i[1] = i64::from(rc != 2 && rc != -2);
    a.p[0] = err.as_ptr().cast_mut().cast();
    leaf_op(3, &mut a)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_crash_begin(worker: c_int, claim: *const CMaintClaim) {
    pg_call(|| {
        let mut err = [0 as c_char; 512];
        let dd = leaf_q(1, ptr::null(), ptr::null(), 16) as usize as *const c_char;
        // SAFETY: `claim`, `dd`, `err` are valid.
        let rc = unsafe {
            let c = &*claim;
            sift_rs_crash_begin(
                dd,
                worker,
                c.db,
                c.rel,
                c.kind as u8,
                my_proc_pid(),
                err.as_mut_ptr(),
                err.len(),
            )
        };
        if rc != 0 {
            return crash_raise(rc, &err);
        }
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_crash_end(worker: c_int) {
    pg_call(|| {
        let mut err = [0 as c_char; 512];
        let dd = leaf_q(1, ptr::null(), ptr::null(), 16) as usize as *const c_char;
        // SAFETY: `dd` and `err` are valid.
        let rc = unsafe { sift_rs_crash_end(dd, worker, err.as_mut_ptr(), err.len()) };
        if rc != 0 {
            return crash_raise(rc, &err);
        }
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_crash_count_delete(db: u32, rel: u32, kind: u8) {
    pg_call(|| {
        let mut err = [0 as c_char; 512];
        let dd = leaf_q(1, ptr::null(), ptr::null(), 16) as usize as *const c_char;
        // SAFETY: `dd` and `err` are valid.
        let rc =
            unsafe { sift_rs_crash_count_delete(dd, db, rel, kind, err.as_mut_ptr(), err.len()) };
        if rc != 0 {
            return crash_raise(rc, &err);
        }
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_crash_reap_leftovers(m: *mut c_void, host: *const CMaintHost) {
    if leaf_q(1, ptr::null(), ptr::null(), 6) == 0 {
        return;
    }
    pg_call(|| {
        let ptrs = fetch_shmem_ptrs(m);
        // SAFETY: `ptrs[6]` is `&m->naptime_ms`.
        let naptime_ms = unsafe { *ptrs[6].cast::<u32>() };
        let mut evs = [CCrashReapEvent {
            db: 0,
            rel: 0,
            kind: 0,
            escalate: false,
            crashes: 0,
            backoff_us: 0,
        }; SIFT_MAINT_MAX_WORKERS];
        let mut n = 0u32;
        let mut err = [0 as c_char; 512];
        let now = now_ts();
        let dd = leaf_q(1, ptr::null(), ptr::null(), 16) as usize as *const c_char;
        // SAFETY: `dd`, `evs`, `err` are valid.
        let rc = unsafe {
            sift_rs_crash_reap_leftovers(
                dd,
                my_proc_pid(),
                naptime_ms,
                evs.as_mut_ptr(),
                SIFT_MAINT_MAX_WORKERS as u32,
                &mut n,
                err.as_mut_ptr(),
                err.len(),
            )
        };
        if rc != 0 {
            return crash_raise(rc, &err);
        }
        for ev in evs.iter().take(n as usize) {
            if ev.escalate {
                let qreq = CMaintReq {
                    db: ev.db,
                    rel: ev.rel,
                    kind: SIFT_MK_QUARANTINE_MARK,
                    tier: SIFT_MAINT_TIER_DEFAULT,
                    ..CMaintReq::default()
                };
                // SAFETY: `m` and `host` are valid.
                let _ = unsafe { sift_maint_enqueue(m, host, &qreq) };
                let mut la = SiftPmLeafArgs::default();
                la.i[0] = 9;
                la.i[1] = 2;
                la.u[1] = u64::from(ev.db);
                la.u[2] = u64::from(ev.rel);
                la.u[3] = u64::from(ev.kind);
                la.u[4] = u64::from(ev.crashes);
                leaf_op(3, &mut la)?;
            } else {
                let req = CMaintReq {
                    db: ev.db,
                    rel: ev.rel,
                    kind: u32::from(ev.kind),
                    tier: SIFT_MAINT_TIER_DEFAULT,
                    not_before: now + ev.backoff_us,
                    ..CMaintReq::default()
                };
                // SAFETY: `m` and `host` are valid.
                let _ = unsafe { sift_maint_enqueue(m, host, &req) };
                // SAFETY: updates slot failure/crash counts under maint lock.
                unsafe {
                    sift_maint_begin(m);
                    let slots = ptrs[16].cast::<crate::core_runtime::maint_sched::CMaintSlot>();
                    for i in 0..SIFT_MAINT_SLOTS {
                        let s = &mut *slots.add(i);
                        if s.state != SIFT_SLOT_FREE
                            && s.db == ev.db
                            && s.rel == ev.rel
                            && s.kind == ev.kind
                        {
                            s.failures = ev.crashes;
                            s.crashes = ev.crashes;
                            break;
                        }
                    }
                    sift_maint_end(m);
                }
                let mut la = SiftPmLeafArgs::default();
                la.i[0] = 9;
                la.i[1] = 3;
                la.i[2] = ev.backoff_us / 1000;
                la.u[1] = u64::from(ev.db);
                la.u[2] = u64::from(ev.rel);
                la.u[3] = u64::from(ev.kind);
                la.u[4] = u64::from(ev.crashes);
                leaf_op(3, &mut la)?;
            }
        }
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_crash_quarantine_reason(
    db: u32,
    rel: u32,
    buf: *mut c_char,
    sz: usize,
) -> bool {
    let mut found = false;
    pg_call(|| {
        let mut err = [0 as c_char; 512];
        let dd = leaf_q(1, ptr::null(), ptr::null(), 16) as usize as *const c_char;
        // SAFETY: `dd`, `buf`, `err` are valid.
        let rc = unsafe {
            sift_rs_crash_walk_rel(dd, db, rel, false, buf, sz, err.as_mut_ptr(), err.len())
        };
        if rc < 0 {
            return crash_raise(rc, &err);
        }
        found = rc == 1;
        Ok(())
    });
    found
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_crash_clear_count(db: u32, rel: u32) {
    pg_call(|| {
        let mut err = [0 as c_char; 512];
        let dd = leaf_q(1, ptr::null(), ptr::null(), 16) as usize as *const c_char;
        // SAFETY: `dd` and `err` are valid.
        let rc = unsafe {
            sift_rs_crash_walk_rel(
                dd,
                db,
                rel,
                true,
                ptr::null_mut(),
                0,
                err.as_mut_ptr(),
                err.len(),
            )
        };
        if rc < 0 {
            return crash_raise(rc, &err);
        }
        Ok(())
    });
}
