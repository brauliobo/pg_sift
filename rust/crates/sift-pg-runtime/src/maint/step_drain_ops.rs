use super::init_bgw_signals_and_table;
use super::pacer::sift_pacer_forget_db;
use super::runtime::{sift_maint_table, sift_maint_wake_here};
use super::sched::{sift_maint_reap, sift_maint_request_seq};
use super::step_drain::{DRAIN_HOOKED, SIFT_GOAL_ANY, SIFT_STEP_DONE, VAC_HOOKED};
use super::{
    ACCESS_SHARE_LOCK, SIFT_BGW_BUILD_OFFSET, SIFT_DSM_CODE_ID_BYTES, fetch_shmem_ptrs,
    maintenance_reads, my_db_id, my_proc_num, now_ts, pg_call, recovery_in_progress, rel_id,
    server_host_ptr, sift_dsm_code_id,
};
use crate::crt::dispatch::sift_xact_touch;
use crate::crt::errctx_extlock::{sift_errctx_pop, sift_errctx_push};
use crate::csys::dsmreg_entry::sift_dsm_find_build;
use crate::maint::core::{
    CMaintOpsHead, sift_maint_lock, sift_maint_unlock, sift_mops_cut_free_end,
    sift_mops_open_maintain,
};
use crate::maint::pg;
use crate::maint::pg::Request;
use crate::shm::maint::claim::{
    sift_maint_db_purge, sift_maint_part_purge_vacuum, sift_maint_rel_purge_vacuum,
};
use crate::shm::maint::db::{
    sift_maint_db_hold, sift_maint_db_release, sift_maint_db_workers, sift_maint_rel_claimed,
    sift_maint_rel_hold, sift_maint_rel_release,
};
use crate::shm::maint::types::CMaintTicket;
use crate::shm::manifest_epoch::sift_shm_manifest_invalidate_db;
use core::cell::Cell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};
use sift_pg_agg_plan::plan::bridge::support::err_sqlstate;
use sift_pg_agg_plan_cold::plan::maint::entry::{promote_locked, sift_mops_of};
use sift_pg_agg_plan_cold::plan::maint::step::{
    CBackendRelHold, sift_rs_drain_stack_full, sift_rs_drain_stack_pop, sift_rs_drain_stack_push,
    sift_rs_maint_build_matches, sift_rs_vac_holds_drain, sift_rs_vac_holds_empty,
    sift_rs_vac_holds_end, sift_rs_vac_holds_full, sift_rs_vac_holds_get_seq,
    sift_rs_vac_holds_has, sift_rs_vac_holds_promote_subxact, sift_rs_vac_holds_push,
    sift_rs_vac_holds_set_seq,
};
use sift_pg_base::abi::consts::ROW_EXCLUSIVE_LOCK;
use sift_pg_base::pg::externs;
/* ---- 2. Vacuum rel-hold PG hooks ---- */
fn rel_hold_release_matching(committed: bool, min_subxid: u32) {
    if sift_rs_vac_holds_empty() {
        return;
    }
    let mut drained = [CBackendRelHold::default(); 16];
    let n = unsafe { sift_rs_vac_holds_drain(min_subxid, drained.as_mut_ptr()) } as usize;
    let m = sift_maint_table();
    if n == 0 || m.is_null() {
        return;
    }
    pg_call(|| {
        for d in drained.iter().take(n) {
            let mut a = pg::MaintWakeHere {
                arg0: m.cast(),
                number1: 1,
                value1: u64::from(committed && d.settled),
                value2: u64::from(d.db),
                value3: u64::from(d.rel),
                value4: d.sweep_seq,
            };
            a.execute()?;
        }
        let mut wa = pg::MaintWakeHere {
            number1: 0,
            ..Default::default()
        };
        wa.execute()
    });
}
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
pub unsafe extern "C" fn sift_rs_maint_rel_vac_wait_body(
    m: *mut sift_abi::HostMaintTable,
    relid: u32,
) {
    pg_call(|| {
        let db = my_db_id();
        let host = server_host_ptr();
        while unsafe { sift_maint_rel_claimed(m, db, relid) } {
            let mut wa = pg::WaitEvent {
                number1: 5,
                value0: 1,
                ..Default::default()
            };
            wa.execute()?;
            let _ = unsafe { sift_maint_reap(m, host) };
        }
        Ok(())
    });
}
pub unsafe extern "C" fn sift_maint_rel_vacuum_begin(relid: u32, capture_cutoff: bool) -> bool {
    if relid == 0 || recovery_in_progress() || unsafe { externs::sift_pg_is_parallel_worker() } {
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
            let mut a = pg::ShmRegisterBeforeExit { number1: 3 };
            a.execute()?;
            let mut a = pg::XactCallback { number1: 1 };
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
    if !unsafe { sift_maint_rel_hold(m, host, db, relid, pno) } {
        let _ = unsafe { sift_maint_reap(m, host) };
        if !unsafe { sift_maint_rel_hold(m, host, db, relid, pno) } {
            return false;
        }
    }
    let sub = maintenance_reads::get_current_sub_transaction_id();
    let held = sift_rs_vac_holds_push(db, relid, sub);
    pg_call(|| {
        let mut ta = pg::RsMaintVaccleanupBodyCb {
            arg0: m.cast(),
            number1: 2,
            value1: u64::from(relid),
            ..Default::default()
        };
        ta.execute()
    });
    if capture_cutoff {
        sift_rs_vac_holds_set_seq(held, unsafe { sift_maint_request_seq(m) });
    }
    true
}
pub unsafe fn sift_maint_rel_vacuum_compacted(relid: u32, parts: *const c_void) {
    unsafe {
        let mut seq = 0u64;
        if sift_rs_vac_holds_get_seq(my_db_id(), relid, &mut seq) {
            sift_maint_part_purge_vacuum(sift_maint_table(), my_db_id(), relid, parts, seq);
        }
    }
}
pub unsafe extern "C" fn sift_maint_rel_vacuum_end(relid: u32, succeeded: bool, keep_hold: bool) {
    let mut seq = 0u64;
    let db = my_db_id();
    if relid == 0 || !sift_rs_vac_holds_end(db, relid, succeeded, keep_hold, &mut seq) {
        return;
    }
    let m = sift_maint_table();
    if !m.is_null() {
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
        let mut a = pg::MaintWakeHere {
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
        unsafe { sift_maint_db_release(sift_maint_table(), db) };
    }
    db != 0
}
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
            let _ = maintenance_reads::kill(act.pid);
            n += 1;
        }
    });
    n
}
pub unsafe extern "C" fn sift_rs_maint_drain_utility_cb(uargs: *mut c_void) {
    unsafe {
        pg_call(|| {
            let pstmt = *uargs.cast::<*mut c_void>();
            let mut ia = pg::CastNode {
                arg0: (pstmt).cast(),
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
                let mut pa = pg::PrevUtility {
                    arg0: (uargs).cast(),
                };
                pa.execute()?;
                if kind == 1 {
                    sift_maint_wake_here();
                }
                return Ok(());
            }
            if sift_rs_drain_stack_full() {
                return Err(sift_pg_agg_plan::plan::bridge::support::err_limit(
                    "more than 8 nested statements drop, copy or move a database",
                    "Run the statement outside the event trigger or function that runs it.",
                ));
            }
            if !DRAIN_HOOKED.with(Cell::get) {
                let mut ea = pg::ShmRegisterBeforeExit { number1: 4 };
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
                    let mut wa = pg::WaitEvent {
                        number1: 10,
                        value0: 1,
                        ..Default::default()
                    };
                    wa.execute()?;
                }
                let mut pa = pg::PrevUtility {
                    arg0: (uargs).cast(),
                };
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
        let mut a = pg::PrevUtility43::default();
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
        let mut a = pg::DsmCodeId {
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
    unsafe {
        let extra = maintenance_reads::bgw_extra();
        let build = extra.add(SIFT_BGW_BUILD_OFFSET);
        let local = sift_dsm_code_id();
        if sift_rs_maint_build_matches(build, local, SIFT_DSM_CODE_ID_BYTES) {
            return;
        }
        if *build != 0 {
            let inc = sift_dsm_find_build(c"sift_maint".as_ptr(), build, ptr::null_mut());
            if !inc.is_null() && (*inc.cast::<AtomicU32>()).swap(1, Ordering::AcqRel) != 0 {
                let _ = maintenance_reads::proc_exit(0);
                return;
            }
        }
        pg_call(|| {
            let mut la = pg::SiftDamageOtherData {
                arg0: (local.cast_mut()).cast(),
                arg1: (build.cast_mut()).cast(),
                number1: 4,
                ..Default::default()
            };
            la.execute()
        });
        let _ = maintenance_reads::proc_exit(0);
    }
}
pub extern "C" fn sift_rs_maint_startup_rescan_main() {
    let m = init_bgw_signals_and_table(1);
    if m.is_null() {
        return;
    }
    pg_call(|| {
        let mut a = pg::ShmExitAfterConnect42::default();
        a.execute()?;
        let mut a = pg::SetCurrentStatementStartTimestamp::default();
        a.execute()?;
        let mut a = pg::PushActiveSnapshot::default();
        a.execute()?;
        let mut sa = pg::MaintRescanDatabase { arg0: m.cast() };
        sa.execute()?;
        let mut a = pg::PopActiveSnapshot::default();
        a.execute()?;
        let mut a = pg::CommitTransactionCommand::default();
        a.execute()
    });
    let l = unsafe { (*fetch_shmem_ptrs(m)[5].cast::<AtomicU32>()).load(Ordering::Relaxed) };
    if l != 0 {
        if let Some(wake) = unsafe { (*server_host_ptr()).wake } {
            unsafe { wake((l as i32) - 1) };
        }
    }
    let _ = maintenance_reads::proc_exit(0);
}
#[repr(C, align(8))]
struct ErrCtxScratch([u8; 256]);
pub unsafe extern "C" fn sift_mops_sql_promote(
    ops: *const sift_abi::HostMaintOps,
    fcinfo: *mut sift_abi::HostCallInfo,
) -> usize {
    let mut args = [0u64; 4];
    let _ = unsafe { maintenance_reads::pg_nargs(fcinfo.cast(), args.as_mut_ptr().cast()) };
    pg_call(|| {
        // SAFETY: `sift_require_writable` runs inside `PG_TRY`.
        unsafe {
            sift_pg_base::pg::pg_try_call(|| {
                crate::crt::host::sql_inspect::sift_require_writable(c"sift.promote()".as_ptr());
            })
        }
    });
    let index = unsafe { sift_mops_open_maintain(ops, args[2] as u32) };
    let mut ctx = ErrCtxScratch([0; 256]);
    let n = unsafe {
        let _ = sift_maint_lock(index.cast(), true);
        sift_errctx_push((&raw mut ctx).cast(), rel_id(index));
        let n = promote_locked(ops, index.cast(), true, true);
        sift_errctx_pop((&raw mut ctx).cast());
        sift_maint_unlock(index.cast());
        n
    };
    // SAFETY: `index` is a valid open index relation held with `ROW_EXCLUSIVE_LOCK`.
    unsafe { sift_pg_base::pg::externs::index_close(index.cast(), ROW_EXCLUSIVE_LOCK) };
    n as isize as usize
}
pub unsafe extern "C" fn sift_mops_sql_merge(
    ops: *const sift_abi::HostMaintOps,
    fcinfo: *mut sift_abi::HostCallInfo,
) -> usize {
    unsafe {
        let mut n: c_int = 0;
        let mut args = [0u64; 4];
        let _ = maintenance_reads::pg_nargs(fcinfo.cast(), args.as_mut_ptr().cast());
        let force = args[0] > 1 && args[3] != 0;
        pg_call(|| {
            // SAFETY: `sift_require_writable` runs inside `PG_TRY`.
            sift_pg_base::pg::pg_try_call(|| {
                crate::crt::host::sql_inspect::sift_require_writable(c"sift.merge()".as_ptr());
            })
        });
        let index = sift_mops_open_maintain(ops, args[2] as u32);
        let mut ctx = ErrCtxScratch([0; 256]);
        let force_seals = (*ops.cast::<CMaintOpsHead>()).force_seals;
        {
            let _ = sift_maint_lock(index.cast(), true);
            sift_errctx_push((&raw mut ctx).cast(), rel_id(index));
            let _ = promote_locked(ops, index.cast(), force && force_seals, true);
        }
        pg_call(|| {
            let has_ml = maintenance_reads::has_merge_callback(ops.cast()) != 0;
            if has_ml {
                let mut ma = pg::MergeLocked {
                    arg0: ops.cast_mut().cast(),
                    arg1: (index).cast(),
                    value1: 0,
                    value2: u64::from(force),
                };
                ma.execute()?;
                n = ma.value1 as i64 as i32;
            } else {
                loop {
                    let mut ma = pg::MergeNext {
                        arg0: ops.cast_mut().cast(),
                        arg1: (index).cast(),
                        number2: i64::from(SIFT_GOAL_ANY),
                        value0: u64::from(force && n == 0),
                        value1: 1,
                        ..Default::default()
                    };
                    ma.execute()?;
                    if ma.value0 as i32 != SIFT_STEP_DONE {
                        break;
                    }
                    n += 1;
                    let mut ia = pg::CheckForInterrupts::default();
                    ia.execute()?;
                }
            }
            sift_errctx_pop((&raw mut ctx).cast());
            sift_maint_unlock(index.cast());
            sift_mops_cut_free_end(ops, index.cast());
            // SAFETY: `index` is a valid open index relation held with `ROW_EXCLUSIVE_LOCK`.
            sift_pg_base::pg::externs::index_close(index.cast(), ROW_EXCLUSIVE_LOCK);
            Ok(())
        });
        n as isize as usize
    }
}
fn ops_of_oid(indexoid: u32) -> Result<*const sift_abi::HostMaintOps, sift_host::SiftError> {
    let mut oa = pg::RelMustExist {
        value1: 0,
        value2: u64::from(indexoid),
    };
    oa.execute()?;
    let idx = oa.value1 as usize as *mut c_void;
    let ops = unsafe { sift_mops_of(idx.cast()) };
    if ops.is_null() {
        let rn = unsafe { maintenance_reads::relation_get_relation_name(idx) };
        let rns = unsafe { CStr::from_ptr(rn) }.to_string_lossy().into_owned();
        // SAFETY: `idx` is an open relation held with `ACCESS_SHARE_LOCK`.
        unsafe { sift_pg_base::pg::externs::relation_close(idx.cast(), ACCESS_SHARE_LOCK) };
        return Err(err_sqlstate(
            b"42809",
            format!("\"{rns}\" is not a sift index"),
            "",
            "",
        ));
    }
    // SAFETY: `idx` is an open relation held with `ACCESS_SHARE_LOCK`.
    unsafe { sift_pg_base::pg::externs::relation_close(idx.cast(), ACCESS_SHARE_LOCK) };
    Ok(ops.cast())
}
pub(super) fn sql_f2_or_f1_maint(
    fcinfo: *mut sift_abi::HostCallInfo,
    label: &'static CStr,
    is_merge: bool,
) -> usize {
    let mut args = [0u64; 4];
    let _ = unsafe { maintenance_reads::pg_nargs(fcinfo.cast(), args.as_mut_ptr().cast()) };
    let oid = args[2] as u32;
    let force = is_merge && args[0] > 1 && args[3] != 0;
    let mut count = 0i32;
    let mut handled = false;
    pg_call(|| {
        let (mut promoted, mut merged) = (0i32, 0i32);
        // SAFETY: `sift_maintain_f2` runs inside `PG_TRY`.
        handled = unsafe {
            sift_pg_base::pg::pg_try_call(|| {
                crate::crt::host::sql::sift_maintain_f2(
                    oid,
                    label.as_ptr(),
                    force,
                    &raw mut promoted,
                    &raw mut merged,
                )
            })
        }?;
        count = if is_merge { merged } else { promoted };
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
    unsafe {
        if is_merge {
            sift_mops_sql_merge(ops, fcinfo)
        } else {
            sift_mops_sql_promote(ops, fcinfo)
        }
    }
}
