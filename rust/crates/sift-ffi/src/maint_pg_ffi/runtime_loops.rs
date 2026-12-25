//! Rust replacement for `maint_sched_runtime_pg.c`:
//! DSM table attach/configure, GUC assign hooks, server host callbacks,
//! step accounting & progress bridge, worker main loop, and launcher main loop.

use core::cell::RefCell;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};

use crate::r3_ajsp_ffi::maint_inspect::{
    CMaintDiag, sift_maint_history_note_step, sift_maint_rel_obs_note_run,
    sift_maint_worker_rss_check,
};
use crate::r3_ajsp_ffi::maint_orch_ext::{
    sift_maint_async_enabled, sift_rs_sched_cfg_set, sift_rs_sched_cfg_set_launcher,
    sift_rs_sched_cfg_set_worker, sift_rs_sched_effective_cap, sift_rs_sched_launcher_action,
    sift_rs_sched_should_dispatch_enq, sift_rs_sched_should_yield_early,
};
use crate::r3_ajsp_ffi::maint_step::{
    sift_maint_rescan_database, sift_maint_step_cap_yielded, sift_maint_step_lock_reset,
    sift_maint_step_lock_yielded, sift_rs_maint_acct_active, sift_rs_maint_acct_begin,
    sift_rs_maint_acct_budget_spent, sift_rs_maint_acct_can_write, sift_rs_maint_acct_end,
    sift_rs_maint_acct_finalize_outcome, sift_rs_maint_acct_note_aux_workers,
    sift_rs_maint_acct_note_cut, sift_rs_maint_acct_note_objects, sift_rs_maint_acct_note_skip,
    sift_rs_maint_acct_note_written, sift_rs_maint_acct_progressed, sift_rs_maint_acct_set_phase,
    sift_rs_maint_acct_set_stage, sift_rs_maint_acct_skip_of, sift_rs_maint_acct_snapshot,
    sift_rs_maint_acct_start_paced, sift_rs_maint_acct_step_bytes, sift_rs_maint_acct_stop_paced,
    sift_rs_maint_acct_take_last_yielded, sift_rs_maint_blocker_slug,
    sift_rs_maint_classify_unconnected, sift_rs_maint_page_write_cost,
};
use crate::r3_core_ffi::worker::{
    sift_worker_in_queue, sift_worker_legacy_active, sift_worker_queue_enter,
    sift_worker_queue_tier, sift_worker_should_yield,
};
use crate::tbc_rest_ffi::maint_db::{
    sift_maint_db_connected, sift_maint_db_mark_tail_deferred, sift_maint_db_promote_tail_deferred,
    sift_maint_due_soon, sift_maint_effective_max, sift_maint_mode, sift_maint_take_rescan,
};
use crate::tbc_rest_ffi::maint_kick::{
    sift_maint_dispatch, sift_maint_kick, sift_maint_worker_handoff,
};
use crate::tbc_rest_ffi::maint_sched::sift_maint_enqueue;
use crate::tbc_rest_ffi::maint_snapshot::{
    sift_maint_note_skip, sift_maint_note_unsettled, sift_maint_progress, sift_maint_recent,
};
use crate::tbc_rest_ffi::maint_types::{
    CMaintClaim, CMaintCursor, CMaintLive, CMaintRecent, CMaintReq, CMaintSlot, CMaintTicket,
    SIFT_ENQ_COALESCED, SIFT_ENQ_UNAVAILABLE, SIFT_MSTEP_BUSY, SIFT_MSTEP_DONE, SIFT_MSTEP_FAILED,
    SIFT_MSTEP_MORE, SIFT_PHASE_SCAN, SIFT_PHASE_SCOPE_REFRESH, SIFT_SLOT_CLAIMED,
};
use crate::tbc_rest_ffi::shm_manifest_epoch::sift_shm_manifest_invalidate_db;

