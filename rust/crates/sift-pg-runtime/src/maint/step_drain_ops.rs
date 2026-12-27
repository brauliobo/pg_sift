//! Rust replacement for `maint_step_host.c`:
//! Step lock-waiter/cap-yield checks, `sift_maint_step`, error classification/handling,
//! vacuum rel-hold PG hooks, ProcessUtility drain hook, worker build check, startup
//! rescan worker, and SQL `sift.promote()` / `sift.merge()`.

use super::maintenance_pg::{self, Request};
use core::cell::Cell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};

use crate::crt::dispatch::sift_xact_touch;
use crate::crt::errctx_extlock::{sift_errctx_pop, sift_errctx_push};
use crate::csys::dsmreg_entry::sift_dsm_find_build;
use crate::shm::maint_claim::{
    sift_maint_db_purge, sift_maint_part_purge_vacuum, sift_maint_rel_purge_vacuum,
};
use crate::shm::maint_db::{
    sift_maint_db_hold, sift_maint_db_release, sift_maint_db_workers, sift_maint_rel_claimed,
    sift_maint_rel_hold, sift_maint_rel_release,
};
use crate::shm::maint_types::CMaintTicket;
use crate::shm::shm_manifest_epoch::sift_shm_manifest_invalidate_db;
use sift_pg_agg_plan::plan::bridge::pg_common::err_sqlstate;
use sift_pg_agg_plan::plan::maint::entry::{promote_locked, sift_mops_of};
use sift_pg_agg_plan::plan::maint::step::{
    CBackendRelHold, sift_rs_drain_stack_full, sift_rs_drain_stack_pop, sift_rs_drain_stack_push,
    sift_rs_maint_build_matches, sift_rs_vac_holds_drain, sift_rs_vac_holds_empty,
    sift_rs_vac_holds_end, sift_rs_vac_holds_full, sift_rs_vac_holds_get_seq,
    sift_rs_vac_holds_has, sift_rs_vac_holds_promote_subxact, sift_rs_vac_holds_push,
    sift_rs_vac_holds_set_seq,
};

use super::core_ops::{
    CMaintOpsHead, sift_maint_lock, sift_maint_unlock, sift_mops_cut_free_end,
    sift_mops_open_maintain,
};
use super::pacer::sift_pacer_forget_db;
use super::runtime::{sift_maint_table, sift_maint_wake_here};
use super::sched::{sift_maint_reap, sift_maint_request_seq};
use super::{
    ACCESS_SHARE_LOCK, ROW_EXCLUSIVE_LOCK, SIFT_BGW_BUILD_OFFSET, SIFT_DSM_CODE_ID_BYTES,
    fetch_shmem_ptrs, leaf_q, my_db_id, my_proc_num, now_ts, pg_call, recovery_in_progress, rel_id,
    server_host_ptr, sift_dsm_code_id,
};

