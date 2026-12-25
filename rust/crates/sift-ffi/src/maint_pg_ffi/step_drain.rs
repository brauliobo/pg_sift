//! Rust replacement for `maint_step_host.c`:
//! Step lock-waiter/cap-yield checks, `sift_maint_step`, error classification/handling,
//! vacuum rel-hold PG hooks, ProcessUtility drain hook, worker build check, startup
//! rescan worker, and SQL `sift.promote()` / `sift.merge()`.

use core::cell::Cell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};

use crate::plan_pg_ffi::err_sqlstate;
use crate::r3_ajsp_ffi::maint_orch_ext::sift_maint_async_enabled;
use crate::r3_ajsp_ffi::maint_quar_entry_ffi::{
    promote_locked, sift_index_quarantined, sift_mops_f1_step, sift_mops_of,
    sift_quarantine_for_crash, sift_quarantine_mark,
};
use crate::r3_ajsp_ffi::maint_step::{
    CBackendRelHold, sift_maint_step_cap_yielded, sift_maint_step_lock_yielded,
    sift_rs_drain_stack_full, sift_rs_drain_stack_pop, sift_rs_drain_stack_push,
    sift_rs_maint_build_matches, sift_rs_maint_classify_pg_error, sift_rs_maint_step_cold_paced,
    sift_rs_maint_step_set_cap_yielded, sift_rs_maint_step_set_cold_admitted,
    sift_rs_maint_step_set_lock_yielded, sift_rs_maint_step_uses_row_excl,
    sift_rs_maint_step_watch_add, sift_rs_maint_step_watch_list, sift_rs_vac_holds_drain,
    sift_rs_vac_holds_empty, sift_rs_vac_holds_end, sift_rs_vac_holds_full,
    sift_rs_vac_holds_get_seq, sift_rs_vac_holds_has, sift_rs_vac_holds_promote_subxact,
    sift_rs_vac_holds_push, sift_rs_vac_holds_set_seq,
};
use crate::r3_core_ffi::dispatch::sift_xact_touch;
use crate::r3_core_ffi::errctx_extlock::{sift_errctx_pop, sift_errctx_push};
use crate::r3_core_ffi::worker::{sift_worker_in_queue, sift_worker_tier};
use crate::r3_csys_ffi::dsmreg_entry::sift_dsm_find_build;
use crate::tbc_rest_ffi::maint_claim::{
    sift_maint_complete, sift_maint_db_purge, sift_maint_part_purge_vacuum,
    sift_maint_rel_purge_vacuum,
};
use crate::tbc_rest_ffi::maint_db::{
    sift_maint_db_hold, sift_maint_db_release, sift_maint_db_workers, sift_maint_rel_claimed,
    sift_maint_rel_held_locked, sift_maint_rel_hold, sift_maint_rel_release,
};
use crate::tbc_rest_ffi::maint_snapshot::{sift_maint_note_job_err, sift_maint_note_skip};
use crate::tbc_rest_ffi::maint_types::{
    CMaintClaim, CMaintHost, CMaintTicket, SIFT_MK_BM25_MERGE, SIFT_MK_DERIVED_REFRESH,
    SIFT_MK_QUARANTINE_MARK, SIFT_MK_TAIL_SHRINK, SIFT_MSTEP_BUSY, SIFT_MSTEP_DEFERRED,
    SIFT_MSTEP_DONE, SIFT_MSTEP_GONE, SIFT_TIER_P2,
};
use crate::tbc_rest_ffi::shm_manifest_epoch::sift_shm_manifest_invalidate_db;

