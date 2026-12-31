use super::pace_crash::{
    sift_maint_crash_clear_count, sift_maint_crash_quarantine_reason, sift_maint_standby_blocks_tail,
    sift_maint_sync_standby_lag,
};
use super::pacer::{sift_maint_worker_options, sift_pacer_cold_ready, sift_pacer_defer_db, sift_pacer_note_lock_yield};
use super::runtime::{RT, sift_maint_note_tail_deferred, sift_maint_skip, sift_maint_step_active, sift_maint_table};
use super::table::Table;
use super::{
    ROW_EXCLUSIVE_LOCK, SHARE_UPDATE_EXCLUSIVE_LOCK, SIFT_FORMAT_MAJOR, SIFT_SKIP_CAP_REACHED, SIFT_SKIP_ERROR,
    SIFT_SKIP_LOCK_BUSY, SIFT_SKIP_PACER_OLTP, SIFT_SKIP_PAUSED, SIFT_SKIP_QUARANTINED, SIFT_SKIP_STANDBY_LAG,
    SIFT_SKIP_STANDBY_STREAM, SIFT_STANDBY_DEFER_LAG, maintenance_reads, my_db_id, my_proc_pid, now_ts, pg_call,
    sift_am_oid_is_derived, sift_damage_caught, wal_bytes_now,
};
pub(super) use crate::abi::consts::SIFT_GOAL_ANY;
use crate::crt::worker::{sift_worker_in_queue, sift_worker_tier};
use crate::maint::pg;
use core::cell::Cell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_host::pg_consts::{
    SIFT_MK_DERIVED_REFRESH, SIFT_MK_QUARANTINE_MARK, SIFT_MSTEP_BUSY, SIFT_MSTEP_DEFERRED, SIFT_MSTEP_DONE,
    SIFT_MSTEP_GONE, SIFT_MSTEP_MORE,
};
use sift_maint::sched::request::{CMaintClaim, TIER_P2};
use sift_maint::shm_defer::{SIFT_MK_BM25_MERGE, SIFT_MK_TAIL_SHRINK};
use sift_pg_agg_plan_cold::plan::maint::entry::{
    sift_index_quarantined, sift_mops_f1_step, sift_mops_of, sift_quarantine_for_crash, sift_quarantine_mark,
};
use sift_pg_agg_plan_cold::plan::maint::orch_ext::sift_maint_async_enabled;
use sift_pg_agg_plan_cold::plan::maint::step::{
    sift_maint_step_cap_yielded, sift_maint_step_lock_yielded, sift_rs_maint_classify_pg_error,
    sift_rs_maint_step_cold_paced, sift_rs_maint_step_set_cap_yielded, sift_rs_maint_step_set_cold_admitted,
    sift_rs_maint_step_set_lock_yielded, sift_rs_maint_step_uses_row_excl, sift_rs_maint_step_watch_add,
    sift_rs_maint_step_watch_list,
};
use sift_pg_sys::pg::BackendType;
sift_pg_base::pg_backend_local! {
    pub(super) static VAC_HOOKED: Cell<bool> = const { Cell::new(false) };
    pub(super) static DRAIN_HOOKED: Cell<bool> = const { Cell::new(false) };
}
/* ---- 1. Step Execution ---- */
fn cold_admit(c: &CMaintClaim) -> bool {
    if sift_pacer_defer_db(c.db, c.tier, c.rel) {
        sift_maint_skip(SIFT_SKIP_PACER_OLTP);
        return false;
    }
    sift_rs_maint_step_set_cold_admitted(true);
    true
}
pub fn sift_maint_step_watch_rel(relid: u32) {
    if sift_maint_step_active() && relid != 0 {
        sift_rs_maint_step_watch_add(relid);
    }
}
pub extern "C" fn sift_maint_step_lock_waiter() -> bool {
    unsafe {
        if !sift_maint_step_active() {
            return false;
        }
        if sift_maint_step_lock_yielded() {
            return true;
        }
        if maintenance_reads::config_reload_pending() != 0
            && maintenance_reads::my_backend_type() == BackendType::B_BG_WORKER
        {
            if maintenance_reads::is_in_parallel_mode() {
                sift_maint_skip(SIFT_SKIP_PAUSED);
                sift_rs_maint_step_set_lock_yielded(true);
                return true;
            }
            pg_call(|| pg::process_config_file(false));
        }
        if sift_worker_in_queue() && !sift_maint_async_enabled() {
            sift_maint_skip(SIFT_SKIP_PAUSED);
            sift_rs_maint_step_set_lock_yielded(true);
            return true;
        }
        let mut rels = [0u32; 3];
        let nrels = sift_rs_maint_step_watch_list(rels.as_mut_ptr()) as usize;
        let db = my_db_id();
        for &r in rels.iter().take(nrels) {
            let mut waited_for = false;
            pg_call(|| {
                waited_for = maintenance_reads::is_lock_waited_for(db, r)?;
                Ok(())
            });
            if waited_for {
                sift_maint_skip(SIFT_SKIP_LOCK_BUSY);
                sift_rs_maint_step_set_lock_yielded(true);
                sift_pacer_note_lock_yield(r);
                return true;
            }
            if sift_worker_in_queue() && sift_maint_table().is_some_and(|table| table.read().rel_held(db, r)) {
                sift_maint_skip(SIFT_SKIP_PAUSED);
                sift_rs_maint_step_set_lock_yielded(true);
                return true;
            }
        }
        false
    }
}
pub fn sift_maint_step_cap_yield() -> bool {
    if !sift_maint_step_active() {
        return false;
    }
    if sift_maint_step_cap_yielded() {
        return true;
    }
    let Some(table) = sift_maint_table() else { return false };
    let is_deriv = RT.with(|r| r.borrow().step_claim.kind == SIFT_MK_DERIVED_REFRESH);
    let progressed = sift_pg_agg_plan_cold::plan::maint::step::sift_rs_maint_acct_progressed();
    let mut waits = table.interrupts(sift_worker_tier() as u32, progressed);
    if waits && is_deriv {
        let (max_workers, urgent, refreshes) = table.read().claimed_now();
        waits = sift_maint::step_policy::derived_should_cap_yield_for_p0(
            max_workers,
            maintenance_reads::max_derived_workers() as u32,
            urgent,
            refreshes,
        );
    }
    if waits {
        pg_call(|| unsafe {
            pg::damage_or_log(c"sift maint step yields to due P0 work".as_ptr(), ptr::null(), 7, 0, 0, 0, 0, 0, 0)
        });
        if !sift_maint_step_lock_yielded() {
            sift_maint_skip(SIFT_SKIP_CAP_REACHED);
        }
        sift_rs_maint_step_set_cap_yielded(true);
        return true;
    }
    false
}
pub fn sift_maint_step_lock(kind: u32, part_id: u64) -> c_int {
    if sift_rs_maint_step_uses_row_excl(kind, part_id) {
        ROW_EXCLUSIVE_LOCK as i32
    } else {
        SHARE_UPDATE_EXCLUSIVE_LOCK
    }
}
pub unsafe extern "C" fn sift_maint_relation_step(rel: *mut sift_abi::HostRel, claim: *const CMaintClaim) -> u32 {
    unsafe {
        let c = *claim;
        if c.kind == SIFT_MK_QUARANTINE_MARK {
            let mut reason: [c_char; 128] = [0; 128];
            if sift_maint_crash_quarantine_reason(c.db, c.rel, reason.as_mut_ptr(), reason.len()) {
                sift_quarantine_for_crash(rel, reason.as_ptr());
                sift_maint_crash_clear_count(c.db, c.rel);
            } else {
                sift_quarantine_mark(rel);
            }
            return SIFT_MSTEP_DONE;
        }
        if sift_index_quarantined(rel) {
            sift_maint_skip(SIFT_SKIP_QUARANTINED);
            return SIFT_MSTEP_DONE;
        }
        let mut ti = [ptr::null_mut::<c_void>(); 6];
        let _ = maintenance_reads::strstr(ptr::null(), ti.as_mut_ptr().cast());
        let crash_nm = ti[2].cast::<c_char>();
        if !crash_nm.is_null() {
            let cs = CStr::from_ptr(crash_nm).to_bytes();
            let rn = maintenance_reads::relation_get_relation_name(rel);
            if !cs.is_empty() && cs == sift_pg_base::cstr::cstr_bytes(rn) {
                std::process::abort();
            }
        }
        let mut out = SIFT_MSTEP_DONE;
        pg_call(|| {
            if c.kind == SIFT_MK_BM25_MERGE {
                let ops = sift_mops_of(rel);
                let mut is_ok = false;
                if !ops.is_null() {
                    is_ok = pg::is_index(ops.cast(), rel)?;
                }
                if !is_ok {
                    return Err(super::err_wrong_index(rel.cast(), "is not an index that is merged in the background"));
                }
                // SAFETY: `rel` is a valid open `Relation`; runs inside `PG_TRY`.
                let major =
                    sift_pg_base::pg::pg_try_call(|| crate::crt::host::io_meta::sift_meta_peek_format(rel).major)?;
                if u32::from(major) == SIFT_FORMAT_MAJOR {
                    out = sift_mops_f1_step(ops.cast(), rel);
                }
                return Ok(());
            }
            let derived = sift_am_oid_is_derived(maintenance_reads::relation_access_method(rel) as u32);
            out = if c.kind == SIFT_MK_TAIL_SHRINK && derived {
                pg::derived_reclaim(rel.cast(), crate::ffi_ptr(claim))? as u32
            } else {
                // SAFETY: `rel` and `claim` are valid; runs inside `PG_TRY`.
                sift_pg_base::pg::pg_try_call(|| crate::crt::host::io_meta::sift_maint_storage_step(rel, claim.cast()))?
                    as u32
            };
            Ok(())
        });
        out
    }
}
fn lock_claim_relations(c: &CMaintClaim) -> Result<bool, sift_host::SiftError> {
    let (ok, heap) = pg::index_get_relation(i64::from(sift_maint_step_lock(c.kind, c.part_id)), c.rel)?;
    if ok {
        sift_maint_step_watch_rel(heap);
        sift_maint_step_watch_rel(c.rel);
        return Ok(true);
    }
    Ok(false)
}
pub(super) fn sift_maint_step(claim: &CMaintClaim) -> u32 {
    unsafe {
        let c = *claim;
        if sift_maint_table().is_some_and(|table| table.read().rel_held(c.db, c.rel)) {
            sift_maint_skip(SIFT_SKIP_PAUSED);
            return SIFT_MSTEP_BUSY;
        }
        if c.kind == SIFT_MK_TAIL_SHRINK && sift_maint_standby_blocks_tail() {
            sift_maint_note_tail_deferred(c.db);
            sift_maint_skip(SIFT_SKIP_STANDBY_STREAM);
            return SIFT_MSTEP_DONE;
        }
        let cold = sift_rs_maint_step_cold_paced(c.tier, c.first_due, now_ts());
        sift_rs_maint_step_set_cold_admitted(c.tier >= TIER_P2 && !cold);
        if cold {
            let mut lag = 0u64;
            if sift_maint_sync_standby_lag(&mut lag) && lag >= SIFT_STANDBY_DEFER_LAG {
                sift_maint_skip(SIFT_SKIP_STANDBY_LAG);
                return SIFT_MSTEP_DEFERRED;
            }
            if !sift_pacer_cold_ready(c.db, c.tier, c.rel) {
                sift_maint_skip(SIFT_SKIP_PACER_OLTP);
                return SIFT_MSTEP_DEFERRED;
            }
        }
        let mut step = SIFT_MSTEP_GONE;
        pg_call(|| {
            pg::start_xact_cmd()?;
            if c.kind == SIFT_MK_DERIVED_REFRESH {
                if cold && !cold_admit(&c) {
                    pg::commit_transaction()?;
                    step = SIFT_MSTEP_DEFERRED;
                    return Ok(());
                }
                pg::push_active_snapshot()?;
                let wal0 = wal_bytes_now();
                step = pg::derived_step(c.rel)? as u32;
                let yielded = sift_maint_step_lock_yielded() || sift_maint_step_cap_yielded();
                pg::elog_2_5_2(i64::from(yielded), u64::from(c.rel), wal_bytes_now().saturating_sub(wal0))?;
                pg::pop_active_snapshot()?;
                pg::commit_transaction()?;
                return Ok(());
            }
            if !lock_claim_relations(&c)? {
                sift_pacer_note_lock_yield(c.rel);
                pg::commit_transaction()?;
                step = SIFT_MSTEP_BUSY;
                return Ok(());
            }
            if cold && !cold_admit(&c) {
                pg::commit_transaction()?;
                step = SIFT_MSTEP_DEFERRED;
                return Ok(());
            }
            // SAFETY: `try_relation_open` may throw on syscache error; wrapped in `pg_try_call`.
            let rel = sift_pg_base::pg::pg_try_call(|| sift_pg_base::pg::externs::try_relation_open(c.rel, 0))?;
            if !rel.is_null() {
                let pushed = c.kind != SIFT_MK_QUARANTINE_MARK;
                if pushed {
                    pg::push_active_snapshot()?;
                }
                pg::test_maint_snapshot_gate(i64::from(c.kind))?;
                if c.kind == SIFT_MK_QUARANTINE_MARK || sift_maint_worker_options(rel.cast()) {
                    step = sift_maint_relation_step(rel.cast(), claim);
                }
                if pushed {
                    pg::pop_active_snapshot()?;
                }
                // SAFETY: `rel` was opened above with `NoLock` (0).
                sift_pg_base::pg::externs::relation_close(rel, sift_pg_base::pg::LockMode::NO_LOCK.as_raw());
            }
            pg::commit_transaction()
        });
        if matches!(step, SIFT_MSTEP_DONE | SIFT_MSTEP_MORE) {
            crate::crt::memtrack::sift_mem_trim_os();
        }
        step
    }
}
/// The reason to skip and the outcome of a step whose error may go away by itself.
///
/// # Safety
/// `err` must be null or point to an error.
unsafe fn classify_error(err: *const c_void) -> Option<(u32, u32)> {
    if err.is_null() {
        return None;
    }
    let (mut skip, mut step) = (0, 0);
    // SAFETY: the caller passes an error, whose message lives as long as it.
    let transient = unsafe {
        let (sqlstate, message, _) = maintenance_reads::sqlerrcode(err);
        sift_rs_maint_classify_pg_error(sqlstate as i32, message, &mut skip, &mut step)
    };
    transient.then_some((skip, step))
}
/// Gives back what this process has claimed after an error. True when the job itself is to be marked as failed.
///
/// # Safety
/// `err` must point to an error.
pub(super) unsafe fn sift_maint_handle_step_error(
    table: &Table,
    claim: &CMaintClaim,
    was_stepping: bool,
    err: *const c_void,
) -> bool {
    let pid = my_proc_pid();
    // SAFETY: the caller passes an error.
    if was_stepping && let Some((skip, step)) = unsafe { classify_error(err) } {
        table.write().note_skip(claim, pid, skip, 0);
        let _ = table.complete(claim, step);
        return false;
    }
    if was_stepping {
        // SAFETY: as above, and its texts live as long as it.
        let (sqlstate, detail) = unsafe {
            let (sqlstate, message, detail) = maintenance_reads::sqlerrcode(err);
            let detail = sift_pg_base::cstr::cstr_bytes(detail);
            (sqlstate, if detail.is_empty() { sift_pg_base::cstr::cstr_bytes(message) } else { detail })
        };
        let mut queue = table.write();
        queue.note_skip(claim, pid, SIFT_SKIP_ERROR, sqlstate);
        queue.note_job_err(claim.db, claim.rel, claim.kind, sqlstate, detail);
    }
    let _ = table.release_pid(pid, true);
    // SAFETY: as above.
    was_stepping && !unsafe { sift_damage_caught(err.cast()) }
}
pub unsafe extern "C" fn sift_maint_step_failed(claim: *const CMaintClaim, err: *const c_void) {
    let c = unsafe { *claim };
    if c.kind == SIFT_MK_QUARANTINE_MARK || c.kind == SIFT_MK_BM25_MERGE || unsafe { classify_error(err) }.is_some() {
        return;
    }
    pg_call(|| {
        pg::start_xact_cmd()?;
        if lock_claim_relations(&c)? {
            // SAFETY: `try_relation_open` may throw on syscache error; wrapped in `pg_try_call`.
            let rel =
                unsafe { sift_pg_base::pg::pg_try_call(|| sift_pg_base::pg::externs::try_relation_open(c.rel, 0)) }?;
            if !rel.is_null() {
                // SAFETY: `rel` and `err` are valid; runs inside `PG_TRY`.
                unsafe {
                    sift_pg_base::pg::pg_try_call(|| {
                        crate::crt::host::io_meta::sift_maint_storage_failed(rel, err.cast());
                    })
                }?;
                // SAFETY: `rel` was opened above with `NoLock` (0).
                unsafe { sift_pg_base::pg::externs::relation_close(rel, sift_pg_base::pg::LockMode::NO_LOCK.as_raw()) };
            }
        }
        unsafe { pg::commit_transaction() }
    });
}
pub use super::step_drain_ops::*;
pub(super) use crate::abi::consts::SIFT_STEP_DONE;