use super::init_bgw_signals_and_table;
use super::step_drain::{DRAIN_HOOKED, SIFT_GOAL_ANY, SIFT_STEP_DONE, VAC_HOOKED};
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
            let mut a = maintenance_pg::MaintWakeHere {
                arg0: m.cast(),
                number1: 1,
                value1: u64::from(committed && d.settled),
                value2: u64::from(d.db),
                value3: u64::from(d.rel),
                value4: d.sweep_seq,
            };
            a.execute()?;
        }
        let mut wa = maintenance_pg::MaintWakeHere {
            number1: 0,
            ..Default::default()
        };
        wa.execute()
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
pub unsafe extern "C" fn sift_rs_maint_rel_vac_wait_body(
    m: *mut sift_abi::HostMaintTable,
    relid: u32,
) {
    pg_call(|| {
        let db = my_db_id();
        let host = server_host_ptr();
        // SAFETY: `m` and `host` are valid.
        while unsafe { sift_maint_rel_claimed(m, db, relid) } {
            let mut wa = maintenance_pg::WaitEvent {
                number1: 5,
                value0: 1,
                ..Default::default()
            };
            wa.execute()?;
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
            let mut a = maintenance_pg::ShmRegisterBeforeExit { number1: 3 };
            a.execute()?;
            let mut a = maintenance_pg::XactCallback { number1: 1 };
            a.execute()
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
        let mut ta = maintenance_pg::RsMaintVaccleanupBodyCb {
            arg0: m.cast(),
            number1: 2,
            value1: u64::from(relid),
            ..Default::default()
        };
        ta.execute()
    });
    if capture_cutoff {
        // SAFETY: `m` is valid.
        sift_rs_vac_holds_set_seq(held, unsafe { sift_maint_request_seq(m) });
    }
    true
}

pub unsafe fn sift_maint_rel_vacuum_compacted(relid: u32, parts: *const c_void) {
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
    if relid == 0 || !sift_rs_vac_holds_end(db, relid, succeeded, keep_hold, &mut seq) {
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

pub fn sift_maint_wake_quiet() {
    pg_call(|| {
        let mut a = maintenance_pg::MaintWakeHere {
            number1: 0,
            ..Default::default()
        };
        a.execute()
    });
}

fn drain_release_one() -> bool {
    let mut db = 0u32;
    if !sift_rs_drain_stack_pop(&mut db) {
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
    let mut n: c_int = 0;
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        pg_call(|| {
            let pstmt = *uargs.cast::<*mut c_void>();
            let mut ia = maintenance_pg::CastNode {
                arg0: (pstmt),
                ..Default::default()
            };
            ia.execute()?;
            let kind = ia.value1;
            let db = ia.value2 as u32;
            let m = if db != 0 {
                sift_maint_table()
            } else {
                ptr::null_mut()
            };
            if m.is_null() {
                let mut pa = maintenance_pg::PrevUtility { arg0: (uargs) };
                pa.execute()?;
                if kind == 1 {
                    sift_maint_wake_here();
                }
                return Ok(());
            }
            if sift_rs_drain_stack_full() {
                return Err(sift_pg_agg_plan::plan::bridge::pg_common::err_limit(
                    "more than 8 nested statements drop, copy or move a database",
                    "Run the statement outside the event trigger or function that runs it.",
                ));
            }
            if !DRAIN_HOOKED.with(Cell::get) {
                let mut ea = maintenance_pg::ShmRegisterBeforeExit { number1: 4 };
                ea.execute()?;
                DRAIN_HOOKED.with(|h| h.set(true));
            }
            let held = sift_maint_db_hold(m, db);
            let _ = sift_rs_drain_stack_push(if held { db } else { 0 });
            let body = (|| -> Result<(), sift_host::SiftError> {
                let until = now_ts() + 5_000_000;
                while terminate_sift_workers(db) + sift_maint_db_workers(m, db) > 0
                    && now_ts() < until
                {
                    let mut wa = maintenance_pg::WaitEvent {
                        number1: 10,
                        value0: 1,
                        ..Default::default()
                    };
                    wa.execute()?;
                }
                let mut pa = maintenance_pg::PrevUtility { arg0: (uargs) };
                pa.execute()?;
                if kind == 2 || kind == 3 {
                    sift_maint_db_purge(m, db);
                    sift_shm_manifest_invalidate_db(db);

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
}

pub(crate) fn sift_maint_drain_install() {
    pg_call(|| {
        let mut a = maintenance_pg::PrevUtility43::default();
        a.execute()
    });
}

/* ---- 4. Startup Rescan, Worker Build Check, SQL Promote & Merge ---- */

pub unsafe fn sift_maint_spawn_dynamic(
    fn_name: *const c_char,
    name: *const c_char,
    btype: *const c_char,
    db: u32,
    t: *const CMaintTicket,
) -> bool {
    let mut ok = false;
    pg_call(|| {
        let mut a = maintenance_pg::DsmCodeId {
            arg0: (fn_name.cast_mut()).cast(),
            arg1: (name.cast_mut()).cast(),
            arg2: (btype.cast_mut()).cast(),
            arg3: (t.cast_mut()).cast(),
            value0: 1,
            value1: u64::from(db),
            ..Default::default()
        };
        a.execute()?;
        ok = a.value2 != 0;
        Ok(())
    });
    ok
}

pub fn sift_maint_check_worker_build() {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let extra = leaf_q(2, ptr::null(), ptr::null(), 11) as usize as *const c_char;
        let build = extra.add(SIFT_BGW_BUILD_OFFSET);
        let local = sift_dsm_code_id();
        if sift_rs_maint_build_matches(build, local, SIFT_DSM_CODE_ID_BYTES) {
            return;
        }
        if *build != 0 {
            let inc = sift_dsm_find_build(c"sift_maint".as_ptr(), build, ptr::null_mut());
            if !inc.is_null() && (*inc.cast::<AtomicU32>()).swap(1, Ordering::AcqRel) != 0 {
                let _ = leaf_q(3, ptr::null(), ptr::null(), 6);
                return;
            }
        }
        pg_call(|| {
            let mut la = maintenance_pg::SiftDamageOtherData {
                arg0: (local.cast_mut()).cast(),
                arg1: (build.cast_mut()).cast(),
                number1: 4,
                ..Default::default()
            };
            la.execute()
        });
        let _ = leaf_q(3, ptr::null(), ptr::null(), 6);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_maint_startup_rescan_main() {
    let m = init_bgw_signals_and_table(1);
    if m.is_null() {
        return;
    }
    pg_call(|| {
        let mut a = maintenance_pg::ShmExitAfterConnect42::default();
        a.execute()?;
        let mut a = maintenance_pg::SetCurrentStatementStartTimestamp::default();
        a.execute()?;
        let mut a = maintenance_pg::PushActiveSnapshot::default();
        a.execute()?;
        let mut sa = maintenance_pg::MaintRescanDatabase { arg0: m.cast() };
        sa.execute()?;
        let mut a = maintenance_pg::PopActiveSnapshot::default();
        a.execute()?;
        let mut a = maintenance_pg::CommitTransactionCommand::default();
        a.execute()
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
pub unsafe extern "C" fn sift_mops_sql_promote(
    ops: *const sift_abi::HostMaintOps,
    fcinfo: *mut sift_abi::HostCallInfo,
) -> usize {
    let mut n: c_int = 0;
    pg_call(|| {
        let mut args = [0u64; 4];
        let _ = leaf_q(3, fcinfo.cast(), args.as_mut_ptr().cast(), 12);
        let mut wa = maintenance_pg::RequireWritable {
            arg0: (c"sift.promote()".as_ptr().cast_mut()).cast(),
        };
        wa.execute()?;
        // SAFETY: `ops` is valid.
        let index = unsafe { sift_mops_open_maintain(ops, args[2] as u32) };
        let mut ctx = ErrCtxScratch([0; 256]);
        // SAFETY: locks, promotes, unlocks.
        unsafe {
            let _ = sift_maint_lock(index.cast(), true);
            sift_errctx_push((&raw mut ctx).cast(), rel_id(index));
            n = promote_locked(ops, index.cast(), true, true);
            sift_errctx_pop((&raw mut ctx).cast());
            sift_maint_unlock(index.cast());
        }
        let mut ca = maintenance_pg::IndexClose {
            arg0: (index),
            number1: ROW_EXCLUSIVE_LOCK,
        };
        ca.execute()
    });
    n as isize as usize
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mops_sql_merge(
    ops: *const sift_abi::HostMaintOps,
    fcinfo: *mut sift_abi::HostCallInfo,
) -> usize {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut n: c_int = 0;
        pg_call(|| {
            let mut args = [0u64; 4];
            let _ = leaf_q(3, fcinfo.cast(), args.as_mut_ptr().cast(), 12);
            let force = args[0] > 1 && args[3] != 0;
            let mut wa = maintenance_pg::RequireWritable {
                arg0: (c"sift.merge()".as_ptr().cast_mut()).cast(),
            };
            wa.execute()?;
            let index = sift_mops_open_maintain(ops, args[2] as u32);
            let mut ctx = ErrCtxScratch([0; 256]);
            let force_seals = (*ops.cast::<CMaintOpsHead>()).force_seals;
            {
                let _ = sift_maint_lock(index.cast(), true);
                sift_errctx_push((&raw mut ctx).cast(), rel_id(index));
                let _ = promote_locked(ops, index.cast(), force && force_seals, true);
            }
            let has_ml = leaf_q(4, ops.cast(), ptr::null(), 12) != 0;
            if has_ml {
                let mut ma = maintenance_pg::MergeLocked {
                    arg0: ops.cast_mut().cast(),
                    arg1: (index),
                    value1: 0,
                    value2: u64::from(force),
                };
                ma.execute()?;
                n = ma.value1 as i64 as c_int;
            } else {
                loop {
                    let mut ma = maintenance_pg::MergeNext {
                        arg0: ops.cast_mut().cast(),
                        arg1: (index),
                        number2: i64::from(SIFT_GOAL_ANY),
                        value0: u64::from(force && n == 0),
                        value1: 1,
                        ..Default::default()
                    };
                    ma.execute()?;
                    if ma.value0 as c_int != SIFT_STEP_DONE {
                        break;
                    }
                    n += 1;
                    let mut ia = maintenance_pg::CheckForInterrupts::default();
                    ia.execute()?;
                }
            }

            sift_errctx_pop((&raw mut ctx).cast());
            sift_maint_unlock(index.cast());
            sift_mops_cut_free_end(ops, index.cast());

            let mut ca = maintenance_pg::IndexClose {
                arg0: (index),
                number1: ROW_EXCLUSIVE_LOCK,
            };
            ca.execute()
        });
        n as isize as usize
    }
}

fn ops_of_oid(indexoid: u32) -> Result<*const sift_abi::HostMaintOps, sift_host::SiftError> {
    let mut oa = maintenance_pg::RelMustExist {
        value1: 0,
        value2: u64::from(indexoid),
    };
    oa.execute()?;
    let idx = oa.value1 as usize as *mut c_void;
    // SAFETY: `idx` is valid.
    let ops = unsafe { sift_mops_of(idx.cast()) };
    if ops.is_null() {
        let rn = leaf_q(2, idx, ptr::null(), 17) as usize as *const c_char;
        // SAFETY: `rn` is a valid C string.
        let rns = unsafe { CStr::from_ptr(rn) }.to_string_lossy().into_owned();
        let mut ca = maintenance_pg::RelationClose {
            arg0: (idx),
            number1: i64::from(ACCESS_SHARE_LOCK),
        };
        let _ = ca.execute();
        return Err(err_sqlstate(
            b"42809",
            format!("\"{rns}\" is not a sift index"),
            "",
            "",
        ));
    }
    let mut ca = maintenance_pg::RelationClose {
        arg0: (idx),
        number1: i64::from(ACCESS_SHARE_LOCK),
    };
    ca.execute()?;
    Ok(ops.cast())
}

pub(super) fn sql_f2_or_f1_maint(
    fcinfo: *mut sift_abi::HostCallInfo,
    label: &'static CStr,
    is_merge: bool,
) -> usize {
    let mut args = [0u64; 4];
    let _ = leaf_q(3, fcinfo.cast(), args.as_mut_ptr().cast(), 12);
    let oid = args[2] as u32;
    let force = is_merge && args[0] > 1 && args[3] != 0;
    let mut count = 0i32;
    let mut handled = false;
    pg_call(|| {
        let mut a = maintenance_pg::MaintainF2 {
            arg0: (label.as_ptr().cast_mut()).cast(),
            value1: 0,
            value2: u64::from(oid),
            value3: u64::from(force),
            ..Default::default()
        };
        a.execute()?;
        handled = a.value1 != 0;
        count = if is_merge { a.number2 } else { a.number1 } as i32;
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