use super::pace_crash::{
    sift_f2_pace_begin, sift_f2_pace_pages, sift_f2_pace_pay, sift_f2_pace_reset,
    sift_maint_crash_begin, sift_maint_crash_count_delete, sift_maint_crash_end,
    sift_maint_crash_reap_leftovers, sift_maint_standby_blocks_tail, sift_standby_horizon_attach,
    sift_standby_horizon_heartbeat, sift_standby_horizon_streaming, sift_standby_horizon_watchable,
};
use super::pacer::{
    sift_pacer_queue_relation, sift_pacer_reset_options, sift_pacer_should_yield,
    sift_pacer_throttled,
};
use super::sched::{
    host_lock, host_unlock, sift_maint_begin, sift_maint_end, sift_maint_idle, sift_maint_reap_due,
    sift_maint_release_pid, sift_maint_set_limits, sift_maint_worker_exit,
    sift_maint_worker_has_earlier, sift_maint_worker_retire_excess,
    sift_maint_worker_retire_throttled, sift_maint_worker_started,
    sift_maint_worker_starts_blocked, sift_maint_worker_unconnected,
};
use super::step_drain::{
    sift_maint_check_worker_build, sift_maint_handle_step_error, sift_maint_spawn_dynamic,
    sift_maint_step_cap_yield, sift_maint_step_lock_waiter,
};
use super::{
    B_BACKEND, B_BG_WORKER, CBackendActivity, PGC_S_DATABASE, PGC_S_USER, SIFT_DTRIG_NONE,
    SIFT_F2_PACE_UNIT_PAGES, SIFT_MAINT_IDLE_NAPS, SIFT_MAINT_MODE_DYNAMIC,
    SIFT_MAINT_MODE_LAUNCHER, SIFT_SKIP_NONE, SIFT_SKIP_PREPARED_XACT, SiftPmLeafArgs,
    fetch_shmem_ptrs, leaf_op, leaf_q, my_db_id, my_proc_num, my_proc_pid, now_ts, pg_call,
    recovery_in_progress, server_host_ptr, sift_maint_shmem_init, sift_maint_shmem_size,
    wal_bytes_now,
};

use super::init_bgw_signals_and_table;
use super::runtime::{
    RT, SIFT_KICK_SPAWNED, SIFT_MK_DERIVED_REFRESH, SIFT_PHASE_WAITING_PACE,
    SIFT_UNCONNECTED_DB_GONE, cached_other_bgworkers, maint_mode_of, reload_config,
    sift_maint_table,
};
/* ---- Step accounting & progress ---- */

fn step_progress(phase: u32) {
    let (mut done, mut total, mut written, mut objects, mut wal_delta) =
        (0u64, 0u64, 0u64, 0u64, 0u64);
    let mut aux = 0 as c_int;
    // SAFETY: out pointers are writable.
    let _ = unsafe {
        sift_rs_maint_acct_snapshot(
            wal_bytes_now(),
            ptr::null_mut(),
            &mut done,
            &mut total,
            &mut written,
            &mut objects,
            &mut wal_delta,
            &mut aux,
            ptr::null_mut(),
        )
    };
    let live = CMaintLive {
        wal_bytes: wal_delta,
        object_bytes: objects,
        aux_workers: aux,
        ..CMaintLive::default()
    };
    let (tbl, claim) = RT.with(|r| {
        let s = r.borrow();
        (s.table, s.step_claim)
    });
    // SAFETY: `tbl` and `claim` are valid during an active step.
    unsafe { sift_maint_progress(tbl, &claim, phase, done, total, written, &live) };
}

