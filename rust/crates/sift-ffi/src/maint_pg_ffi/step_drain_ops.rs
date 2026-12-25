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

use super::step_drain::{
    DRAIN_HOOKED, SIFT_GOAL_ANY, SIFT_STEP_DONE, VAC_HOOKED, sift_maint_step_lock,
};
use super::{err_wrong_index, init_bgw_signals_and_table, leaf_op4_sub2};
/* ---- 2. Vacuum rel-hold PG hooks ---- */

fn rel_hold_release_matching(committed: bool, min_subxid: u32) {
    if sift_rs_vac_holds_empty() {
        return;
    }
    let mut drained = [CBackendRelHold::default(); 16];
    // SAFETY: `drained` has capacity 16.
    let n = unsafe { sift_rs_vac_holds_drain(min_subxid, drained.as_mut_ptr()) } as usize;
    let m = sift_maint_table();
    if n == 0 || m.is_null() {
        return;
    }
    pg_call(|| {
        for d in drained.iter().take(n) {
            let mut a = SiftPmLeafArgs::default();
            a.i[0] = 4;
            a.i[1] = 1;
            a.p[0] = m;
            a.u[0] = 2;
            a.u[1] = u64::from(committed && d.settled);
            a.u[2] = u64::from(d.db);
            a.u[3] = u64::from(d.rel);
            a.u[4] = d.sweep_seq;
            leaf_op(4, &mut a)?;
        }
        let mut wa = SiftPmLeafArgs::default();
        wa.i[0] = 4;
        wa.i[1] = 0;
        wa.u[0] = 2;
        leaf_op(4, &mut wa)
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_maint_rel_hold_xact_cb(kind: c_int, my_sub: u32, parent_sub: u32) {
    if sift_rs_vac_holds_empty() {
        return;
    }
    match kind {
        0 => rel_hold_release_matching(false, 0),
        1 => rel_hold_release_matching(true, 0),
        2 => sift_rs_vac_holds_promote_subxact(my_sub, parent_sub),
        _ => rel_hold_release_matching(false, my_sub),
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_rel_vac_wait_body(m: *mut c_void, relid: u32) {
    pg_call(|| {
        let db = my_db_id();
        let host = server_host_ptr();
        // SAFETY: `m` and `host` are valid.
        while unsafe { sift_maint_rel_claimed(m, db, relid) } {
            let mut wa = SiftPmLeafArgs::default();
            wa.i[0] = 0;
            wa.i[1] = 5;
            wa.u[0] = 1;
            leaf_op(4, &mut wa)?;
            // SAFETY: `m` and `host` are valid.
            let _ = unsafe { sift_maint_reap(m, host) };
        }
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_rel_vacuum_begin(relid: u32, capture_cutoff: bool) -> bool {
    if relid == 0 || recovery_in_progress() || leaf_q(1, ptr::null(), ptr::null(), 8) != 0 {
        return false;
    }
    let db = my_db_id();
    if sift_rs_vac_holds_has(db, relid) {
        return true;
    }
    let m = sift_maint_table();
    if m.is_null() {
        return false;
    }
    if !VAC_HOOKED.with(Cell::get) {
        pg_call(|| {
            let mut a = SiftPmLeafArgs::default();
            a.i[0] = 8;
            a.i[1] = 3;
            a.u[0] = 2;
            leaf_op(3, &mut a)?;
            a.i[1] = 1;
            a.u[0] = 3;
            leaf_op(3, &mut a)
        });
        VAC_HOOKED.with(|h| h.set(true));
    }
    sift_xact_touch();
    if sift_rs_vac_holds_full() {
        return false;
    }
    let host = server_host_ptr();
    let pno = my_proc_num();
    // SAFETY: `m` and `host` are valid.
    if !unsafe { sift_maint_rel_hold(m, host, db, relid, pno) } {
        let _ = unsafe { sift_maint_reap(m, host) };
        if !unsafe { sift_maint_rel_hold(m, host, db, relid, pno) } {
            return false;
        }
    }
    let sub = leaf_q(1, ptr::null(), ptr::null(), 22) as u32;
    let held = sift_rs_vac_holds_push(db, relid, sub);
    pg_call(|| {
        let mut ta = SiftPmLeafArgs::default();
        ta.i[0] = 4;
        ta.i[1] = 2;
        ta.p[0] = m;
        ta.u[0] = 3;
        ta.u[1] = u64::from(relid);
        leaf_op(4, &mut ta)
    });
    if capture_cutoff {
        // SAFETY: `m` is valid.
        sift_rs_vac_holds_set_seq(held, unsafe { sift_maint_request_seq(m) });
    }
    true
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_rel_vacuum_compacted(relid: u32, parts: *const c_void) {
    let mut seq = 0u64;
    // SAFETY: `&mut seq` is writable.
    if unsafe { sift_rs_vac_holds_get_seq(my_db_id(), relid, &mut seq) } {
        // SAFETY: `parts` is valid.
        unsafe { sift_maint_part_purge_vacuum(sift_maint_table(), my_db_id(), relid, parts, seq) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_rel_vacuum_end(relid: u32, succeeded: bool, keep_hold: bool) {
    let mut seq = 0u64;
    let db = my_db_id();
    // SAFETY: `&mut seq` is writable.
    if relid == 0 || !unsafe { sift_rs_vac_holds_end(db, relid, succeeded, keep_hold, &mut seq) } {
        return;
    }
    let m = sift_maint_table();
    if !m.is_null() {
        // SAFETY: `m` is valid.
        unsafe {
            if succeeded {
                sift_maint_rel_purge_vacuum(m, db, relid, seq);
            }
            sift_maint_rel_release(m, server_host_ptr(), db, relid);
        }
        sift_maint_wake_here();
    }
}

/* ---- 3. Utility Drain Hook ---- */

#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_wake_quiet() {
    pg_call(|| {
        let mut a = SiftPmLeafArgs::default();
        a.i[0] = 4;
        a.i[1] = 0;
        a.u[0] = 2;
        leaf_op(4, &mut a)
    });
}

fn drain_release_one() -> bool {
    let mut db = 0u32;
    // SAFETY: `&mut db` is writable.
    if !unsafe { sift_rs_drain_stack_pop(&mut db) } {
        return false;
    }
    if db != 0 {
        // SAFETY: releases db hold.
        unsafe { sift_maint_db_release(sift_maint_table(), db) };
    }
    db != 0
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_maint_drain_exit_cb() {
    let mut released = false;
    while drain_release_one() {
        released = true;
    }
    if released {
        sift_maint_wake_quiet();
    }
}

fn terminate_sift_workers(db: u32) -> c_int {
    let mut n = 0 as c_int;
    super::visit_bgw_types(|act, s| {
        if act.db == db && s.starts_with(b"sift ") {
            let _ = leaf_q(3, act.pid as usize as *const c_void, ptr::null(), 8);
            n += 1;
        }
    });
    n
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_drain_utility_cb(uargs: *mut c_void) {
    pg_call(|| {
        // SAFETY: `uargs` is `void *[8]`, with `uargs[0] == pstmt`.
        let pstmt = unsafe { *uargs.cast::<*mut c_void>() };
        let mut ia = SiftPmLeafArgs::default();
        ia.i[0] = 3;
        ia.p[0] = pstmt;
        ia.u[0] = 5;
        leaf_op(4, &mut ia)?;
        let kind = ia.u[1];
        let db = ia.u[2] as u32;
        let m = if db != 0 {
            sift_maint_table()
        } else {
            ptr::null_mut()
        };
        if m.is_null() {
            let mut pa = SiftPmLeafArgs::default();
            pa.i[0] = 3;
            pa.p[0] = uargs;
            pa.u[0] = 3;
            leaf_op(4, &mut pa)?;
            if kind == 1 {
                sift_maint_wake_here();
            }
            return Ok(());
        }
        if sift_rs_drain_stack_full() {
            return Err(crate::plan_pg_ffi::err_limit(
                "more than 8 nested statements drop, copy or move a database",
                "Run the statement outside the event trigger or function that runs it.",
            ));
        }
        if !DRAIN_HOOKED.with(Cell::get) {
            let mut ea = SiftPmLeafArgs::default();
            ea.i[0] = 8;
            ea.i[1] = 4;
            ea.u[0] = 2;
            leaf_op(3, &mut ea)?;
            DRAIN_HOOKED.with(|h| h.set(true));
        }
        // SAFETY: acquires db hold.
        let held = unsafe { sift_maint_db_hold(m, db) };
        let _ = sift_rs_drain_stack_push(if held { db } else { 0 });
        let body = (|| -> Result<(), sift_host::SiftError> {
            let until = now_ts() + 5_000_000;
            // SAFETY: `m` is valid.
            while terminate_sift_workers(db) + unsafe { sift_maint_db_workers(m, db) } > 0
                && now_ts() < until
            {
                let mut wa = SiftPmLeafArgs::default();
                wa.i[0] = 0;
                wa.i[1] = 10;
                wa.u[0] = 1;
                leaf_op(4, &mut wa)?;
            }
            let mut pa = SiftPmLeafArgs::default();
            pa.i[0] = 3;
            pa.p[0] = uargs;
            pa.u[0] = 3;
            leaf_op(4, &mut pa)?;
            if kind == 2 || kind == 3 {
                // SAFETY: `m` is valid.
                unsafe {
                    sift_maint_db_purge(m, db);
                    sift_shm_manifest_invalidate_db(db);
                }
                if kind == 3 {
                    sift_pacer_forget_db(db);
                }
            }
            Ok(())
        })();
        if drain_release_one() {
            if body.is_err() {
                sift_maint_wake_quiet();
            } else {
                sift_maint_wake_here();
            }
        }
        body
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_drain_install() {
    pg_call(|| {
        let mut a = SiftPmLeafArgs::default();
        a.i[0] = 3;
        a.u[0] = 4;
        leaf_op(4, &mut a)
    });
}

/* ---- 4. Startup Rescan, Worker Build Check, SQL Promote & Merge ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_spawn_dynamic(
    fn_name: *const c_char,
    name: *const c_char,
    btype: *const c_char,
    db: u32,
    t: *const CMaintTicket,
) -> bool {
    let mut ok = false;
    pg_call(|| {
        let mut a = SiftPmLeafArgs::default();
        a.i[0] = 1;
        a.p[0] = fn_name.cast_mut().cast();
        a.p[1] = name.cast_mut().cast();
        a.p[2] = btype.cast_mut().cast();
        a.p[3] = t.cast_mut().cast();
        a.u[0] = 1;
        a.u[1] = u64::from(db);
        leaf_op(4, &mut a)?;
        ok = a.u[2] != 0;
        Ok(())
    });
    ok
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_check_worker_build() {
    let extra = leaf_q(2, ptr::null(), ptr::null(), 11) as usize as *const c_char;
    // SAFETY: `bgw_extra + SIFT_BGW_BUILD_OFFSET` holds build ID.
    let build = unsafe { extra.add(SIFT_BGW_BUILD_OFFSET) };
    // SAFETY: pure getter.
    let local = unsafe { sift_dsm_code_id() };
    // SAFETY: both pointers are valid NUL-terminated strings.
    if unsafe { sift_rs_maint_build_matches(build, local, SIFT_DSM_CODE_ID_BYTES) } {
        return;
    }
    // SAFETY: `build` is valid.
    if unsafe { *build } != 0 {
        let inc = unsafe { sift_dsm_find_build(c"sift_maint".as_ptr(), build, ptr::null_mut()) };
        if !inc.is_null() && unsafe { (*inc.cast::<AtomicU32>()).swap(1, Ordering::AcqRel) } != 0 {
            let _ = leaf_q(3, ptr::null(), ptr::null(), 6);
            return;
        }
    }
    pg_call(|| {
        let mut la = SiftPmLeafArgs::default();
        la.i[0] = 9;
        la.i[1] = 4;
        la.p[0] = local.cast_mut().cast();
        la.p[1] = build.cast_mut().cast();
        leaf_op(3, &mut la)
    });
    let _ = leaf_q(3, ptr::null(), ptr::null(), 6);
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_maint_startup_rescan_main() {
    let m = init_bgw_signals_and_table(1);
    if m.is_null() {
        return;
    }
    pg_call(|| {
        let mut a = SiftPmLeafArgs::default();
        a.i[0] = 2;
        a.u[0] = 2;
        leaf_op(4, &mut a)?;
        a.u[0] = 3;
        leaf_op(4, &mut a)?;
        a.u[0] = 5;
        leaf_op(4, &mut a)?;
        let mut sa = SiftPmLeafArgs::default();
        sa.i[0] = 3;
        sa.p[0] = m;
        sa.u[0] = 1;
        leaf_op(4, &mut sa)?;
        a.u[0] = 6;
        leaf_op(4, &mut a)?;
        a.u[0] = 4;
        leaf_op(4, &mut a)
    });
    // SAFETY: `p[5]` is `&m->launcher`.
    let l = unsafe { (*fetch_shmem_ptrs(m)[5].cast::<AtomicU32>()).load(Ordering::Relaxed) };
    if l != 0 {
        // SAFETY: wakes launcher procno.
        if let Some(wake) = unsafe { (*server_host_ptr()).wake } {
            unsafe { wake((l as i32) - 1) };
        }
    }
    let _ = leaf_q(3, ptr::null(), ptr::null(), 6);
}

#[repr(C, align(8))]
struct ErrCtxScratch([u8; 256]);

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mops_sql_promote(ops: *const c_void, fcinfo: *mut c_void) -> usize {
    let mut n = 0 as c_int;
    pg_call(|| {
        let mut args = [0u64; 4];
        let _ = leaf_q(3, fcinfo, args.as_mut_ptr().cast(), 12);
        let mut wa = SiftPmLeafArgs::default();
        wa.i[0] = 2;
        wa.p[0] = c"sift.promote()".as_ptr().cast_mut().cast();
        wa.u[0] = 11;
        leaf_op(4, &mut wa)?;
        // SAFETY: `ops` is valid.
        let index = unsafe { sift_mops_open_maintain(ops, args[2] as u32) };
        let mut ctx = ErrCtxScratch([0; 256]);
        // SAFETY: locks, promotes, unlocks.
        unsafe {
            let _ = sift_maint_lock(index, true);
            sift_errctx_push((&raw mut ctx).cast(), rel_id(index));
            n = promote_locked(ops, index, true, true);
            sift_errctx_pop((&raw mut ctx).cast());
            sift_maint_unlock(index);
        }
        let mut ca = SiftPmLeafArgs::default();
        ca.i[0] = 2;
        ca.i[1] = ROW_EXCLUSIVE_LOCK;
        ca.p[0] = index;
        ca.u[0] = 10;
        leaf_op(4, &mut ca)
    });
    n as isize as usize
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mops_sql_merge(ops: *const c_void, fcinfo: *mut c_void) -> usize {
    let mut n = 0 as c_int;
    pg_call(|| {
        let mut args = [0u64; 4];
        let _ = leaf_q(3, fcinfo, args.as_mut_ptr().cast(), 12);
        let force = args[0] > 1 && args[3] != 0;
        let mut wa = SiftPmLeafArgs::default();
        wa.i[0] = 2;
        wa.p[0] = c"sift.merge()".as_ptr().cast_mut().cast();
        wa.u[0] = 11;
        leaf_op(4, &mut wa)?;
        // SAFETY: `ops` is valid.
        let index = unsafe { sift_mops_open_maintain(ops, args[2] as u32) };
        let mut ctx = ErrCtxScratch([0; 256]);
        // SAFETY: `ops` is valid.
        let force_seals = unsafe { (*ops.cast::<CMaintOpsHead>()).force_seals };
        // SAFETY: `merge_locked` is at offset 56 of `SiftMaintOps`? Check via leaf or check null safely.
        // SAFETY: locks and promotes.
        unsafe {
            let _ = sift_maint_lock(index, true);
            sift_errctx_push((&raw mut ctx).cast(), rel_id(index));
            let _ = promote_locked(ops, index, force && force_seals, true);
        }
        let has_ml = leaf_q(4, ops, ptr::null(), 12) != 0;
        if has_ml {
            let mut ma = SiftPmLeafArgs::default();
            ma.i[0] = 2;
            ma.p[0] = ops.cast_mut();
            ma.p[1] = index;
            ma.u[0] = 18;
            ma.u[2] = u64::from(force);
            leaf_op(4, &mut ma)?;
            n = ma.u[1] as i64 as c_int;
        } else {
            loop {
                let mut ma = SiftPmLeafArgs::default();
                ma.i[0] = 3;
                ma.i[2] = i64::from(SIFT_GOAL_ANY);
                ma.p[0] = ops.cast_mut();
                ma.p[1] = index;
                ma.u[0] = u64::from(force && n == 0);
                ma.u[1] = 1;
                leaf_op(1, &mut ma)?;
                if ma.u[0] as c_int != SIFT_STEP_DONE {
                    break;
                }
                n += 1;
                let mut ia = SiftPmLeafArgs::default();
                ia.i[0] = 14;
                ia.u[0] = 5;
                leaf_op(1, &mut ia)?;
            }
        }
        // SAFETY: unlocks and cuts free end.
        unsafe {
            sift_errctx_pop((&raw mut ctx).cast());
            sift_maint_unlock(index);
            sift_mops_cut_free_end(ops, index);
        }
        let mut ca = SiftPmLeafArgs::default();
        ca.i[0] = 2;
        ca.i[1] = ROW_EXCLUSIVE_LOCK;
        ca.p[0] = index;
        ca.u[0] = 10;
        leaf_op(4, &mut ca)
    });
    n as isize as usize
}

fn ops_of_oid(indexoid: u32) -> Result<*const c_void, sift_host::SiftError> {
    let mut oa = SiftPmLeafArgs::default();
    oa.i[0] = 2;
    oa.u[0] = 16;
    oa.u[2] = u64::from(indexoid);
    leaf_op(4, &mut oa)?;
    let idx = oa.u[1] as usize as *mut c_void;
    // SAFETY: `idx` is valid.
    let ops = unsafe { sift_mops_of(idx) };
    if ops.is_null() {
        let rn = leaf_q(2, idx, ptr::null(), 17) as usize as *const c_char;
        // SAFETY: `rn` is a valid C string.
        let rns = unsafe { CStr::from_ptr(rn) }.to_string_lossy().into_owned();
        let mut ca = SiftPmLeafArgs::default();
        ca.i[0] = 2;
        ca.i[1] = ACCESS_SHARE_LOCK;
        ca.p[0] = idx;
        ca.u[0] = 9;
        let _ = leaf_op(4, &mut ca);
        return Err(err_sqlstate(
            b"42809",
            format!("\"{rns}\" is not a sift index"),
            "",
            "",
        ));
    }
    let mut ca = SiftPmLeafArgs::default();
    ca.i[0] = 2;
    ca.i[1] = ACCESS_SHARE_LOCK;
    ca.p[0] = idx;
    ca.u[0] = 9;
    leaf_op(4, &mut ca)?;
    Ok(ops)
}

pub(super) fn sql_f2_or_f1_maint(
    fcinfo: *mut c_void,
    label: &'static CStr,
    is_merge: bool,
) -> usize {
    let mut args = [0u64; 4];
    let _ = leaf_q(3, fcinfo, args.as_mut_ptr().cast(), 12);
    let oid = args[2] as u32;
    let force = is_merge && args[0] > 1 && args[3] != 0;
    let mut count = 0i32;
    let mut handled = false;
    pg_call(|| {
        let mut a = SiftPmLeafArgs::default();
        a.i[0] = 2;
        a.p[0] = label.as_ptr().cast_mut().cast();
        a.u[0] = 17;
        a.u[2] = u64::from(oid);
        a.u[3] = u64::from(force);
        leaf_op(4, &mut a)?;
        handled = a.u[1] != 0;
        count = if is_merge { a.i[2] } else { a.i[1] } as i32;
        Ok(())
    });
    if handled {
        return count as isize as usize;
    }
    let mut ops = ptr::null();
    pg_call(|| {
        ops = ops_of_oid(oid)?;
        Ok(())
    });
    // SAFETY: `ops` and `fcinfo` are valid.
    unsafe {
        if is_merge {
            sift_mops_sql_merge(ops, fcinfo)
        } else {
            sift_mops_sql_promote(ops, fcinfo)
        }
    }
}
