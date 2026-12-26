//! Extended maintenance orchestration FFI exports (`f1_step`, `vacuum_merge`, and `sched_pg.c` cfg/launcher).

use crate::plan::maint::orch::SIFT_JOB_MERGE;
use crate::plan::maint::orch::SIFT_JOB_PROMOTE;
use core::cell::RefCell;
use core::ffi::{c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_maint::orch::{
    LauncherAction, MaintServerCfg, SIFT_STEP_IDLE, VacMergeAction, count_sealed_kinds,
    eval_launcher_round, eval_vacuum_merge_step, f1_step_should_defer, room_segments_threshold,
};
use sift_maint::types::MaintMode;

use crate::ffi_guard;
use crate::guard::{host_try, opt_slice};
use crate::hooks::{
    host_check_interrupts_try as sift_maint_host_check_interrupts_try,
    host_claim_wait_try as sift_maint_host_claim_wait_try,
    host_merge_next_try as sift_maint_host_merge_next_try, host_now_us as sift_maint_host_now_us,
    host_schedule_f1_retry_try as sift_maint_host_schedule_f1_retry_try,
    host_vac_budget_try as sift_maint_host_vac_budget_try,
    host_vac_ops_flags as sift_maint_host_vac_ops_flags,
    host_vac_say_deferred_try as sift_maint_host_vac_say_deferred_try,
    host_worker_ok_try as sift_maint_host_worker_ok_try,
};
use crate::plan::maint::orch::{
    maint_written_bytes, read_dir_snap_info, sift_rs_mops_merge_step, sift_rs_mops_promote,
};
use sift_pg_base::abi::engine::CSiftSegEntry;

use crate::plan::consts::SIFT_MSTEP_DEFERRED_INT as SIFT_MSTEP_DEFERRED;
use crate::plan::consts::SIFT_MSTEP_DONE_INT as SIFT_MSTEP_DONE;
use crate::plan::consts::SIFT_MSTEP_MORE_INT as SIFT_MSTEP_MORE;
use sift_abi::engine::SIFT_GOAL_VACUUM;

thread_local! {
    static SERVER_CFG: RefCell<MaintServerCfg> = const { RefCell::new(MaintServerCfg::new()) };
}

/// FFI entrypoint for `sift_mops_f1_step`.
///
/// # Safety
/// `ops`, `index`, `errctx_buf`, `out`, `err` must be valid.
pub unsafe extern "C" fn sift_rs_mops_f1_step(
    ops: *const c_void,
    index: *mut c_void,
    errctx_buf: *mut c_void,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let began = sift_maint_host_now_us();
        // SAFETY: reads directory snapshot summary.
        let snap = unsafe { read_dir_snap_info(index)? };
        let backoff_active = if snap.nsealed > 0 {
            snap.in_p0
        } else {
            snap.in_bo
        };
        if f1_step_should_defer(snap.flags, backoff_active) {
            host_try(|eb| {
                // SAFETY: schedules deferred F1 retry.
                unsafe { sift_maint_host_schedule_f1_retry_try(index, snap.retry_at, eb) }
            })?;
            // SAFETY: `out` is writable.
            if let Some(o) = unsafe { out.as_mut() } {
                *o = SIFT_MSTEP_DEFERRED;
            }
            return Ok(());
        }
        let mut promoted = 0;
        host_try(|eb| {
            // SAFETY: promotes up to 1 sealed segment.
            unsafe { sift_rs_mops_promote(ops, index, false, 1, errctx_buf, &mut promoted, eb) }
        })?;
        if promoted > 0 {
            host_try(|eb| {
                // SAFETY: records worker success for promote.
                unsafe { sift_maint_host_worker_ok_try(index, SIFT_JOB_PROMOTE, began, eb) }
            })?;
            // SAFETY: `out` is writable.
            if let Some(o) = unsafe { out.as_mut() } {
                *o = SIFT_MSTEP_MORE;
            }
            return Ok(());
        }
        let mut merged = false;
        host_try(|eb| {
            // SAFETY: runs one merge step.
            unsafe { sift_rs_mops_merge_step(ops, index, false, errctx_buf, &mut merged, eb) }
        })?;
        if merged {
            host_try(|eb| {
                // SAFETY: records worker success for merge.
                unsafe { sift_maint_host_worker_ok_try(index, SIFT_JOB_MERGE, began, eb) }
            })?;
            // SAFETY: `out` is writable.
            if let Some(o) = unsafe { out.as_mut() } {
                *o = SIFT_MSTEP_MORE;
            }
            return Ok(());
        }
        // SAFETY: `out` is writable.
        if let Some(o) = unsafe { out.as_mut() } {
            *o = SIFT_MSTEP_DONE;
        }
        Ok(())
    })
}

