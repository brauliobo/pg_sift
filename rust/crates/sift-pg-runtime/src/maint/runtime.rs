//! Rust replacement for `maint_sched_runtime_pg.c`:
//! DSM table attach/configure, GUC assign hooks, server host callbacks,
//! step accounting & progress bridge, worker main loop, and launcher main loop.

use crate::maint::pg;
use crate::maint::pg::Request;
use core::cell::RefCell;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use crate::crt::worker::{sift_worker_in_queue, sift_worker_legacy_active};
use crate::shm::maint::db::sift_maint_effective_max;
use crate::shm::maint::db::sift_maint_mode;
use crate::shm::maint::kick::sift_maint_dispatch;
use crate::shm::maint::sched::sift_maint_enqueue;
use crate::shm::maint::snapshot::sift_maint_recent;
use crate::shm::maint::types::CMaintClaim;
use crate::shm::maint::types::CMaintRecent;
use crate::shm::maint::types::CMaintReq;
use crate::shm::maint::types::CMaintTicket;
use crate::shm::maint::types::SIFT_ENQ_COALESCED;
use crate::shm::maint::types::SIFT_ENQ_UNAVAILABLE;
use sift_pg_agg_plan::plan::maint::inspect::CMaintDiag;
use sift_pg_agg_plan::plan::maint::orch_ext::{
    sift_maint_async_enabled, sift_rs_sched_cfg_set, sift_rs_sched_effective_cap,
    sift_rs_sched_should_dispatch_enq, sift_rs_sched_should_yield_early,
};
use sift_pg_agg_plan::plan::maint::step::{
    sift_maint_rescan_database, sift_rs_maint_acct_take_last_yielded, sift_rs_maint_blocker_slug,
};

use super::pace_crash::{
    sift_f2_pace_pages, sift_f2_pace_pay, sift_maint_crash_reap_leftovers,
    sift_standby_horizon_attach,
};
use super::pacer::{sift_pacer_should_yield, sift_pacer_throttled};
use super::sched::{
    host_lock, host_unlock, sift_maint_begin, sift_maint_end, sift_maint_idle,
    sift_maint_set_limits, sift_maint_worker_has_earlier, sift_maint_worker_starts_blocked,
};
use super::step_drain::sift_maint_spawn_dynamic;
use super::{
    B_BACKEND, PGC_S_DATABASE, PGC_S_USER, SIFT_F2_PACE_UNIT_PAGES, SIFT_MAINT_MODE_DYNAMIC,
    SIFT_SKIP_NONE, fetch_shmem_ptrs, leaf_q, my_db_id, my_proc_pid, now_ts, pg_call,
    recovery_in_progress, server_host_ptr, sift_maint_shmem_init, sift_maint_shmem_size,
};

const SIFT_BGW_SAMPLE_TTL_US: i64 = 1_000_000;
const SIFT_MK_BUILD: u32 = 14;
pub(super) const SIFT_PHASE_WAITING_PACE: u32 = 5;

#[derive(Copy, Clone)]
pub(super) struct RuntimeState {
    pub(super) async_on: bool,
    pub(super) max_workers: c_int,
    pub(super) naptime_ms: c_int,
    pub(super) table: *mut sift_abi::HostMaintTable,
    pub(super) table_tried: bool,
    pub(super) table_made_here: bool,
    pub(super) stepper: *const c_void,
    pub(super) launcher_registered: bool,
    pub(super) worker_db: u32,
    pub(super) worker_ticket: CMaintTicket,
    pub(super) step_claim: CMaintClaim,
    pub(super) worker_connected: bool,
}

thread_local! {
    pub(super) static RT: RefCell<RuntimeState> = RefCell::new(RuntimeState {
        async_on: true,
        max_workers: 2,
        naptime_ms: 2000,
        table: ptr::null_mut(),
        table_tried: false,
        table_made_here: false,
        stepper: ptr::null(),
        launcher_registered: false,
        worker_db: 0,
        worker_ticket: CMaintTicket::default(),
        // SAFETY: `CMaintClaim` is POD.
        step_claim: unsafe { core::mem::zeroed() },
        worker_connected: false,
    });
}

