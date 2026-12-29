use super::pace_crash::{
    sift_maint_crash_clear_count, sift_maint_crash_quarantine_reason,
    sift_maint_standby_blocks_tail, sift_maint_sync_standby_lag,
};
use super::pacer::{
    sift_maint_worker_options, sift_pacer_cold_ready, sift_pacer_defer_db,
    sift_pacer_note_lock_yield,
};
use super::runtime::{
    RT, sift_maint_note_tail_deferred, sift_maint_skip, sift_maint_step_active, sift_maint_table,
};
use super::sched::{
    host_lock_shared, host_max_derived_workers, host_unlock, sift_maint_release_pid,
    sift_maint_step_interrupted,
};
use super::{
    B_BG_WORKER, ROW_EXCLUSIVE_LOCK, SHARE_UPDATE_EXCLUSIVE_LOCK, SIFT_FORMAT_MAJOR,
    SIFT_SKIP_CAP_REACHED, SIFT_SKIP_ERROR, SIFT_SKIP_LOCK_BUSY, SIFT_SKIP_PACER_OLTP,
    SIFT_SKIP_PAUSED, SIFT_SKIP_QUARANTINED, SIFT_SKIP_STANDBY_LAG, SIFT_SKIP_STANDBY_STREAM,
    SIFT_STANDBY_DEFER_LAG, fetch_shmem_ptrs, maintenance_reads, my_db_id, now_ts, pg_call,
    sift_am_oid_is_derived, sift_damage_caught, wal_bytes_now,
};
pub(super) use crate::abi::consts::SIFT_GOAL_ANY;
use crate::crt::worker::{sift_worker_in_queue, sift_worker_tier};
use crate::maint::pg;
use crate::maint::pg::Request;
use crate::shm::maint::claim::sift_maint_complete;
use crate::shm::maint::db::sift_maint_rel_held_locked;
use crate::shm::maint::snapshot::{sift_maint_note_job_err, sift_maint_note_skip};
use crate::shm::maint::types::{
    CMaintClaim, CMaintHost, CMaintSlot, SIFT_MK_BM25_MERGE, SIFT_MK_DERIVED_REFRESH,
    SIFT_MK_QUARANTINE_MARK, SIFT_MK_TAIL_SHRINK, SIFT_MSTEP_BUSY, SIFT_MSTEP_DEFERRED,
    SIFT_MSTEP_DONE, SIFT_MSTEP_GONE, SIFT_MSTEP_MORE, SIFT_TIER_P0, SIFT_TIER_P2,
};
use core::cell::Cell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};
use sift_maint::types::MAINT_SLOTS;
use sift_pg_agg_plan_cold::plan::maint::entry::{
    sift_index_quarantined, sift_mops_f1_step, sift_mops_of, sift_quarantine_for_crash,
    sift_quarantine_mark,
};
use sift_pg_agg_plan_cold::plan::maint::orch_ext::sift_maint_async_enabled;
use sift_pg_agg_plan_cold::plan::maint::step::{
    sift_maint_step_cap_yielded, sift_maint_step_lock_yielded, sift_rs_maint_classify_pg_error,
    sift_rs_maint_step_cold_paced, sift_rs_maint_step_set_cap_yielded,
    sift_rs_maint_step_set_cold_admitted, sift_rs_maint_step_set_lock_yielded,
    sift_rs_maint_step_uses_row_excl, sift_rs_maint_step_watch_add, sift_rs_maint_step_watch_list,
};
use sift_pg_base::guard;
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
            && maintenance_reads::my_backend_type() as i64 == B_BG_WORKER
        {
            if maintenance_reads::is_in_parallel_mode() {
                sift_maint_skip(SIFT_SKIP_PAUSED);
                sift_rs_maint_step_set_lock_yielded(true);
                return true;
            }
            pg_call(|| {
                let mut a = pg::ProcessConfigFile { value1: 0 };
                a.execute()
            });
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
            if maintenance_reads::oid_is_valid(db, r) != 0 {
                sift_maint_skip(SIFT_SKIP_LOCK_BUSY);
                sift_rs_maint_step_set_lock_yielded(true);
                sift_pacer_note_lock_yield(r);
                return true;
            }
            if sift_worker_in_queue() && sift_maint_rel_held_locked(sift_maint_table(), db, r) {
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
    let m = sift_maint_table();
    if m.is_null() {
        return false;
    }
    let is_deriv = RT.with(|r| r.borrow().step_claim.kind == SIFT_MK_DERIVED_REFRESH);
    let waits = unsafe {
        host_lock_shared(m);
        let interrupted = sift_maint_step_interrupted(
            m,
            sift_worker_tier() as u32,
            sift_pg_agg_plan_cold::plan::maint::step::sift_rs_maint_acct_progressed(),
            now_ts(),
        );
        let w = if interrupted && is_deriv {
            let p = fetch_shmem_ptrs(m);
            let maxw = (*p[4].cast::<AtomicU32>()).load(Ordering::Relaxed);
            let nc = (*p[8].cast::<u32>() as usize).min(MAINT_SLOTS);
            let claimed_ptr = p[27].cast::<u16>();
            let slots_ptr = p[16].cast::<CMaintSlot>();
            let mut p0_claimed = 0u32;
            let mut derived_claimed = 0u32;
            if !claimed_ptr.is_null() && !slots_ptr.is_null() {
                for i in 0..nc {
                    let idx = usize::from(*claimed_ptr.add(i));
                    if idx < MAINT_SLOTS {
                        let sl = &*slots_ptr.add(idx);
                        if u32::from(sl.tier) == SIFT_TIER_P0 {
                            p0_claimed += 1;
                        }
                        if u32::from(sl.kind) == SIFT_MK_DERIVED_REFRESH {
                            derived_claimed += 1;
                        }
                    }
                }
            }
            sift_maint::step_policy::derived_should_cap_yield_for_p0(
                maxw,
                host_max_derived_workers().max(0) as u32,
                p0_claimed,
                derived_claimed,
            )
        } else {
            interrupted
        };
        host_unlock(m);
        w
    };
    if waits {
        pg_call(|| {
            let mut a = pg::SiftDamageOtherData {
                number1: 7,
                ..Default::default()
            };
            a.arg0 = c"sift maint step yields to due P0 work"
                .as_ptr()
                .cast_mut()
                .cast();
            a.execute()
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
pub unsafe extern "C" fn sift_maint_relation_step(
    rel: *mut sift_abi::HostRel,
    claim: *const CMaintClaim,
) -> u32 {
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
            let rn = maintenance_reads::relation_get_relation_name(rel.cast());
            if !cs.is_empty() && cs == CStr::from_ptr(rn).to_bytes() {
                std::process::abort();
            }
        }
        let mut out = SIFT_MSTEP_DONE;
        pg_call(|| {
            if c.kind == SIFT_MK_BM25_MERGE {
                let ops = sift_mops_of(rel);
                let mut is_ok = false;
                if !ops.is_null() {
                    let mut ia = pg::IsIndex {
                        arg0: (ops.cast_mut()).cast(),
                        arg1: (rel).cast(),
                        ..Default::default()
                    };
                    ia.execute()?;
                    is_ok = ia.value0 != 0;
                }
                if !is_ok {
                    return Err(super::err_wrong_index(
                        rel.cast(),
                        "is not an index that is merged in the background",
                    ));
                }
                let mut fa = pg::MetaPeekFormat {
                    arg0: (rel).cast(),
                    ..Default::default()
                };
                fa.execute()?;
                if fa.value1 as u32 == SIFT_FORMAT_MAJOR {
                    out = sift_mops_f1_step(ops.cast(), rel);
                }
                return Ok(());
            }
            let derived = sift_am_oid_is_derived(maintenance_reads::relation_access_method(
                rel.cast(),
            ) as u32);
            out = if c.kind == SIFT_MK_TAIL_SHRINK && derived {
                let mut reclaim = pg::DerivedReclaim {
                    arg0: (rel).cast(),
                    arg1: (claim.cast_mut()).cast(),
                    ..Default::default()
                };
                reclaim.execute()?;
                reclaim.value1 as u32
            } else {
                let mut step = pg::MaintStorageStep {
                    arg0: (rel).cast(),
                    arg1: (claim.cast_mut()).cast(),
                    ..Default::default()
                };
                step.execute()?;
                step.value1 as u32
            };
            Ok(())
        });
        out
    }
}
fn lock_claim_relations(c: &CMaintClaim) -> Result<bool, sift_host::SiftError> {
    let mut a = pg::IndexGetRelation {
        number1: i64::from(sift_maint_step_lock(c.kind, c.part_id)),
        value1: u64::from(c.rel),
        ..Default::default()
    };
    a.execute()?;
    if a.value2 != 0 {
        sift_maint_step_watch_rel(a.value3 as u32);
        sift_maint_step_watch_rel(c.rel);
        return Ok(true);
    }
    Ok(false)
}
pub unsafe extern "C" fn sift_maint_step(claim: *const CMaintClaim, _arg: *mut c_void) -> u32 {
    unsafe {
        let c = *claim;
        let m = sift_maint_table();
        if !m.is_null() && sift_maint_rel_held_locked(m, c.db, c.rel) {
            sift_maint_skip(SIFT_SKIP_PAUSED);
            return SIFT_MSTEP_BUSY;
        }
        if c.kind == SIFT_MK_TAIL_SHRINK && sift_maint_standby_blocks_tail() {
            sift_maint_note_tail_deferred(c.db);
            sift_maint_skip(SIFT_SKIP_STANDBY_STREAM);
            return SIFT_MSTEP_DONE;
        }
        let cold = sift_rs_maint_step_cold_paced(c.tier, c.first_due, now_ts());
        sift_rs_maint_step_set_cold_admitted(c.tier >= SIFT_TIER_P2 && !cold);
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
            let mut tx = pg::SetCurrentStatementStartTimestamp::default();
            tx.execute()?;
            if c.kind == SIFT_MK_DERIVED_REFRESH {
                if cold && !cold_admit(&c) {
                    let mut tx = pg::CommitTransactionCommand::default();
                    tx.execute()?;
                    step = SIFT_MSTEP_DEFERRED;
                    return Ok(());
                }
                let mut tx = pg::PushActiveSnapshot::default();
                tx.execute()?;
                let wal0 = wal_bytes_now();
                let mut da = pg::DerivedStep {
                    value1: 0,
                    value2: u64::from(c.rel),
                };
                da.execute()?;
                step = da.value1 as u32;
                let yielded = sift_maint_step_lock_yielded() || sift_maint_step_cap_yielded();
                let mut usage = pg::Elog252 {
                    number1: i64::from(yielded),
                    value1: u64::from(c.rel),
                    value2: wal_bytes_now().saturating_sub(wal0),
                };
                usage.execute()?;
                let mut tx = pg::PopActiveSnapshot::default();
                tx.execute()?;
                let mut tx = pg::CommitTransactionCommand::default();
                tx.execute()?;
                return Ok(());
            }
            if !lock_claim_relations(&c)? {
                sift_pacer_note_lock_yield(c.rel);
                let mut tx = pg::CommitTransactionCommand::default();
                tx.execute()?;
                step = SIFT_MSTEP_BUSY;
                return Ok(());
            }
            if cold && !cold_admit(&c) {
                let mut tx = pg::CommitTransactionCommand::default();
                tx.execute()?;
                step = SIFT_MSTEP_DEFERRED;
                return Ok(());
            }
            let mut oa = pg::TryRelationOpen {
                value1: 0,
                value2: u64::from(c.rel),
            };
            oa.execute()?;
            let rel = oa.value1 as usize as *mut c_void;
            if !rel.is_null() {
                let pushed = c.kind != SIFT_MK_QUARANTINE_MARK;
                if pushed {
                    let mut tx = pg::PushActiveSnapshot::default();
                    tx.execute()?;
                }
                let mut ga = pg::TestMaintSnapshotGate {
                    number1: i64::from(c.kind),
                };
                ga.execute()?;
                if c.kind == SIFT_MK_QUARANTINE_MARK || sift_maint_worker_options(rel.cast()) {
                    step = sift_maint_relation_step(rel.cast(), claim);
                }
                if pushed {
                    let mut tx = pg::PopActiveSnapshot::default();
                    tx.execute()?;
                }
                let mut ca = pg::RelationClose {
                    arg0: (rel).cast(),
                    number1: 0,
                };
                ca.execute()?;
            }
            let mut tx = pg::CommitTransactionCommand::default();
            tx.execute()
        });
        if matches!(step, SIFT_MSTEP_DONE | SIFT_MSTEP_MORE) {
            crate::crt::memtrack::sift_mem_trim_os();
        }
        step
    }
}
pub unsafe fn sift_maint_classify_error(
    err: *const c_void,
    skip_out: *mut u32,
    step_out: *mut u32,
) -> bool {
    unsafe {
        if err.is_null() {
            return false;
        }
        let mut ei = [0u64; 3];
        let _ = maintenance_reads::sqlerrcode(err, ei.as_mut_ptr().cast());
        let (mut skip, mut step) = (0u32, 0u32);
        let transient = sift_rs_maint_classify_pg_error(
            ei[0] as i32,
            ei[1] as usize as *const c_char,
            &mut skip,
            &mut step,
        );
        guard::write_opt(skip_out, skip);
        guard::write_opt(step_out, step);
        transient
    }
}
pub unsafe fn sift_maint_handle_step_error(
    m: *mut sift_abi::HostMaintTable,
    host: *const CMaintHost,
    claim: &CMaintClaim,
    pid: c_int,
    was_stepping: bool,
    err: *const c_void,
) -> bool {
    unsafe {
        let (mut skip, mut step) = (0u32, 0u32);
        if was_stepping && sift_maint_classify_error(err, &mut skip, &mut step) {
            {
                sift_maint_note_skip(m, claim, pid, skip, 0);
                let _ = sift_maint_complete(m, host, claim, step);
            }
            return false;
        }
        if was_stepping {
            let mut ei = [0u64; 3];
            let _ = maintenance_reads::sqlerrcode(err, ei.as_mut_ptr().cast());
            let det = ei[2] as usize as *const c_char;
            let msg = ei[1] as usize as *const c_char;
            let detail = if !det.is_null() && *det != 0 {
                det
            } else {
                msg
            };
            let c = &*claim;
            sift_maint_note_skip(m, claim, pid, SIFT_SKIP_ERROR, ei[0] as u32);
            sift_maint_note_job_err(m, c.db, c.rel, c.kind, ei[0] as u32, detail);
        }
        let _ = sift_maint_release_pid(m, host, pid, true);
        was_stepping && !sift_damage_caught(err.cast())
    }
}
pub unsafe extern "C" fn sift_maint_step_failed(claim: *const CMaintClaim, err: *const c_void) {
    let c = unsafe { *claim };
    if c.kind == SIFT_MK_QUARANTINE_MARK
        || c.kind == SIFT_MK_BM25_MERGE
        || unsafe { sift_maint_classify_error(err, ptr::null_mut(), ptr::null_mut()) }
    {
        return;
    }
    pg_call(|| {
        let mut tx = pg::SetCurrentStatementStartTimestamp::default();
        tx.execute()?;
        if lock_claim_relations(&c)? {
            let mut oa = pg::TryRelationOpen {
                value1: 0,
                value2: u64::from(c.rel),
            };
            oa.execute()?;
            let rel = oa.value1 as usize as *mut c_void;
            if !rel.is_null() {
                let mut report = pg::MaintStorageFailed {
                    arg0: (rel).cast(),
                    arg1: (err.cast_mut()).cast(),
                };
                report.execute()?;
                let mut close = pg::RelationClose {
                    arg0: (rel).cast(),
                    ..Default::default()
                };
                close.execute()?;
            }
        }
        let mut tx = pg::CommitTransactionCommand::default();
        tx.execute()
    });
}
pub use super::step_drain_ops::*;
pub(super) use crate::abi::consts::SIFT_STEP_DONE;