/// FFI entrypoint for `vacuum_merge` in `src/core/maint/vacuum.c`.
///
/// # Safety
/// `ops`, `index`, `deferred_out`, `err` must be valid.
pub unsafe fn sift_rs_maint_vacuum_merge(
    ops: *const c_void,
    index: *mut c_void,
    message_level: c_int,
    deferred_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let start = maint_written_bytes();
        let mut limit = 0u64;
        host_try(|eb| {
            // SAFETY: queries VACUUM rewrite budget.
            unsafe { sift_maint_host_vac_budget_try(&mut limit, eb) }
        })?;
        let (mut to_fixed, mut has_budget) = (false, false);
        // SAFETY: reads `ops->vacuum_to_fixed_point` and `ops->vacuum_budget`.
        unsafe { sift_maint_host_vac_ops_flags(ops, &mut to_fixed, &mut has_budget) };
        let mut deferred = false;
        loop {
            let mut busy = 0u64;
            let mut r = SIFT_STEP_IDLE;
            host_try(|eb| {
                // SAFETY: runs one VACUUM merge step.
                unsafe {
                    sift_maint_host_merge_next_try(
                        ops,
                        index,
                        false,
                        SIFT_GOAL_VACUUM,
                        false,
                        &mut busy,
                        &mut r,
                        eb,
                    )
                }
            })?;
            host_try(|eb| {
                // SAFETY: checks interrupts.
                unsafe { sift_maint_host_check_interrupts_try(eb) }
            })?;
            let written = maint_written_bytes().saturating_sub(start);
            match eval_vacuum_merge_step(r, busy, to_fixed, has_budget, written, limit) {
                VacMergeAction::WaitClaim(sgen) => {
                    host_try(|eb| {
                        // SAFETY: waits for concurrent segment claim.
                        unsafe { sift_maint_host_claim_wait_try(index, sgen, eb) }
                    })?;
                }
                VacMergeAction::Continue => {}
                VacMergeAction::StopDone => break,
                VacMergeAction::StopDeferred(w) => {
                    host_try(|eb| {
                        // SAFETY: emits VACUUM deferred message.
                        unsafe { sift_maint_host_vac_say_deferred_try(message_level, w, eb) }
                    })?;
                    deferred = true;
                    break;
                }
            }
        }
        // SAFETY: `deferred_out` is writable.
        if let Some(o) = unsafe { deferred_out.as_mut() } {
            *o = deferred;
        }
        Ok(())
    })
}

/// Counts sealed segments and computes room threshold for C snapshot readers.
///
/// # Safety
/// `segs` must hold `nsegs` readable `CSiftSegEntry` elements.
pub unsafe fn sift_rs_maint_count_sealed(segs: *const CSiftSegEntry, nsegs: c_int) -> c_int {
    // SAFETY: `segs` holds `nsegs` readable entries.
    let sl = unsafe { opt_slice(segs, nsegs.max(0) as usize) };
    count_sealed_kinds(sl.iter().map(|s| s.kind))
}

/// Computes `room_segments` threshold from `dir_cap` and optional `sift_test_room_segments`.
pub fn sift_rs_maint_room_segments(dir_cap: c_int, test_room: c_int) -> c_int {
    room_segments_threshold(dir_cap, test_room)
}

