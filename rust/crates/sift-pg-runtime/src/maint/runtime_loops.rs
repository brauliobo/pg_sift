use super::init_bgw_signals_and_table;
use super::pace_crash::{
    sift_f2_pace_begin, sift_f2_pace_pay, sift_f2_pace_reset, sift_maint_crash_begin,
    sift_maint_crash_count_delete, sift_maint_crash_end, sift_maint_standby_blocks_tail,
    sift_standby_horizon_heartbeat, sift_standby_horizon_streaming, sift_standby_horizon_watchable,
};
use super::pacer::{sift_pacer_queue_relation, sift_pacer_reset_options, sift_pacer_throttled};
use super::runtime::{
    RT, SIFT_KICK_SPAWNED, SIFT_MK_DERIVED_REFRESH, SIFT_PHASE_WAITING_PACE,
    SIFT_UNCONNECTED_DB_GONE, reload_config, sift_maint_table,
};
use super::sched::{
    sift_maint_begin, sift_maint_end, sift_maint_idle, sift_maint_reap_due, sift_maint_release_pid,
    sift_maint_worker_exit, sift_maint_worker_retire_excess, sift_maint_worker_retire_throttled,
    sift_maint_worker_started, sift_maint_worker_starts_blocked, sift_maint_worker_unconnected,
};
use super::step_drain::{
    sift_maint_handle_step_error, sift_maint_spawn_dynamic, sift_maint_step_cap_yield,
    sift_maint_step_lock_waiter,
};
use super::{
    SIFT_DTRIG_NONE, SIFT_MAINT_IDLE_NAPS, SIFT_MAINT_MODE_DYNAMIC, SIFT_MAINT_MODE_LAUNCHER,
    SIFT_SKIP_PREPARED_XACT, fetch_shmem_ptrs, maintenance_reads, my_db_id, my_proc_num,
    my_proc_pid, now_ts, pg_call, server_host_ptr, wal_bytes_now,
};
use crate::crt::worker::{
    sift_worker_queue_enter, sift_worker_queue_tier, sift_worker_should_yield,
};
use crate::maint::pg;
use crate::maint::pg::Request;
use crate::shm::maint::db::{
    sift_maint_db_connected, sift_maint_db_mark_tail_deferred, sift_maint_db_promote_tail_deferred,
    sift_maint_due_soon, sift_maint_next_nap_ms, sift_maint_take_rescan,
};
use crate::shm::maint::kick::{sift_maint_dispatch, sift_maint_kick, sift_maint_worker_handoff};
use crate::shm::maint::snapshot::{
    sift_maint_note_skip, sift_maint_note_unsettled, sift_maint_progress,
};
use crate::shm::maint::types::{
    CMaintClaim, CMaintCursor, CMaintLive, CMaintSlot, CMaintTicket, SIFT_MSTEP_BUSY,
    SIFT_MSTEP_DONE, SIFT_MSTEP_FAILED, SIFT_MSTEP_MORE, SIFT_PHASE_SCAN, SIFT_PHASE_SCOPE_REFRESH,
    SIFT_SLOT_CLAIMED,
};
use crate::shm::manifest_epoch::sift_shm_manifest_invalidate_db;
use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering, fence};
use sift_pg_agg_plan_cold::plan::maint::inspect::{
    SiftMaintHistoryNoteStepArgs, sift_maint_history_note_step, sift_maint_rel_obs_note_run,
    sift_maint_worker_rss_check,
};
use sift_pg_agg_plan_cold::plan::maint::orch_ext::{
    SiftRsSchedLauncherActionArgs, sift_maint_async_enabled, sift_rs_sched_cfg_set_launcher,
    sift_rs_sched_cfg_set_worker, sift_rs_sched_launcher_action,
};
use sift_pg_agg_plan_cold::plan::maint::step::{
    SiftRsMaintAcctSnapshotArgs, sift_maint_step_cap_yielded, sift_maint_step_lock_reset,
    sift_maint_step_lock_yielded, sift_rs_maint_acct_active, sift_rs_maint_acct_begin,
    sift_rs_maint_acct_budget_spent, sift_rs_maint_acct_can_write, sift_rs_maint_acct_end,
    sift_rs_maint_acct_finalize_outcome, sift_rs_maint_acct_note_aux_workers,
    sift_rs_maint_acct_note_cut, sift_rs_maint_acct_note_objects, sift_rs_maint_acct_note_skip,
    sift_rs_maint_acct_note_written, sift_rs_maint_acct_progressed, sift_rs_maint_acct_set_phase,
    sift_rs_maint_acct_set_stage, sift_rs_maint_acct_skip_of, sift_rs_maint_acct_snapshot,
    sift_rs_maint_acct_start_paced, sift_rs_maint_acct_step_bytes, sift_rs_maint_acct_stop_paced,
    sift_rs_maint_classify_unconnected, sift_rs_maint_page_write_cost,
};
/* ---- Step accounting & progress ---- */
fn step_progress(phase: u32) {
    unsafe {
        let (mut done, mut total, mut written, mut objects, mut wal_delta) =
            (0u64, 0u64, 0u64, 0u64, 0u64);
        let mut aux: c_int = 0;
        let _ = sift_rs_maint_acct_snapshot(SiftRsMaintAcctSnapshotArgs {
            cur_wal: wal_bytes_now(),
            phase_out: ptr::null_mut(),
            done_out: &mut done,
            total_out: &mut total,
            written_out: &mut written,
            objects_out: &mut objects,
            wal_delta_out: &mut wal_delta,
            aux_out: &mut aux,
            horizon_out: ptr::null_mut(),
        });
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
        sift_maint_progress(tbl, &claim, phase, done, total, written, &live);
    }
}
fn step_progress_current() {
    let mut phase = 0u32;
    let _ = unsafe {
        sift_rs_maint_acct_snapshot(SiftRsMaintAcctSnapshotArgs {
            cur_wal: wal_bytes_now(),
            phase_out: &mut phase,
            done_out: ptr::null_mut(),
            total_out: ptr::null_mut(),
            written_out: ptr::null_mut(),
            objects_out: ptr::null_mut(),
            wal_delta_out: ptr::null_mut(),
            aux_out: ptr::null_mut(),
            horizon_out: ptr::null_mut(),
        })
    };
    step_progress(phase);
}
pub extern "C" fn sift_maint_stage(phase: u32, done: u64, total: u64) {
    if !sift_rs_maint_acct_set_stage(phase, done, total) {
        return;
    }
    step_progress(phase);
    let is_deriv = RT.with(|r| r.borrow().step_claim.kind == SIFT_MK_DERIVED_REFRESH);
    if done > 0 && is_deriv {
        pg_call(|| {
            let mut a = pg::TestPhaseWait {
                value1: u64::from(phase == SIFT_PHASE_SCOPE_REFRESH as u32),
            };
            a.execute()
        });
    }
}
pub fn sift_maint_set_phase(phase: u32) {
    if sift_rs_maint_acct_set_phase(phase) {
        step_progress(phase);
    }
}
pub extern "C" fn sift_maint_written(bytes: u64) {
    sift_rs_maint_acct_note_written(bytes);
}
pub fn sift_maint_step_note_cut() {
    sift_rs_maint_acct_note_cut();
}
pub fn sift_maint_objects(bytes: u64) {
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
pub extern "C" fn sift_maint_note_tail_deferred(db: u32) {
    let m = sift_maint_table();
    if unsafe { sift_maint_db_mark_tail_deferred(m, db) } {
        let l = unsafe { (*fetch_shmem_ptrs(m)[5].cast::<AtomicU32>()).load(Ordering::Relaxed) };
        if l != 0 {
            if let Some(wake) = unsafe { (*server_host_ptr()).wake } {
                unsafe { wake((l as i32) - 1) };
            }
        }
    }
}
pub extern "C" fn sift_maint_step_begin() -> bool {
    if !sift_rs_maint_acct_begin(wal_bytes_now()) {
        return false;
    }
    sift_maint_step_lock_reset();
    sift_f2_pace_begin();
    true
}
pub extern "C" fn sift_maint_step_end() {
    let mut peak: c_int = 0;
    let was = sift_rs_maint_acct_end(&mut peak);
    if was && maintenance_reads::am_auto_vacuum_worker_process() != 0 {
        pg_call(|| {
            let mut a = pg::Elog25 {
                number1: i64::from(peak),
            };
            a.execute()
        });
    }
    sift_maint_step_lock_reset();
    sift_pacer_reset_options();
}
pub extern "C" fn sift_maint_step_active() -> bool {
    sift_rs_maint_acct_active()
}
pub extern "C" fn sift_maint_step_bytes() -> u64 {
    sift_rs_maint_acct_step_bytes(wal_bytes_now())
}
pub extern "C" fn sift_maint_step_spent(budget: u64) -> bool {
    if !sift_rs_maint_acct_active() {
        return false;
    }
    let cur_wal = wal_bytes_now();
    if sift_rs_maint_acct_budget_spent(budget, cur_wal) {
        return true;
    }
    if sift_maint_step_lock_waiter() {
        return true;
    }
    let is_deriv = RT.with(|r| r.borrow().step_claim.kind == SIFT_MK_DERIVED_REFRESH);
    if is_deriv
        && !sift_maint::step_policy::derived_runtime_yield_amortized(
            sift_rs_maint_acct_step_bytes(cur_wal),
            budget,
        )
    {
        return false;
    }
    sift_maint_step_cap_yield()
        || (sift_rs_maint_acct_progressed() && sift_worker_should_yield(my_db_id()))
}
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
pub extern "C" fn sift_maint_step_can_write_since(
    budget: u64,
    bytes: u64,
    indivisible: bool,
    started: u64,
) -> bool {
    sift_rs_maint_acct_can_write(budget, bytes, indivisible, started, wal_bytes_now(), true)
}
pub fn sift_maint_step_can_reserve_since(
    budget: u64,
    bytes: u64,
    indivisible: bool,
    started: u64,
) -> bool {
    sift_rs_maint_acct_can_write(budget, bytes, indivisible, started, wal_bytes_now(), false)
}
pub unsafe fn sift_maint_page_write_cost(rel: *mut sift_abi::HostRel, pages: u64) -> u64 {
    let needs_wal =
        rel.is_null() || unsafe { maintenance_reads::relation_needs_wal(rel.cast()) } != 0;
    let img = maintenance_reads::blcksz();
    sift_rs_maint_page_write_cost(pages, needs_wal, sift_abi::pg::BLCKSZ as u64, img)
}
pub fn sift_maint_waiting_pace(waiting: bool) {
    let mut phase = 0u32;
    if unsafe {
        sift_rs_maint_acct_snapshot(SiftRsMaintAcctSnapshotArgs {
            cur_wal: wal_bytes_now(),
            phase_out: &mut phase,
            done_out: ptr::null_mut(),
            total_out: ptr::null_mut(),
            written_out: ptr::null_mut(),
            objects_out: ptr::null_mut(),
            wal_delta_out: ptr::null_mut(),
            aux_out: ptr::null_mut(),
            horizon_out: ptr::null_mut(),
        })
    } {
        step_progress(if waiting {
            SIFT_PHASE_WAITING_PACE
        } else {
            phase
        });
    }
}
pub unsafe fn sift_maint_set_cursor(claim: *const CMaintClaim, cursor: *const CMaintCursor) {
    unsafe {
        if !sift_rs_maint_acct_snapshot(SiftRsMaintAcctSnapshotArgs {
            cur_wal: wal_bytes_now(),
            phase_out: ptr::null_mut(),
            done_out: ptr::null_mut(),
            total_out: ptr::null_mut(),
            written_out: ptr::null_mut(),
            objects_out: ptr::null_mut(),
            wal_delta_out: ptr::null_mut(),
            aux_out: ptr::null_mut(),
            horizon_out: ptr::null_mut(),
        }) {
            return;
        }
        let tbl = RT.with(|r| r.borrow().table);
        let p = fetch_shmem_ptrs(tbl);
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
pub fn sift_maint_skip(why: u32) {
    sift_rs_maint_acct_note_skip(why, 0);
}
pub fn sift_maint_skip_until(why: u32, horizon: u64) {
    sift_rs_maint_acct_note_skip(why, horizon);
}
/* ---- Worker & Launcher Main Loops ---- */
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
pub extern "C" fn sift_rs_maint_launcher_exit_cb() {
    let tbl = RT.with(|r| r.borrow().table);
    if !tbl.is_null() {
        unsafe { (*fetch_shmem_ptrs(tbl)[5].cast::<AtomicU32>()).store(0, Ordering::Relaxed) };
    }
}
pub unsafe extern "C" fn sift_rs_maint_paced_step(
    claim: *const CMaintClaim,
    arg: *mut c_void,
) -> u32 {
    unsafe {
        let mut r = SIFT_MSTEP_DONE;
        pg_call(|| {
            let c = *claim;
            let tbl = RT.with(|rt| rt.borrow().table);
            let pid = my_proc_pid();
            if maintenance_reads::transaction_in_progress(c.prepared_xid) != 0 {
                sift_maint_note_skip(tbl, &*claim, pid, SIFT_SKIP_PREPARED_XACT, 0);
                r = SIFT_MSTEP_BUSY;
                return Ok(());
            }
            if c.kind == SIFT_MK_DERIVED_REFRESH
                && maintenance_reads::transaction_aborted(c.prepared_xid) != 0
            {
                r = SIFT_MSTEP_DONE;
                return Ok(());
            }
            let start = now_ts();
            sift_worker_queue_tier(c.tier as i32);
            sift_pacer_queue_relation(c.rel);
            let _ = sift_maint_step_begin();
            let (worker_id, stepper) = RT.with(|rt| {
                let mut s = rt.borrow_mut();
                s.step_claim = c;
                (i32::from(s.worker_ticket.worker), s.stepper)
            });
            sift_rs_maint_acct_start_paced(start);
            sift_maint_crash_begin(worker_id, claim);
            sift_maint_stage(u32::from(SIFT_PHASE_SCAN), 0, 0);
            let mut sa = pg::SiftMaintStepFn {
                arg0: (stepper.cast_mut()).cast(),
                arg1: (claim.cast_mut()).cast(),
                arg2: (arg).cast(),
                ..Default::default()
            };
            sa.execute()?;
            r = sa.value1 as u32;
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
            let _ = sift_rs_maint_acct_snapshot(SiftRsMaintAcctSnapshotArgs {
                cur_wal: wal_bytes_now(),
                phase_out: &mut phase,
                done_out: ptr::null_mut(),
                total_out: ptr::null_mut(),
                written_out: &mut written,
                objects_out: ptr::null_mut(),
                wal_delta_out: &mut wal_delta,
                aux_out: ptr::null_mut(),
                horizon_out: &mut horizon,
            });
            step_progress(phase);
            if c.kind != SIFT_MK_DERIVED_REFRESH {
                if written > 0 && (r == SIFT_MSTEP_DONE || r == SIFT_MSTEP_MORE) {
                    let dur = ((now_ts() - start) / 1000).max(0) as u64;
                    sift_maint_rel_obs_note_run(c.db, c.rel, written, dur, 0, 0, SIFT_DTRIG_NONE);
                }
                sift_maint_history_note_step(SiftMaintHistoryNoteStepArgs {
                    db: c.db,
                    rel: c.rel,
                    kind: c.kind,
                    tier: c.tier,
                    step: r,
                    trigger: SIFT_DTRIG_NONE,
                    flags: 0,
                    started_at: start,
                    bytes_written: written as i64,
                    wal_bytes: wal_delta as i64,
                    blocks_before: 0,
                    blocks_after: 0,
                    shrink_blocked: 0,
                    sqlstate: 0,
                });
            }
            sift_maint_step_end();
            let _ =
                sift_rs_maint_acct_stop_paced(ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
            sift_maint_note_skip(tbl, &*claim, pid, sift_rs_maint_acct_skip_of(r), 0);
            if horizon != 0 {
                sift_maint_note_unsettled(tbl, &*claim, pid, horizon);
            }
            let _ = sift_maint_worker_rss_check(tbl, ptr::null_mut());
            Ok(())
        });
        r
    }
}
pub unsafe extern "C" fn sift_rs_maint_run_catch_cb(
    m: *mut sift_abi::HostMaintTable,
    ed: *const c_void,
) {
    unsafe {
        let (mut started_at, mut written, mut wal_at) = (0i64, 0u64, 0u64);
        let was_stepping =
            sift_rs_maint_acct_stop_paced(&mut started_at, &mut written, &mut wal_at);
        let (wid, claim) = RT.with(|r| {
            let s = r.borrow();
            (i32::from(s.worker_ticket.worker), s.step_claim)
        });
        sift_maint_crash_end(wid);
        sift_maint_step_end();
        sift_f2_pace_reset();
        let mut ei = [0u64; 3];
        let _ = maintenance_reads::sqlerrcode(ed, ei.as_mut_ptr().cast());
        if was_stepping {
            let wd = wal_bytes_now().saturating_sub(wal_at);
            sift_maint_history_note_step(SiftMaintHistoryNoteStepArgs {
                db: claim.db,
                rel: claim.rel,
                kind: claim.kind,
                tier: claim.tier,
                step: SIFT_MSTEP_FAILED,
                trigger: SIFT_DTRIG_NONE,
                flags: 0,
                started_at,
                bytes_written: written as i64,
                wal_bytes: wd as i64,
                blocks_before: 0,
                blocks_after: 0,
                shrink_blocked: 0,
                sqlstate: ei[0] as u32,
            });
        }
        if sift_maint_handle_step_error(
            m,
            server_host_ptr(),
            &claim,
            my_proc_pid(),
            was_stepping,
            ed,
        ) {
            pg_call(|| {
                let mut fa = pg::MaintStepFailed {
                    arg0: ((&raw const claim).cast_mut()).cast(),
                    arg1: (ed.cast_mut()).cast(),
                    number1: 0,
                };
                fa.execute()
            });
        }
        let _ = sift_maint_worker_rss_check(m, ptr::null_mut());
    }
}
fn nap_ms(ms: i64) -> bool {
    let mut timed_out = false;
    pg_call(|| {
        let mut a = pg::WaitEvent {
            number1: ms,
            value0: 0,
            ..Default::default()
        };
        a.execute()?;
        timed_out = a.value1 != 0;
        Ok(())
    });
    timed_out
}
pub extern "C" fn sift_rs_maint_sched_worker_main(db: u32) {
    unsafe {
        let extra = maintenance_reads::bgw_extra().cast::<CMaintTicket>();
        let mut ticket = *extra;
        RT.with(|r| {
            let mut s = r.borrow_mut();
            s.worker_ticket = ticket;
            s.worker_db = db;
        });
        sift_rs_sched_cfg_set_worker(db, ticket.session_launched != 0);
        let _ = maintenance_reads::sched_setscheduler();
        let m = init_bgw_signals_and_table(0);
        if m.is_null() {
            return;
        }
        pg_call(|| {
            let mut ea = pg::ShmRegisterBeforeExit { number1: 1 };
            ea.execute()?;
            let mut ca = pg::ShmExitAfterConnect {
                value1: u64::from(db),
            };
            ca.execute()
        });
        RT.with(|r| r.borrow_mut().worker_connected = true);
        sift_worker_queue_enter();
        sift_maint_db_connected(m, db);
        if !sift_maint_worker_started(m, ticket, db, my_proc_pid(), my_proc_num()) {
            let _ = maintenance_reads::proc_exit(0);
            return;
        }
        let lreg = RT.with(|r| r.borrow().launcher_registered);
        let host = server_host_ptr();
        let p = fetch_shmem_ptrs(m);
        let (mut idle, mut worked, mut rescan_only): (c_int, bool, bool) = (0, false, false);
        while sift_maint_async_enabled() {
            let _ = maintenance_reads::reset_latch();
            let _ = reload_config();
            let pid = my_proc_pid();
            let w = i32::from(ticket.worker);
            if !sift_maint_async_enabled()
                || sift_maint_worker_retire_excess(m, w, pid)
                || (sift_pacer_throttled(db) && sift_maint_worker_retire_throttled(m, w, pid))
            {
                break;
            }
            let mut yielded = false;
            let mut ran: c_int = 0;
            pg_call(|| {
                let mut ra = pg::MaintRun {
                    arg0: m.cast(),
                    arg1: (&raw mut yielded).cast(),
                    value1: u64::from(db),
                    ..Default::default()
                };
                ra.execute()?;
                ran = ra.number1 as i32;
                Ok(())
            });
            sift_pacer_queue_relation(0);
            let _ = reload_config();
            if !sift_maint_async_enabled()
                || sift_maint_worker_retire_excess(m, w, pid)
                || (sift_pacer_throttled(db) && sift_maint_worker_retire_throttled(m, w, pid))
            {
                break;
            }
            if *p[34].cast::<bool>() && !sift_maint_standby_blocks_tail() {
                sift_maint_db_promote_tail_deferred(m);
            }
            if ran > 0 || sift_maint_due_soon(m, host, db) {
                worked |= ran > 0;
                rescan_only = false;
                idle = 0;
            } else if sift_maint_take_rescan(m, db) {
                pg_call(|| {
                    let mut ra = pg::MaintStepFailed {
                        number1: 1,
                        ..Default::default()
                    };
                    ra.execute()
                });
                rescan_only = !worked;
                idle = 0;
                continue;
            }
            if lreg {
                sift_maint_reap_due(m, host, now_ts());
            }
            if (idle >= SIFT_MAINT_IDLE_NAPS || yielded || rescan_only)
                && (lreg
                    || sift_maint_worker_handoff(
                        m,
                        host,
                        &mut ticket,
                        db,
                        pid,
                        my_proc_num(),
                        yielded,
                    ))
            {
                RT.with(|r| r.borrow_mut().worker_ticket = ticket);
                if !lreg && !sift_maint_idle(m) {
                    sift_maint_dispatch(
                        m,
                        host,
                        SIFT_MAINT_MODE_DYNAMIC,
                        if yielded { db } else { 0 },
                    );
                }
                break;
            }
            if !lreg && !sift_maint_idle(m) {
                sift_maint_dispatch(m, host, SIFT_MAINT_MODE_DYNAMIC, db);
            }
            if ran == 0 {
                let mut ti = [0u64; 6];
                let _ = maintenance_reads::strstr(m.cast(), ti.as_mut_ptr().cast());
                if ti[5] != 0 {
                    let _ = maintenance_reads::pg_atomic_fetch_add_u64(m.cast());
                }
                if !sift_maint_async_enabled() {
                    break;
                }
                let nm = i64::from(*p[6].cast::<u32>());
                let wait = sift_maint_next_nap_ms(m, host, db, nm);
                if nap_ms(wait) {
                    sift_f2_pace_reset();
                    if wait >= nm {
                        idle += 1;
                    }
                } else {
                    sift_f2_pace_reset();
                }
            }
        }
        let _ = maintenance_reads::proc_exit(0);
    }
}
pub fn sift_maint_launcher_register() {
    RT.with(|r| r.borrow_mut().launcher_registered = true);
    sift_rs_sched_cfg_set_launcher(true);
    pg_call(|| {
        let mut a = pg::DsmCodeId {
            arg0: (c"sift_maint_sched_launcher_main".as_ptr().cast_mut()).cast(),
            arg1: (c"sift maintenance launcher".as_ptr().cast_mut()).cast(),
            arg2: (c"sift maintenance launcher".as_ptr().cast_mut()).cast(),
            value0: 0,
            ..Default::default()
        };
        a.execute()
    });
}
fn spawn_startup_rescan(m: *mut sift_abi::HostMaintTable) {
    unsafe {
        let async_on = RT.with(|r| r.borrow().async_on);
        if async_on && !sift_maint_worker_starts_blocked(m) {
            let _ = sift_maint_spawn_dynamic(
                c"sift_maint_startup_rescan_main".as_ptr(),
                c"sift maintenance startup rescan".as_ptr(),
                c"sift maintenance".as_ptr(),
                0,
                ptr::null(),
            );
        }
    }
}
pub extern "C" fn sift_rs_maint_sched_launcher_main() {
    unsafe {
        pg_call(|| {
            let mut a = pg::Pqsignal { number1: 1 };
            a.execute()
        });
        let m = sift_maint_table();
        if m.is_null() {
            let _ = maintenance_reads::proc_exit(0);
            return;
        }
        let p = fetch_shmem_ptrs(m);
        let init_async = RT.with(|r| r.borrow().async_on);
        (*p[72].cast::<AtomicU32>()).store(u32::from(init_async), Ordering::Relaxed);
        (*p[5].cast::<AtomicU32>()).store((my_proc_num() + 1) as u32, Ordering::Relaxed);
        pg_call(|| {
            let mut ea = pg::ShmRegisterBeforeExit { number1: 2 };
            ea.execute()
        });
        spawn_startup_rescan(m);
        let mut cleared_gen = 0u32;
        let host = server_host_ptr();
        loop {
            let prev_async = RT.with(|r| r.borrow().async_on);
            let _ = maintenance_reads::reset_latch();
            if reload_config() {
                let cur_async = RT.with(|r| r.borrow().async_on);
                (*p[72].cast::<AtomicU32>()).store(u32::from(cur_async), Ordering::Relaxed);
                if !prev_async && cur_async {
                    spawn_startup_rescan(m);
                } else if prev_async && !cur_async {
                    cleared_gen = (*p[73].cast::<AtomicU32>()).load(Ordering::Relaxed);
                }
            }
            sift_standby_horizon_heartbeat();
            if *p[34].cast::<bool>() && !sift_maint_standby_blocks_tail() {
                sift_maint_db_promote_tail_deferred(m);
            }
            let (sgen, tail_def, nm) = {
                let g = (*p[73].cast::<AtomicU32>()).load(Ordering::Acquire);
                fence(Ordering::Acquire);
                (g, *p[34].cast::<bool>(), i64::from(*p[6].cast::<u32>()))
            };
            let idle = sift_maint_idle(m);
            if idle {
                cleared_gen = sgen;
            }
            let mut nap = 0i64;
            let cur_async = RT.with(|r| r.borrow().async_on);
            let action = sift_rs_sched_launcher_action(SiftRsSchedLauncherActionArgs {
                starts_blocked: sift_maint_worker_starts_blocked(m),
                async_on: cur_async,
                sgen,
                cleared_gen,
                table_idle: idle,
                tail_deferred: tail_def,
                horizon_streaming: sift_standby_horizon_streaming(),
                horizon_watchable: sift_standby_horizon_watchable(),
                naptime_ms: nm,
                nap_ms_out: &mut nap,
            });
            if action == 0 {
                let _ = nap_ms(-1);
                continue;
            }
            if action == 1 {
                let _ = nap_ms(nap);
                continue;
            }
            while sift_maint_kick(m, host) == SIFT_KICK_SPAWNED {}
            let _ = nap_ms(nap);
        }
    }
}
#[repr(C)]
#[derive(Debug)]
pub struct SiftFnTbl19C([*const c_void; 5]);
unsafe impl Sync for SiftFnTbl19C {}
#[unsafe(no_mangle)]
pub static sift_fn_tbl_19_runtime_loops: SiftFnTbl19C = SiftFnTbl19C([
    sift_rs_maint_worker_exit_cb as *const c_void,
    sift_rs_maint_launcher_exit_cb as *const c_void,
    sift_rs_maint_run_catch_cb as *const c_void,
    sift_rs_maint_sched_worker_main as *const c_void,
    sift_rs_maint_sched_launcher_main as *const c_void,
]);