fn step_progress_current() {
    let mut phase = 0u32;
    // SAFETY: `&mut phase` is writable.
    let _ = unsafe {
        sift_rs_maint_acct_snapshot(
            wal_bytes_now(),
            &mut phase,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    step_progress(phase);
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_stage(phase: u32, done: u64, total: u64) {
    if !sift_rs_maint_acct_set_stage(phase, done, total) {
        return;
    }
    step_progress(phase);
    let is_deriv = RT.with(|r| r.borrow().step_claim.kind == SIFT_MK_DERIVED_REFRESH);
    if done > 0 && is_deriv {
        pg_call(|| {
            let mut a = SiftPmLeafArgs::default();
            a.i[0] = 5;
            a.u[0] = 3;
            a.u[1] = u64::from(phase == SIFT_PHASE_SCOPE_REFRESH as u32);
            leaf_op(2, &mut a)
        });
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_set_phase(phase: u32) {
    if sift_rs_maint_acct_set_phase(phase) {
        step_progress(phase);
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_written(bytes: u64) {
    sift_rs_maint_acct_note_written(bytes);
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_step_note_cut() {
    sift_rs_maint_acct_note_cut();
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_objects(bytes: u64) {
    if sift_rs_maint_acct_note_objects(bytes) {
        step_progress_current();
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_aux_workers(change: c_int) {
    if sift_rs_maint_acct_note_aux_workers(change) {
        step_progress_current();
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_note_tail_deferred(db: u32) {
    let m = sift_maint_table();
    // SAFETY: `m` may be null (checked inside `sift_maint_db_mark_tail_deferred`).
    if unsafe { sift_maint_db_mark_tail_deferred(m, db) } {
        let l = unsafe { (*fetch_shmem_ptrs(m)[5].cast::<AtomicU32>()).load(Ordering::Relaxed) };
        if l != 0 {
            // SAFETY: wakes launcher procno.
            if let Some(wake) = unsafe { (*server_host_ptr()).wake } {
                unsafe { wake((l as i32) - 1) };
            }
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_step_begin() -> bool {
    if !sift_rs_maint_acct_begin(wal_bytes_now()) {
        return false;
    }
    sift_maint_step_lock_reset();
    sift_f2_pace_begin();
    true
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_step_end() {
    let mut peak = 0 as c_int;
    // SAFETY: `&mut peak` is writable.
    let was = unsafe { sift_rs_maint_acct_end(&mut peak) };
    if was && leaf_q(1, ptr::null(), ptr::null(), 9) != 0 {
        pg_call(|| {
            let mut a = SiftPmLeafArgs::default();
            a.i[0] = 5;
            a.i[1] = i64::from(peak);
            a.u[0] = 4;
            leaf_op(2, &mut a)
        });
    }
    sift_maint_step_lock_reset();
    sift_pacer_reset_options();
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_step_active() -> bool {
    sift_rs_maint_acct_active()
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_step_progressed() -> bool {
    sift_rs_maint_acct_progressed()
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_step_bytes() -> u64 {
    sift_rs_maint_acct_step_bytes(wal_bytes_now())
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_step_spent(budget: u64) -> bool {
    if !sift_rs_maint_acct_active() {
        return false;
    }
    if sift_rs_maint_acct_budget_spent(budget, wal_bytes_now()) {
        return true;
    }
    sift_maint_step_lock_waiter()
        || sift_maint_step_cap_yield()
        // SAFETY: checks yield condition.
        || (sift_rs_maint_acct_progressed() && unsafe { sift_worker_should_yield(my_db_id()) })
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_step_can_write_est(
    budget: u64,
    bytes: u64,
    indivisible: bool,
) -> bool {
    let cur = wal_bytes_now();
    sift_rs_maint_acct_can_write(
        budget,
        bytes,
        indivisible,
        sift_rs_maint_acct_step_bytes(cur),
        cur,
        true,
    )
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_step_can_write_since(
    budget: u64,
    bytes: u64,
    indivisible: bool,
    started: u64,
) -> bool {
    sift_rs_maint_acct_can_write(budget, bytes, indivisible, started, wal_bytes_now(), true)
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_step_can_reserve_since(
    budget: u64,
    bytes: u64,
    indivisible: bool,
    started: u64,
) -> bool {
    sift_rs_maint_acct_can_write(budget, bytes, indivisible, started, wal_bytes_now(), false)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_page_write_cost(rel: *mut c_void, pages: u64) -> u64 {
    let needs_wal = rel.is_null() || leaf_q(3, rel, ptr::null(), 1) != 0;
    let img = leaf_q(2, ptr::null(), ptr::null(), 12);
    sift_rs_maint_page_write_cost(pages, needs_wal, sift_abi::pg::BLCKSZ as u64, img)
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_waiting_pace(waiting: bool) {
    let mut phase = 0u32;
    // SAFETY: `&mut phase` is writable.
    if unsafe {
        sift_rs_maint_acct_snapshot(
            wal_bytes_now(),
            &mut phase,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        )
    } {
        step_progress(if waiting {
            SIFT_PHASE_WAITING_PACE
        } else {
            phase
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_set_cursor(
    claim: *const CMaintClaim,
    cursor: *const CMaintCursor,
) {
    // SAFETY: null out pointers allowed.
    if !unsafe {
        sift_rs_maint_acct_snapshot(
            wal_bytes_now(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        )
    } {
        return;
    }
    let tbl = RT.with(|r| r.borrow().table);
    let p = fetch_shmem_ptrs(tbl);
    // SAFETY: acquires maint lock and updates cursor if claim still owned.
    unsafe {
        sift_maint_begin(tbl);
        let c = &*claim;
        let sl = &*p[16].cast::<CMaintSlot>().add(c.slot as usize);
        if sl.state == SIFT_SLOT_CLAIMED && sl.pid == my_proc_pid() && sl.generation == c.generation
        {
            let stored = &mut *p[19].cast::<CMaintCursor>().add(c.slot as usize);
            *stored = *cursor;
        }
        sift_maint_end(tbl);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_skip(why: u32) {
    sift_rs_maint_acct_note_skip(why, 0);
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_skip_until(why: u32, horizon: u64) {
    sift_rs_maint_acct_note_skip(why, horizon);
}

/* ---- Worker & Launcher Main Loops ---- */

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_maint_worker_exit_cb(code: c_int, term: bool, conn_sqlstate: c_int) {
    let st = super::runtime::rt_snap();
    let (tbl, connected, wticket, wdb, lreg) = (
        st.table,
        st.worker_connected,
        st.worker_ticket,
        st.worker_db,
        st.launcher_registered,
    );
    let host = server_host_ptr();
    // SAFETY: runs inside `SIFT_PG_TRY_QUIET` in `worker_exit_cb`.
    unsafe {
        if !connected {
            let why = sift_rs_maint_classify_unconnected(term, my_db_id() != 0, conn_sqlstate);
            sift_maint_worker_unconnected(tbl, host, wticket, wdb, why);
            if why == SIFT_UNCONNECTED_DB_GONE {
                sift_shm_manifest_invalidate_db(wdb);
            }
        } else {
            let _ = sift_maint_release_pid(tbl, host, my_proc_pid(), code != 0 && !term);
            sift_maint_worker_exit(tbl, i32::from(wticket.worker), my_proc_pid());
            if sift_maint_async_enabled() {
                sift_maint_dispatch(
                    tbl,
                    host,
                    if lreg {
                        SIFT_MAINT_MODE_LAUNCHER
                    } else {
                        SIFT_MAINT_MODE_DYNAMIC
                    },
                    if term { wdb } else { 0 },
                );
            }
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_maint_launcher_exit_cb() {
    let tbl = RT.with(|r| r.borrow().table);
    if !tbl.is_null() {
        // SAFETY: `p[5]` is `&m->launcher`.
        unsafe { (*fetch_shmem_ptrs(tbl)[5].cast::<AtomicU32>()).store(0, Ordering::Relaxed) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_paced_step(
    claim: *const CMaintClaim,
    arg: *mut c_void,
) -> u32 {
    let mut r = SIFT_MSTEP_DONE;
    pg_call(|| {
        // SAFETY: `claim` is valid.
        let c = unsafe { *claim };
        let tbl = RT.with(|rt| rt.borrow().table);
        let pid = my_proc_pid();
        if leaf_q(2, c.prepared_xid as usize as *const c_void, ptr::null(), 21) != 0 {
            // SAFETY: `tbl` and `claim` are valid.
            unsafe { sift_maint_note_skip(tbl, claim, pid, SIFT_SKIP_PREPARED_XACT, 0) };
            r = SIFT_MSTEP_BUSY;
            return Ok(());
        }
        if c.kind == SIFT_MK_DERIVED_REFRESH
            && leaf_q(2, c.prepared_xid as usize as *const c_void, ptr::null(), 22) != 0
        {
            r = SIFT_MSTEP_DONE;
            return Ok(());
        }
        let start = now_ts();
        sift_worker_queue_tier(c.tier as c_int);
        sift_pacer_queue_relation(c.rel);
        let _ = sift_maint_step_begin();
        let (worker_id, stepper) = RT.with(|rt| {
            let mut s = rt.borrow_mut();
            s.step_claim = c;
            (i32::from(s.worker_ticket.worker), s.stepper)
        });
        sift_rs_maint_acct_start_paced(start);
        // SAFETY: `claim` is valid.
        unsafe { sift_maint_crash_begin(worker_id, claim) };
        sift_maint_stage(u32::from(SIFT_PHASE_SCAN), 0, 0);
        let mut sa = SiftPmLeafArgs::default();
        sa.i[0] = 2;
        sa.p[0] = stepper.cast_mut();
        sa.p[1] = claim.cast_mut().cast();
        sa.p[2] = arg;
        sa.u[0] = 20;
        leaf_op(4, &mut sa)?;
        r = sa.u[1] as u32;
        sift_maint_crash_end(worker_id);
        if r == SIFT_MSTEP_DONE || r == SIFT_MSTEP_MORE {
            sift_maint_crash_count_delete(c.db, c.rel, c.kind as u8);
        }
        if !sift_maint_step_lock_yielded() && !sift_maint_step_cap_yielded() {
            sift_f2_pace_pay();
        } else {
            sift_f2_pace_reset();
        }
        r = sift_rs_maint_acct_finalize_outcome(
            r,
            sift_maint_step_lock_yielded(),
            sift_maint_step_cap_yielded(),
        );
        let (mut phase, mut written, mut wal_delta, mut horizon) = (0u32, 0u64, 0u64, 0u64);
        // SAFETY: out pointers are writable.
        let _ = unsafe {
            sift_rs_maint_acct_snapshot(
                wal_bytes_now(),
                &mut phase,
                ptr::null_mut(),
                ptr::null_mut(),
                &mut written,
                ptr::null_mut(),
                &mut wal_delta,
                ptr::null_mut(),
                &mut horizon,
            )
        };
        step_progress(phase);
        if c.kind != SIFT_MK_DERIVED_REFRESH {
            if written > 0 && (r == SIFT_MSTEP_DONE || r == SIFT_MSTEP_MORE) {
                let dur = ((now_ts() - start) / 1000).max(0) as u64;
                sift_maint_rel_obs_note_run(c.db, c.rel, written, dur, 0, 0, SIFT_DTRIG_NONE);
            }
            sift_maint_history_note_step(
                c.db,
                c.rel,
                c.kind,
                c.tier,
                r,
                SIFT_DTRIG_NONE,
                0,
                start,
                written as i64,
                wal_delta as i64,
                0,
                0,
                0,
                0,
            );
        }
        sift_maint_step_end();
        // SAFETY: null out pointers allowed.
        let _ = unsafe {
            sift_rs_maint_acct_stop_paced(ptr::null_mut(), ptr::null_mut(), ptr::null_mut())
        };
        // SAFETY: `tbl` and `claim` are valid.
        unsafe { sift_maint_note_skip(tbl, claim, pid, sift_rs_maint_acct_skip_of(r), 0) };
        if horizon != 0 {
            // SAFETY: `tbl` and `claim` are valid.
            unsafe { sift_maint_note_unsettled(tbl, claim, pid, horizon) };
        }
        // SAFETY: `tbl` is valid.
        let _ = unsafe { sift_maint_worker_rss_check(tbl, ptr::null_mut()) };
        Ok(())
    });
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_run_catch_cb(m: *mut c_void, ed: *const c_void) {
    let (mut started_at, mut written, mut wal_at) = (0i64, 0u64, 0u64);
    // SAFETY: out pointers are writable.
    let was_stepping =
        unsafe { sift_rs_maint_acct_stop_paced(&mut started_at, &mut written, &mut wal_at) };
    let (wid, claim) = RT.with(|r| {
        let s = r.borrow();
        (i32::from(s.worker_ticket.worker), s.step_claim)
    });
    sift_maint_crash_end(wid);
    sift_maint_step_end();
    sift_f2_pace_reset();
    let mut ei = [0u64; 3];
    let _ = leaf_q(3, ed, ei.as_mut_ptr().cast(), 13);
    if was_stepping {
        let wd = wal_bytes_now().saturating_sub(wal_at);
        sift_maint_history_note_step(
            claim.db,
            claim.rel,
            claim.kind,
            claim.tier,
            SIFT_MSTEP_FAILED,
            SIFT_DTRIG_NONE,
            0,
            started_at,
            written as i64,
            wd as i64,
            0,
            0,
            0,
            ei[0] as u32,
        );
    }
    // SAFETY: handles step error and optionally marks failed under PG_TRY.
    if unsafe {
        sift_maint_handle_step_error(
            m,
            server_host_ptr(),
            &claim,
            my_proc_pid(),
            was_stepping,
            ed,
        )
    } {
        pg_call(|| {
            let mut fa = SiftPmLeafArgs::default();
            fa.i[0] = 4;
            fa.i[1] = 0;
            fa.p[0] = (&raw const claim).cast_mut().cast();
            fa.p[1] = ed.cast_mut();
            fa.u[0] = 1;
            leaf_op(4, &mut fa)
        });
    }
    // SAFETY: `m` is valid.
    let _ = unsafe { sift_maint_worker_rss_check(m, ptr::null_mut()) };
}

fn nap_ms(ms: i64) -> bool {
    let mut timed_out = false;
    pg_call(|| {
        let mut a = SiftPmLeafArgs::default();
        a.i[0] = 0;
        a.i[1] = ms;
        a.u[0] = 0;
        leaf_op(4, &mut a)?;
        timed_out = a.u[1] != 0;
        Ok(())
    });
    timed_out
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_maint_sched_worker_main(db: u32) {
    let extra = leaf_q(2, ptr::null(), ptr::null(), 11) as usize as *const CMaintTicket;
    // SAFETY: `MyBgworkerEntry->bgw_extra` holds `SiftMaintTicket`.
    let mut ticket = unsafe { *extra };
    RT.with(|r| {
        let mut s = r.borrow_mut();
        s.worker_ticket = ticket;
        s.worker_db = db;
    });
    sift_rs_sched_cfg_set_worker(db, ticket.session_launched != 0);
    let _ = leaf_q(3, ptr::null(), ptr::null(), 5);
    let m = init_bgw_signals_and_table(0);
    if m.is_null() {
        return;
    }
    pg_call(|| {
        let mut ea = SiftPmLeafArgs::default();
        ea.i[0] = 8;
        ea.i[1] = 1;
        ea.u[0] = 2;
        leaf_op(3, &mut ea)?;
        let mut ca = SiftPmLeafArgs::default();
        ca.i[0] = 2;
        ca.u[0] = 1;
        ca.u[1] = u64::from(db);
        leaf_op(4, &mut ca)
    });
    RT.with(|r| r.borrow_mut().worker_connected = true);
    sift_worker_queue_enter();
    // SAFETY: `m` is valid.
    unsafe { sift_maint_db_connected(m, db) };
    // SAFETY: `m` is valid.
    if !unsafe { sift_maint_worker_started(m, ticket, db, my_proc_pid(), my_proc_num()) } {
        let _ = leaf_q(3, ptr::null(), ptr::null(), 6);
        return;
    }
    let lreg = RT.with(|r| r.borrow().launcher_registered);
    let host = server_host_ptr();
    let p = fetch_shmem_ptrs(m);
    let (mut idle, mut worked, mut rescan_only) = (0 as c_int, false, false);
    while sift_maint_async_enabled() {
        let _ = leaf_q(3, ptr::null(), ptr::null(), 7);
        let _ = reload_config();
        let pid = my_proc_pid();
        let w = i32::from(ticket.worker);
        // SAFETY: `m` is valid.
        if !sift_maint_async_enabled()
            || unsafe { sift_maint_worker_retire_excess(m, w, pid) }
            || (sift_pacer_throttled(db)
                && unsafe { sift_maint_worker_retire_throttled(m, w, pid) })
        {
            break;
        }
        let mut yielded = false;
        let mut ran = 0 as c_int;
        pg_call(|| {
            let mut ra = SiftPmLeafArgs::default();
            ra.i[0] = 4;
            ra.p[0] = m;
            ra.p[1] = (&raw mut yielded).cast();
            ra.u[0] = 0;
            ra.u[1] = u64::from(db);
            leaf_op(4, &mut ra)?;
            ran = ra.i[1] as c_int;
            Ok(())
        });
        sift_pacer_queue_relation(0);
        let _ = reload_config();
        // SAFETY: `m` is valid.
        if !sift_maint_async_enabled()
            || unsafe { sift_maint_worker_retire_excess(m, w, pid) }
            || (sift_pacer_throttled(db)
                && unsafe { sift_maint_worker_retire_throttled(m, w, pid) })
        {
            break;
        }
        // SAFETY: `p[34]` is `&m->tail_deferred`.
        if unsafe { *p[34].cast::<bool>() } && !sift_maint_standby_blocks_tail() {
            // SAFETY: `m` is valid.
            unsafe { sift_maint_db_promote_tail_deferred(m) };
        }
        // SAFETY: `m` and `host` are valid.
        if ran > 0 || unsafe { sift_maint_due_soon(m, host, db) } {
            worked |= ran > 0;
            rescan_only = false;
            idle = 0;
        } else if unsafe { sift_maint_take_rescan(m, db) } {
            pg_call(|| {
                let mut ra = SiftPmLeafArgs::default();
                ra.i[0] = 4;
                ra.i[1] = 1;
                ra.u[0] = 1;
                leaf_op(4, &mut ra)
            });
            rescan_only = !worked;
            idle = 0;
            continue;
        }
        if lreg {
            // SAFETY: `m` and `host` are valid.
            unsafe { sift_maint_reap_due(m, host, now_ts()) };
        }
        // SAFETY: `m`, `host`, `&mut ticket` are valid.
        if (idle >= SIFT_MAINT_IDLE_NAPS || yielded || rescan_only)
            && (lreg
                || unsafe {
                    sift_maint_worker_handoff(m, host, &mut ticket, db, pid, my_proc_num(), yielded)
                })
        {
            RT.with(|r| r.borrow_mut().worker_ticket = ticket);
            if !lreg && !unsafe { sift_maint_idle(m) } {
                unsafe {
                    sift_maint_dispatch(
                        m,
                        host,
                        SIFT_MAINT_MODE_DYNAMIC,
                        if yielded { db } else { 0 },
                    )
                };
            }
            break;
        }
        if !lreg && !unsafe { sift_maint_idle(m) } {
            // SAFETY: `m` and `host` are valid.
            unsafe { sift_maint_dispatch(m, host, SIFT_MAINT_MODE_DYNAMIC, db) };
        }
        if ran == 0 {
            let mut ti = [0u64; 6];
            let _ = leaf_q(3, m, ti.as_mut_ptr().cast(), 14);
            if ti[5] != 0 {
                let _ = leaf_q(4, m, ptr::null(), 11);
            }
            if !sift_maint_async_enabled() {
                break;
            }
            // SAFETY: `p[6]` is `&m->naptime_ms`.
            let nm = i64::from(unsafe { *p[6].cast::<u32>() });
            if nap_ms(nm) {
                sift_f2_pace_reset();
                idle += 1;
            } else {
                sift_f2_pace_reset();
            }
        }
    }
    let _ = leaf_q(3, ptr::null(), ptr::null(), 6);
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_launcher_register() {
    RT.with(|r| r.borrow_mut().launcher_registered = true);
    sift_rs_sched_cfg_set_launcher(true);
    pg_call(|| {
        let mut a = SiftPmLeafArgs::default();
        a.i[0] = 1;
        a.p[0] = c"sift_maint_sched_launcher_main".as_ptr().cast_mut().cast();
        a.p[1] = c"sift maintenance launcher".as_ptr().cast_mut().cast();
        a.p[2] = c"sift maintenance launcher".as_ptr().cast_mut().cast();
        a.u[0] = 0;
        leaf_op(4, &mut a)
    });
}

fn spawn_startup_rescan(m: *mut c_void) {
    let async_on = RT.with(|r| r.borrow().async_on);
    // SAFETY: `m` is valid.
    if async_on && !unsafe { sift_maint_worker_starts_blocked(m) } {
        // SAFETY: valid static C strings.
        let _ = unsafe {
            sift_maint_spawn_dynamic(
                c"sift_maint_startup_rescan_main".as_ptr(),
                c"sift maintenance startup rescan".as_ptr(),
                c"sift maintenance".as_ptr(),
                0,
                ptr::null(),
            )
        };
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_maint_sched_launcher_main() {
    pg_call(|| {
        let mut a = SiftPmLeafArgs::default();
        a.i[0] = 2;
        a.i[1] = 1;
        a.u[0] = 0;
        leaf_op(4, &mut a)
    });
    let m = sift_maint_table();
    if m.is_null() {
        let _ = leaf_q(3, ptr::null(), ptr::null(), 6);
        return;
    }
    let p = fetch_shmem_ptrs(m);
    let init_async = RT.with(|r| r.borrow().async_on);
    // SAFETY: `p[72]` is `&m->launcher_async`, `p[5]` is `&m->launcher`.
    unsafe {
        (*p[72].cast::<AtomicU32>()).store(u32::from(init_async), Ordering::Relaxed);
        (*p[5].cast::<AtomicU32>()).store((my_proc_num() + 1) as u32, Ordering::Relaxed);
    }
    pg_call(|| {
        let mut ea = SiftPmLeafArgs::default();
        ea.i[0] = 8;
        ea.i[1] = 2;
        ea.u[0] = 2;
        leaf_op(3, &mut ea)
    });
    spawn_startup_rescan(m);
    let mut cleared_gen = 0u32;
    let host = server_host_ptr();
    loop {
        let prev_async = RT.with(|r| r.borrow().async_on);
        let _ = leaf_q(3, ptr::null(), ptr::null(), 7);
        if reload_config() {
            let cur_async = RT.with(|r| r.borrow().async_on);
            // SAFETY: `p[72]` is `&m->launcher_async`, `p[73]` is `&m->session_gen`.
            unsafe {
                (*p[72].cast::<AtomicU32>()).store(u32::from(cur_async), Ordering::Relaxed);
                if !prev_async && cur_async {
                    spawn_startup_rescan(m);
                } else if prev_async && !cur_async {
                    cleared_gen = (*p[73].cast::<AtomicU32>()).load(Ordering::Relaxed);
                }
            }
        }
        sift_standby_horizon_heartbeat();
        // SAFETY: `p[34]` is `&m->tail_deferred`.
        if unsafe { *p[34].cast::<bool>() } && !sift_maint_standby_blocks_tail() {
            // SAFETY: `m` is valid.
            unsafe { sift_maint_db_promote_tail_deferred(m) };
        }
        // SAFETY: `p[73]` is `&m->session_gen`, `p[6]` is `&m->naptime_ms`.
        let (sgen, tail_def, nm) = unsafe {
            let g = (*p[73].cast::<AtomicU32>()).load(Ordering::Acquire);
            fence(Ordering::Acquire);
            (g, *p[34].cast::<bool>(), i64::from(*p[6].cast::<u32>()))
        };
        // SAFETY: `m` is valid.
        let idle = unsafe { sift_maint_idle(m) };
        if idle {
            cleared_gen = sgen;
        }
        let mut nap = 0i64;
        let cur_async = RT.with(|r| r.borrow().async_on);
        // SAFETY: `m` and `&mut nap` are valid.
        let action = unsafe {
            sift_rs_sched_launcher_action(
                sift_maint_worker_starts_blocked(m),
                cur_async,
                sgen,
                cleared_gen,
                idle,
                tail_def,
                sift_standby_horizon_streaming(),
                sift_standby_horizon_watchable(),
                nm,
                &mut nap,
            )
        };
        if action == 0 {
            let _ = nap_ms(-1);
            continue;
        }
        if action == 1 {
            let _ = nap_ms(nap);
            continue;
        }
        // SAFETY: `m` and `host` are valid.
        while unsafe { sift_maint_kick(m, host) } == SIFT_KICK_SPAWNED {}
        let _ = nap_ms(nap);
    }
}