use super::core_ops::{
    CMaintOpsHead, sift_maint_lock, sift_maint_unlock, sift_mops_cut_free_end,
    sift_mops_open_maintain,
};
use super::pace_crash::{
    sift_maint_crash_clear_count, sift_maint_crash_quarantine_reason,
    sift_maint_standby_blocks_tail, sift_maint_sync_standby_lag,
};
use super::pacer::{
    sift_maint_worker_options, sift_pacer_cold_ready, sift_pacer_defer_db, sift_pacer_forget_db,
    sift_pacer_note_lock_yield,
};
use super::runtime::{
    sift_maint_note_tail_deferred, sift_maint_skip, sift_maint_step_active,
    sift_maint_step_progressed, sift_maint_table, sift_maint_wake_here,
};
use super::sched::{
    host_lock_shared, host_unlock, sift_maint_reap, sift_maint_release_pid, sift_maint_request_seq,
    sift_maint_step_interrupted,
};
use super::{
    ACCESS_SHARE_LOCK, B_BG_WORKER, CBackendActivity, ROW_EXCLUSIVE_LOCK,
    SHARE_UPDATE_EXCLUSIVE_LOCK, SIFT_BGW_BUILD_OFFSET, SIFT_DSM_CODE_ID_BYTES, SIFT_FORMAT_MAJOR,
    SIFT_SKIP_CAP_REACHED, SIFT_SKIP_ERROR, SIFT_SKIP_LOCK_BUSY, SIFT_SKIP_PACER_OLTP,
    SIFT_SKIP_PAUSED, SIFT_SKIP_QUARANTINED, SIFT_SKIP_STANDBY_LAG, SIFT_SKIP_STANDBY_STREAM,
    SIFT_STANDBY_DEFER_LAG, SiftPmLeafArgs, fetch_shmem_ptrs, leaf_op, leaf_q, my_db_id,
    my_proc_num, now_ts, pg_call, recovery_in_progress, rel_id, server_host_ptr,
    sift_am_oid_is_derived, sift_damage_caught, sift_dsm_code_id, wal_bytes_now,
};

pub(super) const SIFT_STEP_DONE: c_int = 1;
pub(super) const SIFT_GOAL_ANY: c_int = 0;