pub(super) fn rt_snap() -> RuntimeState {
    RT.with(|r| *r.borrow())
}

fn async_guc_source() -> u64 {
    leaf_q(3, ptr::null(), ptr::null(), 2)
}

fn note_dynamic_async(m: *mut sift_abi::HostMaintTable, async_on: bool, src: u64) {
    if !RT.with(|r| r.borrow().launcher_registered) && src < PGC_S_USER {
        let p = fetch_shmem_ptrs(m);
        // SAFETY: `p[72]` is `&m->launcher_async`.
        unsafe { (*p[72].cast::<AtomicU32>()).store(u32::from(async_on), Ordering::Relaxed) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_table_init_cb(ptr_m: *mut sift_abi::HostMaintTable) {
    let (async_on, maxw, nap) = RT.with(|r| {
        let s = r.borrow();
        (s.async_on, s.max_workers, s.naptime_ms)
    });
    // SAFETY: initializes DSM `SiftMaintShmem`.
    unsafe {
        let tr = leaf_q(4, c"SiftMaintShmem".as_ptr().cast(), ptr::null(), 15) as i64 as c_int;
        sift_maint_shmem_init(ptr_m, tr, maxw as u32, nap as u32);
        let p = fetch_shmem_ptrs(ptr_m);
        (*p[72].cast::<AtomicU32>()).store(u32::from(async_on), Ordering::Relaxed);
    }
    RT.with(|r| r.borrow_mut().table_made_here = true);
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_table() -> *mut sift_abi::HostMaintTable {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let (cur, tried) = RT.with(|r| {
            let s = r.borrow();
            (s.table, s.table_tried)
        });
        if !cur.is_null() || tried {
            return cur;
        }
        RT.with(|r| r.borrow_mut().table_tried = true);
        let mut tbl = ptr::null_mut();
        pg_call(|| {
            let mut a = pg::DsmTry {
                arg1: (c"sift_maint".as_ptr().cast_mut()).cast(),
                ..Default::default()
            };
            a.value0 = sift_maint_shmem_size() as u64;
            a.value1 = 1;
            a.execute()?;
            tbl = a.value0 as usize as *mut c_void;
            Ok(())
        });
        RT.with(|r| r.borrow_mut().table = tbl.cast());
        if !tbl.is_null() {
            let p = fetch_shmem_ptrs(tbl.cast());
            let (prev, prev_async, tranche) = (
                (*p[4].cast::<AtomicU32>()).load(Ordering::Relaxed),
                (*p[72].cast::<AtomicU32>()).load(Ordering::Relaxed),
                *p[85].cast::<c_int>(),
            );
            let st = rt_snap();
            let (async_on, maxw, nap, made_here, lreg) = (
                st.async_on,
                st.max_workers,
                st.naptime_ms,
                st.table_made_here,
                st.launcher_registered,
            );

            let _ = leaf_q(
                4,
                tranche as isize as usize as *const c_void,
                c"SiftMaintShmem".as_ptr().cast(),
                16,
            );
            sift_maint_set_limits(tbl.cast(), maxw as u32, nap as u32);
            note_dynamic_async(tbl.cast(), async_on, async_guc_source());
            sift_standby_horizon_attach(p[75].cast());
            if made_here {
                sift_maint_crash_reap_leftovers(tbl.cast(), server_host_ptr());
            }
            let db = my_db_id();
            if made_here && async_on && !lreg && db != 0 {
                sift_maint_rescan_database(tbl.cast(), db);
            }
            if (prev == 0 || (prev_async == 0 && async_on && async_guc_source() < PGC_S_USER))
                && maxw > 0
                && async_on
                && !lreg
                && leaf_q(1, ptr::null(), ptr::null(), 6) != 0
                && leaf_q(1, ptr::null(), ptr::null(), 20) != 0
                && leaf_q(1, ptr::null(), ptr::null(), 4) as i64 == i64::from(B_BACKEND)
                && !sift_maint_idle(tbl.cast())
            {
                sift_maint_dispatch(tbl.cast(), server_host_ptr(), SIFT_MAINT_MODE_DYNAMIC, 0);
            }
        }
        tbl.cast()
    }
}

fn configure(async_on: bool, max_workers: c_int, naptime_ms: c_int, async_src: u64) {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let (prev_async, prev, tbl, lreg) = RT.with(|r| {
            let mut s = r.borrow_mut();
            let pa = s.async_on;
            let pm = if !s.table.is_null() {
                (*fetch_shmem_ptrs(s.table)[4].cast::<AtomicU32>()).load(Ordering::Relaxed)
            } else {
                s.max_workers as u32
            };
            s.async_on = async_on;
            s.max_workers = max_workers;
            s.naptime_ms = naptime_ms;
            s.table_tried = false;
            (pa, pm, s.table, s.launcher_registered)
        });
        sift_rs_sched_cfg_set(async_on, max_workers, naptime_ms);
        if !tbl.is_null() {
            sift_maint_set_limits(tbl, max_workers as u32, naptime_ms as u32);
            note_dynamic_async(tbl, async_on, async_src);
        }
        if (prev == 0 || (!prev_async && async_src < PGC_S_USER))
            && max_workers > 0
            && async_on
            && !lreg
            && leaf_q(1, ptr::null(), ptr::null(), 6) != 0
            && leaf_q(1, ptr::null(), ptr::null(), 20) != 0
            && leaf_q(1, ptr::null(), ptr::null(), 4) as i64 == i64::from(B_BACKEND)
        {
            let m = sift_maint_table();
            if !m.is_null() && !sift_maint_idle(m) {
                sift_maint_dispatch(m, server_host_ptr(), SIFT_MAINT_MODE_DYNAMIC, 0);
            }
        }
    }
}

pub unsafe extern "C" fn sift_maint_check_async(
    _newval: *mut bool,
    extra: *mut *mut c_void,
    src: c_int,
) -> bool {
    let mut ok = false;
    pg_call(|| {
        let mut a = pg::GucMalloc {
            value1: 0,
            value2: core::mem::size_of::<c_int>() as u64,
        };
        a.execute()?;
        let p = a.value1 as usize as *mut c_int;
        if !p.is_null() {
            // SAFETY: `p` and `extra` are writable.
            unsafe {
                *p = src;
                *extra = p.cast();
            }
            ok = true;
        }
        Ok(())
    });
    ok
}

pub unsafe extern "C" fn sift_maint_assign_async(newval: bool, extra: *mut c_void) {
    let (mw, nap) = RT.with(|r| {
        let s = r.borrow();
        (s.max_workers, s.naptime_ms)
    });
    let src = if !extra.is_null() {
        // SAFETY: `extra` was allocated by `sift_maint_check_async`.
        unsafe { *extra.cast::<c_int>() as u64 }
    } else {
        async_guc_source()
    };
    configure(newval, mw, nap, src);
}

pub unsafe extern "C" fn sift_maint_assign_max_workers(newval: c_int, _extra: *mut c_void) {
    let (a, nap) = RT.with(|r| {
        let s = r.borrow();
        (s.async_on, s.naptime_ms)
    });
    configure(a, newval, nap, async_guc_source());
}

pub unsafe extern "C" fn sift_maint_assign_naptime(newval: c_int, _extra: *mut c_void) {
    let (a, mw) = RT.with(|r| {
        let s = r.borrow();
        (s.async_on, s.max_workers)
    });
    configure(a, mw, newval, async_guc_source());
}

pub unsafe fn sift_maint_set_stepper(step: *const c_void) {
    RT.with(|r| r.borrow_mut().stepper = step);
}

/* ---- Server host callbacks ---- */

pub(super) fn reload_config() -> bool {
    if leaf_q(1, ptr::null(), ptr::null(), 17) == 0 || leaf_q(1, ptr::null(), ptr::null(), 7) != 0 {
        return false;
    }
    pg_call(|| {
        let mut a = pg::ProcessConfigFile { value1: 0 };
        a.execute()
    });
    true
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_maint_host_spawn(db: u32, mut t: CMaintTicket) -> bool {
    let (async_on, wt_sl) = RT.with(|r| {
        let s = r.borrow();
        (s.async_on, s.worker_ticket.session_launched)
    });
    t.session_launched = if sift_worker_in_queue() {
        wt_sl
    } else if leaf_q(1, ptr::null(), ptr::null(), 4) as i64 == i64::from(B_BACKEND) {
        u8::from(async_on && async_guc_source() >= PGC_S_USER)
    } else {
        u8::from(!async_on)
    };
    let name = format!("sift maintenance of database {db}\0");
    // SAFETY: NUL-terminated strings and valid ticket pointer.
    unsafe {
        sift_maint_spawn_dynamic(
            c"sift_maint_sched_worker_main".as_ptr(),
            name.as_ptr().cast(),
            c"sift maintenance".as_ptr(),
            db,
            &t,
        )
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_maint_host_should_yield(tier: u32, now: i64) -> bool {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let (tbl, wslot) = RT.with(|r| {
            let s = r.borrow();
            (s.table, s.worker_ticket.worker)
        });
        let (act, maxw) = if !tbl.is_null() {
            let p = fetch_shmem_ptrs(tbl);

            (
                (*p[3].cast::<AtomicU32>()).load(Ordering::Relaxed),
                (*p[4].cast::<AtomicU32>()).load(Ordering::Relaxed),
            )
        } else {
            (0, 0)
        };
        let thr = !tbl.is_null() && wslot > 0 && sift_pacer_throttled(my_db_id());
        let earlier = thr && sift_maint_worker_has_earlier(tbl, i32::from(wslot), my_db_id());
        let _ = reload_config();
        if sift_rs_sched_should_yield_early(
            !tbl.is_null(),
            act,
            maxw,
            u32::from(wslot.max(0) as u16),
            thr,
            earlier,
        ) {
            return true;
        }
        sift_pacer_should_yield(tier, 0, now)
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_maint_host_pace(_tier: u32) {
    let _ = reload_config();
    let yielded = sift_rs_maint_acct_take_last_yielded();
    if !sift_maint_async_enabled() || yielded {
        return;
    }
    sift_f2_pace_pages(SIFT_F2_PACE_UNIT_PAGES);
    sift_f2_pace_pay();
}

fn count_other_bgworkers() -> c_int {
    let exiting = leaf_q(1, ptr::null(), ptr::null(), 18) != 0;
    let my_pid = my_proc_pid();
    let mut n: c_int = 0;
    super::visit_bgw_types(|act, s| {
        if !(exiting && act.pid == my_pid)
            && s != b"sift maintenance"
            && s != b"sift maintenance launcher"
        {
            n += 1;
        }
    });
    n
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_server_effective_max(
    m: *mut sift_abi::HostMaintTable,
) -> c_int {
    let p = fetch_shmem_ptrs(m);
    // SAFETY: `p[4]` is `&m->max_workers`.
    let cfg_max = unsafe { (*p[4].cast::<AtomicU32>()).load(Ordering::Relaxed) } as c_int;
    let mwp = leaf_q(1, ptr::null(), ptr::null(), 11) as i64 as c_int;
    sift_rs_sched_effective_cap(
        cfg_max,
        mwp,
        count_other_bgworkers(),
        sift_worker_legacy_active(),
    )
}

pub(super) fn cached_other_bgworkers(m: *mut sift_abi::HostMaintTable) -> c_int {
    let p = fetch_shmem_ptrs(m);
    let now = now_ts();
    // SAFETY: `p[79]` is `&m->bgw_sample_ts_us`, `p[80]` is `&m->bgw_other_cached`.
    unsafe {
        let ts_a = &*p[79].cast::<AtomicU64>();
        let cnt_a = &*p[80].cast::<AtomicU32>();
        let at = ts_a.load(Ordering::Acquire) as i64;
        if at != 0 && now >= at && now - at < SIFT_BGW_SAMPLE_TTL_US {
            return cnt_a.load(Ordering::Relaxed) as c_int;
        }
        let other = count_other_bgworkers();
        cnt_a.store(other as u32, Ordering::Relaxed);
        ts_a.store(now as u64, Ordering::Release);
        other
    }
}

pub(super) fn maint_mode_of(m: *mut sift_abi::HostMaintTable) -> u32 {
    let (async_on, cfg_max, lreg) = RT.with(|r| {
        let s = r.borrow();
        (s.async_on, s.max_workers, s.launcher_registered)
    });
    let configured = if !m.is_null() {
        // SAFETY: `p[4]` is `&m->max_workers`.
        unsafe { (*fetch_shmem_ptrs(m)[4].cast::<AtomicU32>()).load(Ordering::Relaxed) as c_int }
    } else {
        cfg_max
    };
    let mwp = leaf_q(1, ptr::null(), ptr::null(), 11) as i64 as c_int;
    let limit = sift_maint_effective_max(configured, mwp, 0);
    // SAFETY: `m` is non-null.
    let available = !m.is_null() && !unsafe { sift_maint_worker_starts_blocked(m) };
    sift_maint_mode(
        (async_on || sift_worker_in_queue()) && !recovery_in_progress(),
        lreg,
        available,
        limit,
    )
}

pub fn sift_maint_other_bgworkers() -> c_int {
    let m = sift_maint_table();
    if !m.is_null() {
        cached_other_bgworkers(m)
    } else {
        count_other_bgworkers()
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_active_workers() -> c_int {
    let m = sift_maint_table();
    if m.is_null() {
        0
    } else {
        // SAFETY: `p[3]` is `&m->active_workers`.
        unsafe { (*fetch_shmem_ptrs(m)[3].cast::<AtomicU32>()).load(Ordering::Relaxed) as c_int }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_diag() -> CMaintDiag {
    let m = sift_maint_table();
    let (async_on, cfg_max) = RT.with(|r| {
        let s = r.borrow();
        (s.async_on, s.max_workers)
    });
    let configured = if !m.is_null() {
        // SAFETY: `p[4]` is `&m->max_workers`.
        unsafe { (*fetch_shmem_ptrs(m)[4].cast::<AtomicU32>()).load(Ordering::Relaxed) as c_int }
    } else {
        cfg_max
    };
    let others = if !m.is_null() {
        cached_other_bgworkers(m)
    } else {
        0
    };
    let legacy = if !m.is_null() {
        sift_worker_legacy_active()
    } else {
        0
    };
    let mwp = leaf_q(1, ptr::null(), ptr::null(), 11) as i64 as c_int;
    CMaintDiag {
        mode: maint_mode_of(m),
        configured_max: configured,
        effective_max: if !m.is_null() {
            sift_rs_sched_effective_cap(configured, mwp, others, legacy)
        } else {
            0
        },
        other_bgworkers: others,
        legacy_workers: legacy,
        async_on,
        _pad: [0; 3],
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_here_available() -> bool {
    maint_mode_of(sift_maint_table()) >= SIFT_MAINT_MODE_DYNAMIC
}

pub fn sift_maint_blocker_reason() -> *const c_char {
    let (cfg_max, lreg) = RT.with(|r| {
        let s = r.borrow();
        (s.max_workers, s.launcher_registered)
    });
    let m = if cfg_max == 0 {
        ptr::null_mut()
    } else {
        sift_maint_table()
    };
    let (lv, la, eff) = if !m.is_null() {
        let p = fetch_shmem_ptrs(m);
        let mwp = leaf_q(1, ptr::null(), ptr::null(), 11) as i64 as c_int;
        // SAFETY: reads `launcher` and `launcher_async`.
        unsafe {
            (
                (*p[5].cast::<AtomicU32>()).load(Ordering::Relaxed),
                (*p[72].cast::<AtomicU32>()).load(Ordering::Relaxed),
                sift_maint_effective_max(cfg_max, mwp, cached_other_bgworkers(m)),
            )
        }
    } else {
        (0, 0, 0)
    };
    let mut reset_off = false;
    if !lreg && !m.is_null() {
        pg_call(|| {
            let mut a = pg::Strcmp::default();
            a.execute()?;
            reset_off = a.value1 != 0;
            Ok(())
        });
    }
    sift_rs_maint_blocker_slug(cfg_max, !m.is_null(), lreg, lv, la, reset_off, eff)
}

pub fn sift_maint_last_run(rel: u32, kind: u32) -> i64 {
    let m = sift_maint_table();
    if m.is_null() {
        return 0;
    }
    let db = my_db_id();
    // SAFETY: acquires maint lock to read `recent` entry.
    unsafe {
        host_lock(m);
        let r = *sift_maint_recent(m, db, rel, kind);
        host_unlock(m);
        if r.db == db && r.rel == rel && u32::from(r.kind) == kind {
            r.at
        } else {
            0
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_record_build(rel: u32) {
    let m = sift_maint_table();
    if m.is_null() {
        return;
    }
    let db = my_db_id();
    // SAFETY: acquires maint lock to write `recent` entry.
    unsafe {
        sift_maint_begin(m);
        *sift_maint_recent(m, db, rel, SIFT_MK_BUILD) = CMaintRecent {
            db,
            rel,
            at: now_ts(),
            kind: SIFT_MK_BUILD,
            skip: SIFT_SKIP_NONE,
        };
        sift_maint_end(m);
    }
}

fn note_launcher_session(m: *mut sift_abi::HostMaintTable) -> bool {
    let (lreg, async_on) = RT.with(|r| {
        let s = r.borrow();
        (s.launcher_registered, s.async_on)
    });
    if !lreg || m.is_null() || !async_on || async_guc_source() < PGC_S_DATABASE {
        return false;
    }
    // SAFETY: `p[73]` is `&m->session_gen`.
    unsafe { (*fetch_shmem_ptrs(m)[73].cast::<AtomicU32>()).fetch_add(1, Ordering::Relaxed) };
    true
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_enqueue_here(req: *const CMaintReq) -> u32 {
    let m = sift_maint_table();
    let mode = maint_mode_of(m);
    if mode < SIFT_MAINT_MODE_DYNAMIC {
        return SIFT_ENQ_UNAVAILABLE;
    }
    let host = server_host_ptr();
    // SAFETY: `m`, `host`, `req` are valid.
    let res = unsafe { sift_maint_enqueue(m, host, req) };
    if res != SIFT_ENQ_UNAVAILABLE {
        let session = note_launcher_session(m);
        if sift_rs_sched_should_dispatch_enq(mode as c_int, res == SIFT_ENQ_COALESCED, session) {
            // SAFETY: `m` and `host` are valid.
            unsafe { sift_maint_dispatch(m, host, mode, 0) };
        }
    }
    res
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_wake_here() {
    let m = sift_maint_table();
    let mode = maint_mode_of(m);
    // SAFETY: `m` is non-null when `mode >= DYNAMIC`.
    if mode >= SIFT_MAINT_MODE_DYNAMIC && !unsafe { sift_maint_idle(m) } {
        let _ = note_launcher_session(m);
        // SAFETY: `m` is valid.
        unsafe { sift_maint_dispatch(m, server_host_ptr(), mode, 0) };
    }
}

pub use super::runtime_loops::*;
pub(super) use crate::abi::consts::{
    SIFT_KICK_SPAWNED, SIFT_MK_DERIVED_REFRESH, SIFT_UNCONNECTED_DB_GONE,
};
