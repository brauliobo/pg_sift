use super::pacer::{
    sift_pacer_get_worker_state, sift_pacer_pause_ms, sift_pacer_queue_relation,
    sift_pacer_rel_wal_bucket, sift_pacer_reset_options, sift_pacer_set_worker_state,
    sift_pacer_wal_bucket, sift_pacer_wal_rate_kbps,
};
use super::runtime::{sift_maint_step_active, sift_maint_table, sift_maint_waiting_pace};
use super::sched::{sift_maint_begin, sift_maint_end};
use super::step_drain::{sift_maint_step_cap_yield, sift_maint_step_lock_waiter};
use super::{
    B_BG_WORKER, SIFT_MAINT_MAX_WORKERS, SIFT_MAINT_SLOTS, fetch_shmem_ptrs, maintenance_reads,
    my_proc_pid, now_ts, pg_call, sift_part_lock_held, wal_bytes_now,
};
use crate::crt::worker::{sift_worker_paced, sift_worker_tier};
use crate::maint::pg;
use crate::maint::pg::Request;
use crate::runtime::maint::policy::{
    CCrashReapEvent, CStandbyHorizon, CStandbyResult, CWalSenderSample, sift_f2_pace_deadline_us,
    sift_horizon_ring_record, sift_rs_crash_begin, sift_rs_crash_count_delete, sift_rs_crash_end,
    sift_rs_crash_reap_leftovers, sift_rs_crash_walk_rel, sift_rs_f2_pace_units,
    sift_rs_f2_step_budget, sift_rs_horizon_ring_lagged, sift_rs_horizon_wraparound_urgent,
    sift_rs_standby_evaluate, sift_rs_wal_reserve,
};
use crate::shm::maint::sched::sift_maint_enqueue;
use crate::shm::maint::types::{
    CMaintClaim, CMaintHost, CMaintReq, SIFT_MAINT_TIER_DEFAULT, SIFT_MK_QUARANTINE_MARK,
    SIFT_SLOT_FREE, SIFT_TIER_P2,
};
use core::cell::RefCell;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic;
use sift_pg_agg_plan_cold::plan::maint::orch_ext::sift_maint_async_enabled;
use sift_pg_base::guard;
/// Mirror of `SiftParPace` (`src/core/ffi.h`).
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
sift_pg_base::pg_backend_local! {
    static PACE: RefCell<PaceState> = const {
        RefCell::new(PaceState {
            local_ring: CStandbyHorizon {
                version: atomic::AtomicU32::new(0),
                head: atomic::AtomicU32::new(0),
                slot: [const {
                    crate::runtime::maint::policy::CHorizonSample {
                        ts: atomic::AtomicI64::new(0),
                        horizon: atomic::AtomicU64::new(0),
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
pub unsafe extern "C" fn sift_standby_sender_active(w: *const c_void) -> bool {
    (unsafe { maintenance_reads::pid(w) }) != 0
}
fn standby_eval(sync_only: bool, need_insert: bool) -> CStandbyResult {
    let mut res = CStandbyResult {
        found: false,
        blocks_tail: false,
        max_lag_bytes: 0,
        replay_floor_lsn: u64::MAX,
    };
    let mut ti = [0u64; 6];
    let _ = unsafe { maintenance_reads::strstr(ptr::null(), ti.as_mut_ptr().cast()) };
    if ti[1] != 0 {
        return res;
    }
    let n = maintenance_reads::max_wal_senders() as i64 as i32;
    if n <= 0 || (sync_only && maintenance_reads::sync_rep_requested() == 0) {
        return res;
    }
    let insert = if need_insert {
        maintenance_reads::get_xlog_insert_rec_ptr()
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
        let _ = unsafe { maintenance_reads::spin_lock_acquire(i, (&raw mut s).cast()) };
        buf.push(s);
    }
    let conflicts = maintenance_reads::standby_conflicts() != 0;
    sift_rs_standby_evaluate(insert, &buf[..n as usize], sync_only, conflicts, &mut res);
    res
}
pub unsafe fn sift_maint_standby_info(lag_bytes: *mut u64, replay_floor: *mut u64) -> bool {
    let r = standby_eval(false, !lag_bytes.is_null());
    unsafe {
        guard::write_opt(lag_bytes, r.max_lag_bytes);
        guard::write_opt(replay_floor, r.replay_floor_lsn);
    }
    r.found
}
pub unsafe fn sift_maint_sync_standby_lag(lag_bytes: *mut u64) -> bool {
    let r = standby_eval(true, !lag_bytes.is_null());
    unsafe { guard::write_opt(lag_bytes, r.max_lag_bytes) };
    r.found
}
pub extern "C" fn sift_maint_standby_blocks_tail() -> bool {
    standby_eval(false, true).blocks_tail
}
/* ---- 2. Standby Horizon Ring & F2 WAL/Page Pacing ---- */
pub unsafe fn sift_standby_horizon_attach(shared: *mut CStandbyHorizon) {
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
pub unsafe extern "C" fn sift_standby_safe_horizon(
    index: *mut sift_abi::HostRel,
    urgent_freeze: bool,
) -> u64 {
    let mut raw = 0u64;
    let mut urgent_wrap = false;
    pg_call(|| {
        // SAFETY: `index` is a valid open `Relation`; runs inside `PG_TRY`.
        raw = unsafe {
            sift_pg_base::pg::pg_try_call(|| crate::crt::host::runtime::sift_horizon(index).value)
        }?;
        let mut wa = pg::RelationGetRelid {
            arg0: (index).cast(),
            ..Default::default()
        };
        wa.execute()?;
        if wa.value0 != 0 {
            urgent_wrap = sift_rs_horizon_wraparound_urgent(
                wa.value1 as u32,
                wa.value2 as u32,
                wa.number1 as i32,
            );
        }
        Ok(())
    });
    let now = now_ts();
    let lagged = with_ring(|r| {
        let _ = unsafe { sift_horizon_ring_record(r, now, raw) };
        if maintenance_reads::xlog_standby_info_active() == 0
            || maintenance_reads::standby_conflicts() == 0
            || urgent_freeze
            || !unsafe { sift_maint_standby_info(ptr::null_mut(), ptr::null_mut()) }
            || urgent_wrap
        {
            raw
        } else {
            unsafe { sift_rs_horizon_ring_lagged(r, now, raw) }
        }
    });
    lagged
}
pub fn sift_standby_horizon_streaming() -> bool {
    maintenance_reads::xlog_standby_info_active() != 0
        && maintenance_reads::standby_conflicts() != 0
        && unsafe { sift_maint_standby_info(ptr::null_mut(), ptr::null_mut()) }
}
pub fn sift_standby_horizon_watchable() -> bool {
    maintenance_reads::xlog_standby_info_active() != 0
        && maintenance_reads::standby_conflicts() != 0
        && (maintenance_reads::max_wal_senders() as i64) > 0
}
pub fn sift_standby_horizon_heartbeat() {
    if !sift_standby_horizon_streaming() {
        return;
    }
    let mut fxid = 0u64;
    pg_call(|| {
        let mut a = pg::U64FromFullTransactionId::default();
        a.execute()?;
        fxid = a.value0;
        Ok(())
    });
    with_ring(|r| {
        let _ = unsafe { sift_horizon_ring_record(r, now_ts(), fxid) };
    });
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_f2_step_budget() -> u64 {
    sift_rs_f2_step_budget(unsafe { sift_maint_sync_standby_lag(ptr::null_mut()) })
}
pub fn sift_f2_pace_active() -> bool {
    sift_worker_paced()
        || maintenance_reads::am_auto_vacuum_worker_process() != 0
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
pub unsafe fn sift_f2_pace_capture(out: *mut CParPace) -> bool {
    unsafe {
        *out = CParPace::default();
        if !sift_f2_pace_active() {
            return false;
        }
        let o = &mut *out;
        o.paced = true;
        if pace_wal_only() {
            o.wal_only = true;
            o.tier = SIFT_TIER_P2 as i32;
            o.delay = -1;
            PACE.with(|p| {
                let s = p.borrow();
                o.wal_rate = s.explicit_wal_rate;
                o.bucket_rel = s.explicit_bucket_rel;
            });
        } else {
            o.tier = if sift_worker_paced() {
                sift_worker_tier()
            } else {
                PACE.with(|p| {
                    let s = p.borrow();
                    if s.par_paced {
                        s.par_tier
                    } else {
                        SIFT_TIER_P2 as i32
                    }
                })
            };
            sift_pacer_get_worker_state(
                &mut o.delay,
                &mut o.wal_rate,
                &mut o.bucket_rel,
                &mut o.queue_rel,
            );
        }
        true
    }
}
pub extern "C" fn sift_rs_maint_helper_exit_cb() {
    if PACE.with(|p| p.borrow().par_paced) {
        sift_f2_pace_reset();
    }
}
pub unsafe fn sift_f2_pace_attach_parallel(p: *const CParPace) {
    if p.is_null() || !unsafe { (*p).paced } {
        return;
    }
    let pp = unsafe { &*p };
    let need_hook = PACE.with(|st| !st.borrow().exit_hooked);
    if need_hook {
        pg_call(|| {
            let mut a = pg::ShmRegisterBeforeExit { number1: 0 };
            a.execute()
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
pub fn sift_f2_pace_detach_parallel() {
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
        s.par_tier = SIFT_TIER_P2 as i32;
        s.explicit_wal_rate = 0;
        s.explicit_bucket_rel = 0;
    });
    sift_f2_pace_reset();
}
pub fn sift_f2_pace_advance_wal(bytes: u64) {
    PACE.with(|p| {
        let mut s = p.borrow_mut();
        if s.wal_started {
            s.wal_base = s.wal_base.wrapping_add(bytes);
        }
    });
}
pub extern "C" fn sift_f2_pace_fg_enter(wal_rate_kbps: c_int, bucket_rel: u32) -> bool {
    if wal_rate_kbps <= 0 || sift_f2_pace_active() {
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
pub fn sift_f2_pace_fg_leave() {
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
pub extern "C" fn sift_f2_pace_begin() {
    if !sift_f2_pace_active() {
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
    unsafe {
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
        let bucket = if wo {
            sift_pacer_rel_wal_bucket(m, brel)
        } else {
            sift_pacer_wal_bucket(m)
        };
        let kbps = if wo {
            erate
        } else {
            sift_pacer_wal_rate_kbps()
        };
        let due = sift_rs_wal_reserve(bucket.cast(), now_us, bytes, kbps);
        PACE.with(|p| {
            let mut s = p.borrow_mut();
            s.wal_due = s.wal_due.max(due);
        });
    }
}
pub fn sift_f2_pace_reset() {
    if PACE.with(|p| p.borrow().wal_started) && sift_f2_pace_active() {
        wal_debit(maintenance_reads::instr_time_set_current());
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
    let in_par = maintenance_reads::is_in_parallel_mode();
    let par_p = PACE.with(|p| p.borrow().par_paced);
    sift_maint_step_lock_waiter()
        || (!in_par && sift_maint_step_cap_yield())
        || (!sift_maint_async_enabled() && (sift_worker_paced() || par_p))
}
fn reload_pending() -> Result<(), sift_host::SiftError> {
    let reload = maintenance_reads::config_reload_pending() != 0;
    let in_par = maintenance_reads::is_in_parallel_mode();
    let btype = maintenance_reads::my_backend_type() as i64;
    let is_av = maintenance_reads::am_auto_vacuum_worker_process() != 0;
    if reload && !in_par && (btype == B_BG_WORKER || is_av) {
        let mut a = pg::ProcessConfigFile { value1: 1 };
        a.execute()?;
    }
    Ok(())
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_f2_pace_pay() {
    sift_f2_pace_pay_tier(SIFT_TIER_P2);
}
pub(crate) fn sift_f2_pace_pay_tier(default_tier: u32) {
    if !sift_f2_pace_active() {
        return;
    }
    sift_f2_pace_begin();
    let now_us = maintenance_reads::instr_time_set_current();
    wal_debit(now_us);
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
        let mut delay_ms: c_int = 0;
        if units > 0 && !wo {
            let tier = if sift_worker_paced() {
                sift_worker_tier() as u32
            } else if par_p {
                par_t as u32
            } else {
                default_tier
            };
            delay_ms = sift_pacer_pause_ms(tier, 0);
            if delay_ms > 0 {
                for _ in 0..units {
                    let mut ta = pg::Elog::default();
                    ta.execute()?;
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
                let ms = ((wait + 999) / 1000).min(slice);
                sift_pg_base::pg::pg_try(|eb| unsafe {
                    crate::crt::small::sift_rs_r3_wait(5, ms, eb)
                })?;
                reload_pending()?;
                if pace_should_yield() {
                    break;
                }
                wait = (due as i64) - (maintenance_reads::instr_time_set_current() as i64);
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
    if !sift_f2_pace_active() {
        return;
    }
    PACE.with(|p| {
        let mut s = p.borrow_mut();
        s.owed += sift_rs_f2_pace_units(&mut s.charged, npages);
    });
    sift_f2_pace_pay();
}
/* ---- 3. Crash Tracker Host Bridge ---- */
fn crash_raise(rc: i32, err: &[c_char]) -> Result<(), sift_host::SiftError> {
    let mut a = pg::SiftDamageOtherData {
        arg0: (err.as_ptr().cast_mut()).cast(),
        number1: i64::from(rc != 2 && rc != -2),
        ..Default::default()
    };
    a.execute()
}
pub(crate) unsafe fn sift_maint_crash_begin(worker: c_int, claim: *const CMaintClaim) {
    pg_call(|| {
        let mut err: [c_char; 512] = [0; 512];
        let dd = maintenance_reads::data_directory();
        let rc = unsafe {
            let c = &*claim;
            sift_rs_crash_begin(
                sift_pg_core::sys::runtime::maint::policy::SiftRsCrashBeginArgs {
                    data_dir: dd,
                    worker,
                    db: c.db,
                    rel: c.rel,
                    kind: c.kind as u8,
                    pid: my_proc_pid(),
                    err_buf: err.as_mut_ptr(),
                    err_cap: err.len(),
                },
            )
        };
        if rc != 0 {
            return crash_raise(rc, &err);
        }
        Ok(())
    });
}
pub(crate) fn sift_maint_crash_end(worker: c_int) {
    pg_call(|| {
        let mut err: [c_char; 512] = [0; 512];
        let dd = maintenance_reads::data_directory();
        let rc = sift_rs_crash_end(dd, worker, err.as_mut_ptr(), err.len());
        if rc != 0 {
            return crash_raise(rc, &err);
        }
        Ok(())
    });
}
pub(crate) fn sift_maint_crash_count_delete(db: u32, rel: u32, kind: u8) {
    pg_call(|| {
        let mut err: [c_char; 512] = [0; 512];
        let dd = maintenance_reads::data_directory();
        let rc = sift_rs_crash_count_delete(dd, db, rel, kind, err.as_mut_ptr(), err.len());
        if rc != 0 {
            return crash_raise(rc, &err);
        }
        Ok(())
    });
}
pub(super) unsafe fn sift_maint_crash_reap_leftovers(
    m: *mut sift_abi::HostMaintTable,
    host: *const CMaintHost,
) {
    unsafe {
        if maintenance_reads::is_under_postmaster() == 0 {
            return;
        }
        pg_call(|| {
            let ptrs = fetch_shmem_ptrs(m);
            let naptime_ms = *ptrs[6].cast::<u32>();
            let mut evs = [CCrashReapEvent {
                db: 0,
                rel: 0,
                kind: 0,
                escalate: false,
                crashes: 0,
                backoff_us: 0,
            }; SIFT_MAINT_MAX_WORKERS];
            let mut n = 0u32;
            let mut err: [c_char; 512] = [0; 512];
            let now = now_ts();
            let dd = maintenance_reads::data_directory();
            let rc = sift_rs_crash_reap_leftovers(
                sift_pg_core::sys::runtime::maint::policy::SiftRsCrashReapLeftoversArgs {
                    data_dir: dd,
                    pid: my_proc_pid(),
                    naptime_ms,
                    events_out: evs.as_mut_ptr(),
                    max_events: SIFT_MAINT_MAX_WORKERS as u32,
                    count_out: &mut n,
                    err_buf: err.as_mut_ptr(),
                    err_cap: err.len(),
                },
            );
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
                    let _ = sift_maint_enqueue(m, host, &qreq);
                } else {
                    let req = CMaintReq {
                        db: ev.db,
                        rel: ev.rel,
                        kind: u32::from(ev.kind),
                        tier: SIFT_MAINT_TIER_DEFAULT,
                        not_before: now + ev.backoff_us,
                        ..CMaintReq::default()
                    };
                    let _ = sift_maint_enqueue(m, host, &req);
                    sift_maint_begin(m);
                    let slots = ptrs[16].cast::<crate::runtime::maint::sched::CMaintSlot>();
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
                let detail = if ev.escalate {
                    [9, 2, 0]
                } else {
                    [9, 3, ev.backoff_us / 1000]
                };
                let mut crash = pg::SiftDamageOtherData {
                    number1: detail[1],
                    number2: detail[2],
                    value0: 0,
                    value1: u64::from(ev.db),
                    value2: u64::from(ev.rel),
                    value3: u64::from(ev.kind),
                    value4: u64::from(ev.crashes),
                    ..Default::default()
                };
                crash.execute()?;
            }
            Ok(())
        });
    }
}
pub(crate) fn sift_maint_crash_quarantine_reason(
    db: u32,
    rel: u32,
    buf: *mut c_char,
    sz: usize,
) -> bool {
    let mut found = false;
    pg_call(|| {
        let mut err: [c_char; 512] = [0; 512];
        let dd = maintenance_reads::data_directory();
        let rc = sift_rs_crash_walk_rel(
            sift_pg_core::sys::runtime::maint::policy::SiftRsCrashWalkRelArgs {
                data_dir: dd,
                db,
                rel,
                clear: false,
                reason_buf: buf,
                reason_cap: sz,
                err_buf: err.as_mut_ptr(),
                err_cap: err.len(),
            },
        );
        if rc < 0 {
            return crash_raise(rc, &err);
        }
        found = rc == 1;
        Ok(())
    });
    found
}
pub(crate) fn sift_maint_crash_clear_count(db: u32, rel: u32) {
    pg_call(|| {
        let mut err: [c_char; 512] = [0; 512];
        let dd = maintenance_reads::data_directory();
        let rc = sift_rs_crash_walk_rel(
            sift_pg_core::sys::runtime::maint::policy::SiftRsCrashWalkRelArgs {
                data_dir: dd,
                db,
                rel,
                clear: true,
                reason_buf: ptr::null_mut(),
                reason_cap: 0,
                err_buf: err.as_mut_ptr(),
                err_cap: err.len(),
            },
        );
        if rc < 0 {
            return crash_raise(rc, &err);
        }
        Ok(())
    });
}