thread_local! {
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

#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_step_watch_rel(relid: u32) {
    if sift_maint_step_active() && relid != 0 {
        sift_rs_maint_step_watch_add(relid);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_step_lock_waiter() -> bool {
    if !sift_maint_step_active() {
        return false;
    }
    if sift_maint_step_lock_yielded() {
        return true;
    }
    if leaf_q(1, ptr::null(), ptr::null(), 17) != 0
        && leaf_q(1, ptr::null(), ptr::null(), 4) as i64 == B_BG_WORKER
    {
        if leaf_q(1, ptr::null(), ptr::null(), 7) != 0 {
            sift_maint_skip(SIFT_SKIP_PAUSED);
            sift_rs_maint_step_set_lock_yielded(true);
            return true;
        }
        pg_call(|| {
            let mut a = SiftPmLeafArgs::default();
            a.i[0] = 8;
            a.u[0] = 0;
            a.u[1] = 0;
            leaf_op(3, &mut a)
        });
    }
    if sift_worker_in_queue() && !sift_maint_async_enabled() {
        sift_maint_skip(SIFT_SKIP_PAUSED);
        sift_rs_maint_step_set_lock_yielded(true);
        return true;
    }
    let mut rels = [0u32; 3];
    // SAFETY: `rels` has capacity 3.
    let nrels = unsafe { sift_rs_maint_step_watch_list(rels.as_mut_ptr()) } as usize;
    let db = my_db_id();
    for &r in rels.iter().take(nrels) {
        if leaf_q(
            3,
            db as usize as *const c_void,
            r as usize as *const c_void,
            11,
        ) != 0
        {
            sift_maint_skip(SIFT_SKIP_LOCK_BUSY);
            sift_rs_maint_step_set_lock_yielded(true);
            sift_pacer_note_lock_yield(r);
            return true;
        }
        // SAFETY: `sift_maint_table()` may be null (checked inside `rel_held_locked`).
        if sift_worker_in_queue()
            && unsafe { sift_maint_rel_held_locked(sift_maint_table(), db, r) }
        {
            sift_maint_skip(SIFT_SKIP_PAUSED);
            sift_rs_maint_step_set_lock_yielded(true);
            return true;
        }
    }
    false
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_step_cap_yield() -> bool {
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
    // SAFETY: acquires shared lock on `m`.
    let waits = unsafe {
        host_lock_shared(m);
        let w = sift_maint_step_interrupted(
            m,
            sift_worker_tier() as u32,
            sift_maint_step_progressed(),
            now_ts(),
        );
        host_unlock(m);
        w
    };
    if waits {
        pg_call(|| {
            let mut a = SiftPmLeafArgs::default();
            a.i[0] = 9;
            a.i[1] = 7;
            a.p[0] = c"sift maint step yields to due P0 work"
                .as_ptr()
                .cast_mut()
                .cast();
            leaf_op(3, &mut a)
        });
        if !sift_maint_step_lock_yielded() {
            sift_maint_skip(SIFT_SKIP_CAP_REACHED);
        }
        sift_rs_maint_step_set_cap_yielded(true);
        return true;
    }
    false
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_step_lock(kind: u32, part_id: u64) -> c_int {
    if sift_rs_maint_step_uses_row_excl(kind, part_id) {
        ROW_EXCLUSIVE_LOCK as c_int
    } else {
        SHARE_UPDATE_EXCLUSIVE_LOCK as c_int
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_relation_step(
    rel: *mut c_void,
    claim: *const CMaintClaim,
) -> u32 {
    // SAFETY: `claim` is valid.
    let c = unsafe { *claim };
    if c.kind == SIFT_MK_QUARANTINE_MARK {
        let mut reason = [0 as c_char; 128];
        // SAFETY: `reason` is writable.
        if unsafe {
            sift_maint_crash_quarantine_reason(c.db, c.rel, reason.as_mut_ptr(), reason.len())
        } {
            // SAFETY: `rel` and `reason` are valid.
            unsafe { sift_quarantine_for_crash(rel, reason.as_ptr()) };
            sift_maint_crash_clear_count(c.db, c.rel);
        } else {
            // SAFETY: `rel` is valid.
            unsafe { sift_quarantine_mark(rel) };
        }
        return SIFT_MSTEP_DONE;
    }
    // SAFETY: `rel` is valid.
    if unsafe { sift_index_quarantined(rel) } {
        sift_maint_skip(SIFT_SKIP_QUARANTINED);
        return SIFT_MSTEP_DONE;
    }
    let mut ti = [0u64; 6];
    let _ = leaf_q(3, ptr::null(), ti.as_mut_ptr().cast(), 14);
    let crash_nm = ti[2] as usize as *const c_char;
    if !crash_nm.is_null() {
        // SAFETY: `crash_nm` and `RelationGetRelationName(rel)` are valid C strings.
        let cs = unsafe { CStr::from_ptr(crash_nm) }.to_bytes();
        let rn = leaf_q(2, rel, ptr::null(), 17) as usize as *const c_char;
        if !cs.is_empty() && cs == unsafe { CStr::from_ptr(rn) }.to_bytes() {
            std::process::abort();
        }
    }
    let mut out = SIFT_MSTEP_DONE;
    pg_call(|| {
        if c.kind == SIFT_MK_BM25_MERGE {
            // SAFETY: `rel` is valid.
            let ops = unsafe { sift_mops_of(rel) };
            let mut is_ok = false;
            if !ops.is_null() {
                let mut ia = SiftPmLeafArgs::default();
                ia.i[0] = 0;
                ia.p[0] = ops.cast_mut();
                ia.p[1] = rel;
                leaf_op(1, &mut ia)?;
                is_ok = ia.u[0] != 0;
            }
            if !is_ok {
                return Err(super::err_wrong_index(
                    rel,
                    "is not an index that is merged in the background",
                ));
            }
            let mut fa = SiftPmLeafArgs::default();
            fa.i[0] = 2;
            fa.p[0] = rel;
            fa.u[0] = 19;
            leaf_op(4, &mut fa)?;
            if fa.u[1] as u32 == SIFT_FORMAT_MAJOR {
                // SAFETY: `ops` and `rel` are valid.
                out = unsafe { sift_mops_f1_step(ops, rel) };
            }
            return Ok(());
        }
        // SAFETY: `relam` is valid OID.
        let derived = unsafe { sift_am_oid_is_derived(leaf_q(2, rel, ptr::null(), 18) as u32) };
        let mut sa = SiftPmLeafArgs::default();
        sa.i[0] = 2;
        sa.p[0] = rel;
        sa.p[1] = claim.cast_mut().cast();
        sa.u[0] = if c.kind == SIFT_MK_TAIL_SHRINK && derived {
            13
        } else {
            14
        };
        leaf_op(4, &mut sa)?;
        out = sa.u[1] as u32;
        Ok(())
    });
    out
}

fn lock_claim_relations(c: &CMaintClaim) -> Result<bool, sift_host::SiftError> {
    let mut a = SiftPmLeafArgs::default();
    a.i[0] = 3;
    a.i[1] = i64::from(sift_maint_step_lock(c.kind, c.part_id));
    a.u[0] = 0;
    a.u[1] = u64::from(c.rel);
    leaf_op(4, &mut a)?;
    if a.u[2] != 0 {
        sift_maint_step_watch_rel(a.u[3] as u32);
        sift_maint_step_watch_rel(c.rel);
        return Ok(true);
    }
    Ok(false)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_step(claim: *const CMaintClaim, _arg: *mut c_void) -> u32 {
    // SAFETY: `claim` is valid.
    let c = unsafe { *claim };
    let m = sift_maint_table();
    // SAFETY: `m` may be null.
    if !m.is_null() && unsafe { sift_maint_rel_held_locked(m, c.db, c.rel) } {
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
        // SAFETY: `&mut lag` is writable.
        if unsafe { sift_maint_sync_standby_lag(&mut lag) } && lag >= SIFT_STANDBY_DEFER_LAG {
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
        let mut tx = SiftPmLeafArgs::default();
        tx.i[0] = 2;
        tx.u[0] = 3;
        leaf_op(4, &mut tx)?;
        if c.kind == SIFT_MK_DERIVED_REFRESH {
            if cold && !cold_admit(&c) {
                tx.u[0] = 4;
                leaf_op(4, &mut tx)?;
                step = SIFT_MSTEP_DEFERRED;
                return Ok(());
            }
            tx.u[0] = 5;
            leaf_op(4, &mut tx)?;
            let wal0 = wal_bytes_now();
            let mut da = SiftPmLeafArgs::default();
            da.i[0] = 2;
            da.u[0] = 12;
            da.u[2] = u64::from(c.rel);
            leaf_op(4, &mut da)?;
            step = da.u[1] as u32;
            let mut lg = SiftPmLeafArgs::default();
            lg.i[0] = 5;
            lg.i[1] = i64::from(sift_maint_step_lock_yielded() || sift_maint_step_cap_yielded());
            lg.u[0] = 6;
            lg.u[1] = u64::from(c.rel);
            lg.u[2] = wal_bytes_now().saturating_sub(wal0);
            leaf_op(2, &mut lg)?;
            tx.u[0] = 6;
            leaf_op(4, &mut tx)?;
            tx.u[0] = 4;
            leaf_op(4, &mut tx)?;
            return Ok(());
        }
        if !lock_claim_relations(&c)? {
            sift_pacer_note_lock_yield(c.rel);
            tx.u[0] = 4;
            leaf_op(4, &mut tx)?;
            step = SIFT_MSTEP_BUSY;
            return Ok(());
        }
        if cold && !cold_admit(&c) {
            tx.u[0] = 4;
            leaf_op(4, &mut tx)?;
            step = SIFT_MSTEP_DEFERRED;
            return Ok(());
        }
        let mut oa = SiftPmLeafArgs::default();
        oa.i[0] = 2;
        oa.u[0] = 15;
        oa.u[2] = u64::from(c.rel);
        leaf_op(4, &mut oa)?;
        let rel = oa.u[1] as usize as *mut c_void;
        if !rel.is_null() {
            let pushed = c.kind != SIFT_MK_QUARANTINE_MARK;
            if pushed {
                tx.u[0] = 5;
                leaf_op(4, &mut tx)?;
            }
            let mut ga = SiftPmLeafArgs::default();
            ga.i[0] = 5;
            ga.i[1] = i64::from(c.kind);
            ga.u[0] = 5;
            leaf_op(2, &mut ga)?;
            // SAFETY: `rel` and `claim` are valid.
            if c.kind == SIFT_MK_QUARANTINE_MARK || unsafe { sift_maint_worker_options(rel) } {
                step = unsafe { sift_maint_relation_step(rel, claim) };
            }
            if pushed {
                tx.u[0] = 6;
                leaf_op(4, &mut tx)?;
            }
            let mut ca = SiftPmLeafArgs::default();
            ca.i[0] = 2;
            ca.i[1] = 0;
            ca.p[0] = rel;
            ca.u[0] = 9;
            leaf_op(4, &mut ca)?;
        }
        tx.u[0] = 4;
        leaf_op(4, &mut tx)
    });
    step
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_classify_error(
    err: *const c_void,
    skip_out: *mut u32,
    step_out: *mut u32,
) -> bool {
    if err.is_null() {
        return false;
    }
    let mut ei = [0u64; 3];
    let _ = leaf_q(3, err, ei.as_mut_ptr().cast(), 13);
    let (mut skip, mut step) = (0u32, 0u32);
    // SAFETY: `ei[1]` is `err->message`.
    let transient = unsafe {
        sift_rs_maint_classify_pg_error(
            ei[0] as i32,
            ei[1] as usize as *const c_char,
            &mut skip,
            &mut step,
        )
    };
    if !skip_out.is_null() {
        // SAFETY: `skip_out` is writable.
        unsafe { *skip_out = skip };
    }
    if !step_out.is_null() {
        // SAFETY: `step_out` is writable.
        unsafe { *step_out = step };
    }
    transient
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_handle_step_error(
    m: *mut c_void,
    host: *const CMaintHost,
    claim: *const CMaintClaim,
    pid: c_int,
    was_stepping: bool,
    err: *const c_void,
) -> bool {
    let (mut skip, mut step) = (0u32, 0u32);
    // SAFETY: `err` is valid.
    if was_stepping && unsafe { sift_maint_classify_error(err, &mut skip, &mut step) } {
        // SAFETY: `m`, `host`, `claim` are valid.
        unsafe {
            sift_maint_note_skip(m, claim, pid, skip, 0);
            let _ = sift_maint_complete(m, host, claim, step);
        }
        return false;
    }
    if was_stepping {
        let mut ei = [0u64; 3];
        let _ = leaf_q(3, err, ei.as_mut_ptr().cast(), 13);
        let det = ei[2] as usize as *const c_char;
        let msg = ei[1] as usize as *const c_char;
        // SAFETY: checks whether `det` is non-null and non-empty.
        let detail = if !det.is_null() && unsafe { *det } != 0 {
            det
        } else {
            msg
        };
        // SAFETY: `claim` and `m` are valid.
        unsafe {
            let c = &*claim;
            sift_maint_note_skip(m, claim, pid, SIFT_SKIP_ERROR, ei[0] as u32);
            sift_maint_note_job_err(m, c.db, c.rel, c.kind, ei[0] as u32, detail);
        }
    }
    // SAFETY: `m` and `host` are valid.
    let _ = unsafe { sift_maint_release_pid(m, host, pid, true) };
    // SAFETY: pure check.
    was_stepping && !unsafe { sift_damage_caught(err) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_step_failed(claim: *const CMaintClaim, err: *const c_void) {
    // SAFETY: `claim` is valid.
    let c = unsafe { *claim };
    // SAFETY: `err` is valid.
    if c.kind == SIFT_MK_QUARANTINE_MARK
        || c.kind == SIFT_MK_BM25_MERGE
        || unsafe { sift_maint_classify_error(err, ptr::null_mut(), ptr::null_mut()) }
    {
        return;
    }
    pg_call(|| {
        let mut tx = SiftPmLeafArgs::default();
        tx.i[0] = 2;
        tx.u[0] = 3;
        leaf_op(4, &mut tx)?;
        if lock_claim_relations(&c)? {
            let mut oa = SiftPmLeafArgs::default();
            oa.i[0] = 2;
            oa.u[0] = 15;
            oa.u[2] = u64::from(c.rel);
            leaf_op(4, &mut oa)?;
            let rel = oa.u[1] as usize as *mut c_void;
            if !rel.is_null() {
                let _ = super::leaf_op4_sub2(7, rel, err.cast_mut(), 0)?;
                let _ = super::leaf_op4_sub2(9, rel, ptr::null_mut(), 0)?;
            }
        }
        tx.u[0] = 4;
        leaf_op(4, &mut tx)
    });
}

pub use super::step_drain_ops::*;