/* ---- Server scheduler configuration & launcher policy (`sched_pg.c`) ---- */

pub fn sift_rs_sched_cfg_set(async_on: bool, max_workers: c_int, naptime_ms: c_int) {
    SERVER_CFG.with(|c| {
        let mut cfg = c.borrow_mut();
        cfg.async_on = async_on;
        cfg.max_workers = max_workers;
        cfg.naptime_ms = naptime_ms;
    });
}

pub fn sift_rs_sched_cfg_set_launcher(registered: bool) {
    SERVER_CFG.with(|c| c.borrow_mut().launcher_registered = registered);
}

pub fn sift_rs_sched_cfg_set_worker(db: u32, session_launched: bool) {
    SERVER_CFG.with(|c| {
        let mut cfg = c.borrow_mut();
        cfg.worker_db = db;
        cfg.session_launched = session_launched;
    });
}

pub fn sift_maint_launcher_preloaded() -> bool {
    SERVER_CFG.with(|c| c.borrow().launcher_registered)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_workers_disabled() -> bool {
    SERVER_CFG.with(|c| c.borrow().workers_disabled())
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_async_enabled() -> bool {
    SERVER_CFG.with(|c| c.borrow().async_enabled())
}

pub fn sift_rs_sched_effective_cap(
    configured: c_int,
    max_worker_processes: c_int,
    other_bgworkers: c_int,
    legacy_workers: c_int,
) -> c_int {
    let cap =
        crate::hooks::sift_maint_effective_max(configured, max_worker_processes, other_bgworkers);
    MaintServerCfg::clamp_legacy_cap(cap, configured, legacy_workers)
}

pub fn sift_rs_sched_should_yield_early(
    has_table: bool,
    active_workers: u32,
    table_max_workers: u32,
    worker_slot: u32,
    throttled: bool,
    has_earlier: bool,
) -> bool {
    SERVER_CFG.with(|c| {
        c.borrow().must_yield_before_pacer(
            has_table,
            active_workers,
            table_max_workers,
            worker_slot,
            throttled,
            has_earlier,
        )
    })
}

/// Evaluates launcher round action: returns `0` = sleep_until_woken, `1` = nap(`*nap_ms`), `2` = kick+nap(`*nap_ms`).
///
/// # Safety
/// `nap_ms_out` must be writable when non-null.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_sched_launcher_action(
    starts_blocked: bool,
    async_on: bool,
    sgen: u32,
    cleared_gen: u32,
    table_idle: bool,
    tail_deferred: bool,
    horizon_streaming: bool,
    horizon_watchable: bool,
    naptime_ms: i64,
    nap_ms_out: *mut i64,
) -> c_int {
    match eval_launcher_round(
        starts_blocked,
        async_on,
        sgen,
        cleared_gen,
        table_idle,
        tail_deferred,
        horizon_streaming,
        horizon_watchable,
        naptime_ms,
    ) {
        LauncherAction::SleepUntilWoken => 0,
        LauncherAction::NapMs(ms) => {
            // SAFETY: `nap_ms_out` is writable when non-null.
            if let Some(o) = unsafe { nap_ms_out.as_mut() } {
                *o = ms;
            }
            1
        }
        LauncherAction::KickAndNapMs(ms) => {
            // SAFETY: `nap_ms_out` is writable when non-null.
            if let Some(o) = unsafe { nap_ms_out.as_mut() } {
                *o = ms;
            }
            2
        }
    }
}

/// Evaluates whether a dynamic enqueue should dispatch.
pub fn sift_rs_sched_should_dispatch_enq(
    mode: c_int,
    coalesced: bool,
    session_bumped: bool,
) -> bool {
    let m = match mode {
        1 => MaintMode::Local,
        2 => MaintMode::Dynamic,
        3 => MaintMode::Launcher,
        _ => MaintMode::Off,
    };
    MaintServerCfg::should_dispatch_after_enqueue(m, coalesced, session_bumped)
}
