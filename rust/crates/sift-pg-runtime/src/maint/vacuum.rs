use super::pacer::sift_pacer_defer;
use super::runtime::sift_maint_enqueue_here;
use super::step_drain::{sift_maint_rel_vacuum_begin, sift_maint_rel_vacuum_end};
use super::{
    EXCLUSIVE_LOCK, RELPERSISTENCE_TEMP, SIFT_JOB_VACUUM, SIFT_WK_BM25_READ_PROMOTE, maint_opts,
    maintenance_reads, my_db_id, pg_call, recovery_in_progress, rel_id, sift_dir_clear_order,
    sift_dir_free, sift_xid_unassignable,
};
use crate::abi::consts::XACT_EVENT_PRE_COMMIT;
use crate::crt::dispatch::sift_xact_touch;
use crate::crt::errctx_extlock::{sift_errctx_pop, sift_errctx_push};
use crate::crt::progress_ops::sift_progress_end;
use crate::crt::worker::sift_worker_paced;
use crate::f1::store::space_ops::{sift_maint_cut_lock_busy, sift_maint_online_fallback};
use crate::f1::store::types::CSiftSegEntry;
use crate::maint::core::{
    CMaintOpsHead, maint_lock_mode, maint_unlock_mode, sift_maint_lock, sift_maint_unlock,
};
use crate::maint::pg;
use crate::maint::pg::Request;
use crate::runtime::maint::policy::{
    sift_rs_vacuum_parallel_defer, sift_rs_vacuum_rewrite_budget, sift_rs_vacuum_rewrite_cap,
};
use crate::shm::maint::types::{
    CMaintReq, SIFT_MAINT_TIER_DEFAULT, SIFT_MK_BM25_MERGE, SIFT_TIER_P3,
};
use core::cell::{Cell, RefCell};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::DEBUG1;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_plan_cold::plan::maint::entry::promote_locked;
use sift_pg_agg_plan_cold::plan::maint::orch_ext::sift_rs_maint_vacuum_merge;
use sift_pg_agg_plan_cold::plan::maint::step::sift_maint_step_cold_admitted;
use sift_pg_base::pg::externs;
use sift_pg_base::pg::mcxt;
use sift_pg_base::sys;
use sift_pg_f2_storage::storage::common::{pg_alloc_cur, pg_mcxt_delete};
#[repr(C)]
#[derive(Copy, Clone)]
struct CBulkDelete {
    ops: *const c_void,
    info: *mut CIndexVacuumInfo,
    stats: *mut CIndexBulkDeleteResult,
    callback: *const c_void,
    callback_state: *mut c_void,
    caller: *mut c_void,
}
#[repr(C)]
#[derive(Copy, Clone)]
struct CVacuumCleanup {
    ops: *const sift_abi::HostMaintOps,
    info: *mut CIndexVacuumInfo,
    stats: *mut CIndexBulkDeleteResult,
    skipped: bool,
}
pub use sift_pg_f2_storage::host::{CIndexBulkDeleteResult, CIndexVacuumInfo};
#[derive(Copy, Clone)]
struct OwedItem {
    index: u32,
    heap: u32,
    message_level: c_int,
    space: unsafe extern "C" fn(*mut HostRel, *const c_void, c_int),
    arg: *const c_void,
}
#[repr(C)]
struct OwedRun {
    space: unsafe extern "C" fn(*mut HostRel, *const c_void, c_int),
    arg: *const c_void,
    message_level: c_int,
    index: *mut HostRel,
}
sift_pg_base::pg_backend_local! {
    static VAC_OWED: RefCell<Vec<OwedItem>> = const { RefCell::new(Vec::new()) };
    static OWED_HOOKED: Cell<bool> = const { Cell::new(false) };
}
pub unsafe fn host_vac_ops_flags(
    ops: *const sift_abi::HostMaintOps,
    to_fixed_point: *mut bool,
    has_budget: *mut bool,
) {
    unsafe {
        let h = &*ops.cast::<CMaintOpsHead>();
        *to_fixed_point = h.vacuum_to_fixed_point;
        *has_budget = h.vacuum_budget;
    }
}
pub unsafe fn host_vac_budget_try(limit_out: *mut u64, _err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { *limit_out = sift_vacuum_rewrite_budget(false) };
    SiftStatus::Ok
}
pub unsafe fn host_vac_say_deferred_try(
    msg_level: c_int,
    written: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = pg::Ereport {
        number2: i64::from(msg_level),
        value1: written,
    };
    unsafe { a.call(err) }
}
pub unsafe fn host_claim_wait_try(
    index: *mut HostRel,
    generation: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = pg::Claim {
        arg0: (index).cast(),
        value0: generation,
    };
    unsafe { a.call(err) }
}
/* ---- bulkdelete / vacuumcleanup ---- */
#[repr(C, align(8))]
struct Scratch256([u8; 256]);
fn quarantine_run<T>(index: *mut c_void, kind: i64, state: &mut T) -> Result<(), SiftError> {
    pg::QuarantineRun {
        arg0: index.cast(),
        arg1: ptr::from_mut(state).cast(),
        number1: kind,
        ..Default::default()
    }
    .execute()
}
fn vac_alloc_switch_ctx() -> Result<(*mut c_void, *mut c_void), SiftError> {
    let mut ca = pg::MemAllocsetCreate {
        arg0: unsafe { mcxt::mcxt_current() }.cast(),
        arg1: (ptr::null_mut::<c_void>()).cast(),
        arg2: (c"sift index vacuum".as_ptr().cast_mut()).cast(),
        ..Default::default()
    };
    ca.execute()?;
    let cx = ca.arg1;
    let mut sw = pg::MemAllocsetCreate {
        arg0: (cx),
        number1: 1,
        ..Default::default()
    };
    sw.execute()?;
    Ok((cx.cast(), sw.arg1.cast()))
}
pub unsafe extern "C" fn sift_rs_maint_bulkdelete_cb(arg: *mut c_void) {
    unsafe {
        pg_call(|| {
            let bd = &mut *arg.cast::<CBulkDelete>();
            let (index, report_prog, removed) = (
                (*bd.info).index,
                sys::pg_ivinfo_report_progress(bd.info.cast()),
                (*bd.stats).tuples_removed,
            );
            let (cx, old) = vac_alloc_switch_ctx()?;
            let mut mt = Scratch256([0; 256]);
            let mut ctx = Scratch256([0; 256]);
            let mut mi = pg::MemInitSub {
                arg0: (&raw mut mt).cast(),
                arg1: (cx).cast(),
            };
            mi.execute()?;
            let _ = sift_maint_lock(index, true);
            sift_errctx_push((&raw mut ctx).cast(), rel_id(index.cast()));
            let mut da = pg::DirRead {
                arg0: (index).cast(),
                ..Default::default()
            };
            da.execute()?;
            let (snap, nsegs, segs) = (da.arg1, da.number1 as i32, da.arg2.cast::<CSiftSegEntry>());
            let mut order: Vec<c_int> = vec![0; (nsegs.max(1)) as usize];
            let n = sift_dir_clear_order(snap.cast_const().cast(), order.as_mut_ptr());
            let mut out = false;
            for &ord in order.iter().take(n.max(0) as usize) {
                let mut ba = pg::IndexKnownOut {
                    arg0: (arg).cast(),
                    arg1: (snap),
                    number1: i64::from(ord),
                    ..Default::default()
                };
                ba.execute()?;
                if ba.value1 != 0 {
                    out = true;
                    break;
                }
                #[cfg(feature = "testing")]
                // SAFETY: `mt` is a valid initialized `HostMemTracker`; runs inside `PG_TRY`.
                sift_pg_base::pg::pg_try_call(|| {
                    crate::crt::test::mem_leak::sift_mem_assert_within((&raw mut mt).cast());
                })?;
            }
            if !out && !report_prog {
                for i in 0..nsegs {
                    if (*segs.add(i as usize)).kind == 4 {
                        let mut ta = pg::BulkdeleteTomb {
                            arg0: (arg).cast(),
                            arg1: (snap),
                            number1: i64::from(i),
                        };
                        ta.execute()?;
                    }
                }
            }
            if (*bd.stats).tuples_removed > removed && !out {
                let mut ua = pg::DirUpdate {
                    arg0: (index).cast(),
                };
                ua.execute()?;
            }
            sift_errctx_pop((&raw mut ctx).cast());
            sift_maint_unlock(index);
            sift_dir_free(snap.cast());
            let mut sw = pg::MemAllocsetCreate {
                arg0: (old).cast(),
                number1: 1,
                ..Default::default()
            };
            sw.execute()?;
            pg_mcxt_delete(cx.cast());
            if out {
                sift_pg_agg_plan_cold::plan::maint::entry::sift_quarantine_stopped(index, 10);
            }
            Ok(())
        });
    }
}
pub unsafe extern "C" fn sift_mops_bulkdelete(
    ops: *const c_void,
    info: *mut CIndexVacuumInfo,
    mut stats: *mut CIndexBulkDeleteResult,
    callback: *const c_void,
    callback_state: *mut c_void,
) -> *mut CIndexBulkDeleteResult {
    pg_call(|| {
        if stats.is_null() {
            stats = pg_alloc_cur(size_of::<CIndexBulkDeleteResult>(), true)?.cast();
        }
        let mut bd = CBulkDelete {
            ops,
            info,
            stats,
            callback,
            callback_state,
            caller: unsafe { externs::CurrentResourceOwner.cast() },
        };
        quarantine_run(unsafe { (*info).index.cast() }, 0, &mut bd)
    });
    stats
}
pub extern "C" fn sift_vacuum_rewrite_cap() -> u64 {
    sift_rs_vacuum_rewrite_cap(maintenance_reads::vacuum_rewrite_limit() as i64 as i32)
}
pub extern "C" fn sift_vacuum_rewrite_budget(aggressive: bool) -> u64 {
    sift_rs_vacuum_rewrite_budget(
        maintenance_reads::vacuum_rewrite_limit() as i64 as i32,
        aggressive,
        maintenance_reads::am_auto_vacuum_worker_process() != 0,
    )
}
pub extern "C" fn sift_vacuum_say_deferred(message_level: c_int, written: u64) {
    pg_call(|| {
        let mut a = pg::Ereport {
            number2: i64::from(message_level),
            value1: written,
        };
        a.execute()
    });
}
#[repr(C)]
struct VacCleanupState {
    vc: *mut CVacuumCleanup,
    cx: *mut c_void,
    old: *mut c_void,
    relid: u32,
    vac_hold: bool,
    keep_hold: bool,
    vac_succeeded: bool,
}
pub unsafe extern "C" fn sift_rs_maint_vaccleanup_body_cb(arg: *mut c_void) {
    unsafe {
        pg_call(|| {
            let st = &mut *arg.cast::<VacCleanupState>();
            let vc = &mut *st.vc;
            let (index, msg_level) = ((*vc.info).index, (*vc.info).message_level);
            let mut mt = Scratch256([0; 256]);
            let mut ctx = Scratch256([0; 256]);
            let mut mi = pg::MemInitSub {
                arg0: (&raw mut mt).cast(),
                arg1: (st.cx).cast(),
            };
            mi.execute()?;
            let (step_lock, worker_kind) = {
                let h = &*vc.ops.cast::<CMaintOpsHead>();
                (h.step_lock, h.worker)
            };
            let _ = maint_lock_mode(index, true, step_lock);
            sift_errctx_push((&raw mut ctx).cast(), st.relid);
            let mut pa = pg::ProgressBegin {
                arg0: (index).cast(),
                arg1: (c"promote".as_ptr().cast_mut()).cast(),
                number1: i64::from(SIFT_JOB_VACUUM),
                ..Default::default()
            };
            pa.execute()?;
            let began = pa.value0 != 0;
            let mut va = pg::VacuumSeal {
                arg0: vc.ops.cast_mut().cast(),
                arg2: (index).cast(),
            };
            va.execute()?;
            let _ = promote_locked(vc.ops, index, false, false);
            let mut va = pg::VacuumLog {
                arg0: vc.ops.cast_mut().cast(),
                arg1: (vc.info).cast(),
                arg2: (index).cast(),
                ..Default::default()
            };
            va.value1 = u64::from(vc.skipped);
            va.execute()?;
            pa.number1 = -1;
            pa.arg1 = c"merge".as_ptr().cast_mut().cast();
            pa.execute()?;
            let mut ti = [0u64; 6];
            let _ = maintenance_reads::strstr(ptr::null(), ti.as_mut_ptr().cast());
            let mut limited = false;
            if ti[4] == 0 {
                sift_rs_maint_vacuum_merge(vc.ops, index, msg_level, &mut limited)?;
            }
            #[cfg(feature = "testing")]
            // SAFETY: `mt` is a valid initialized `HostMemTracker`; runs inside `PG_TRY`.
            sift_pg_base::pg::pg_try_call(|| {
                crate::crt::test::mem_leak::sift_mem_assert_within((&raw mut mt).cast());
            })?;
            let mut va = pg::SiftTestGate {
                arg0: vc.ops.cast_mut().cast(),
                arg2: (index).cast(),
            };
            va.execute()?;
            if step_lock != EXCLUSIVE_LOCK {
                maint_unlock_mode(index, step_lock);
                maint_lock_mode(index, true, EXCLUSIVE_LOCK);
            }
            let mut va = pg::Recycle {
                arg2: (index).cast(),
            };
            va.execute()?;
            pa.arg1 = c"space".as_ptr().cast_mut().cast();
            pa.execute()?;
            let mut va = pg::VacuumOwes {
                arg0: vc.ops.cast_mut().cast(),
                arg1: (vc.info).cast(),
                ..Default::default()
            };
            va.execute()?;
            let vac_owed = va.value1 != 0;
            if !vac_owed {
                reclaim_space_impl(vc.ops, index, msg_level)?;
            }
            sift_progress_end(began);
            sift_errctx_pop((&raw mut ctx).cast());
            sift_maint_unlock(index);
            let pers = maintenance_reads::relation_persistence(index) as u8;
            if limited
                && worker_kind == SIFT_WK_BM25_READ_PROMOTE
                && (*maint_opts(index.cast())).enabled
                && pers != RELPERSISTENCE_TEMP
            {
                let req = CMaintReq {
                    db: my_db_id(),
                    rel: st.relid,
                    kind: SIFT_MK_BM25_MERGE,
                    tier: SIFT_MAINT_TIER_DEFAULT,
                    ..CMaintReq::default()
                };
                let _ = sift_maint_enqueue_here(&req);
            }
            let mut va = pg::VacuumDone {
                arg0: vc.ops.cast_mut().cast(),
                arg2: (index).cast(),
            };
            va.execute()?;
            let mut da = pg::DirRead {
                arg0: (index).cast(),
                ..Default::default()
            };
            da.execute()?;
            let (snap, nsegs, segs) = (da.arg1, da.number1 as i32, da.arg2.cast::<CSiftSegEntry>());
            // SAFETY: `index` is a valid open `Relation`.
            let nblocks = sift_pg_base::pg::pg_try_call(|| {
                sift_pg_base::pg::server::RelationGetNumberOfBlocksInFork(index.cast(), 0)
            })?;
            (*vc.stats).num_pages = nblocks;
            (*vc.stats).estimated_count = false;
            if (*vc.stats).num_index_tuples == 0.0 {
                for i in 0..(nsegs.max(0) as usize) {
                    (*vc.stats).num_index_tuples += (*segs.add(i)).ndocs as f64;
                }
            }
            sift_dir_free(snap.cast());
            let mut sw = pg::MemAllocsetCreate {
                arg0: (st.old).cast(),
                number1: 1,
                ..Default::default()
            };
            sw.execute()?;
            pg_mcxt_delete(st.cx.cast());
            st.vac_succeeded = !limited;
            st.keep_hold = vac_owed;
            Ok(())
        });
    }
}
pub unsafe extern "C" fn sift_rs_maint_vaccleanup_cb(arg: *mut c_void) {
    unsafe {
        pg_call(|| {
            let vc = arg.cast::<CVacuumCleanup>();
            let index = (*(*vc).info).index;
            let relid = rel_id(index.cast());
            let (cx, old) = vac_alloc_switch_ctx()?;
            let is_av = maintenance_reads::am_auto_vacuum_worker_process() != 0;
            let vac_hold = !is_av && sift_maint_rel_vacuum_begin(relid, true);
            let mut st = VacCleanupState {
                vc,
                cx,
                old,
                relid,
                vac_hold,
                keep_hold: false,
                vac_succeeded: false,
            };
            let mut ta = pg::RsMaintVaccleanupBodyCb {
                arg0: (&raw mut st).cast(),
                number1: 0,
                value1: u64::from(if vac_hold { relid } else { 0 }),
                ..Default::default()
            };
            let res = ta.execute();
            if vac_hold && res.is_ok() {
                sift_maint_rel_vacuum_end(relid, st.vac_succeeded, st.keep_hold);
            }
            res
        });
    }
}
pub unsafe extern "C" fn sift_mops_vacuumcleanup(
    ops: *const sift_abi::HostMaintOps,
    info: *mut CIndexVacuumInfo,
    mut stats: *mut CIndexBulkDeleteResult,
) -> *mut CIndexBulkDeleteResult {
    unsafe {
        if (*info).analyze_only {
            return stats;
        }
        let skipped = stats.is_null();
        pg_call(|| {
            if stats.is_null() {
                stats = pg_alloc_cur(size_of::<CIndexBulkDeleteResult>(), true)?.cast();
            }
            let mut vc = CVacuumCleanup {
                ops,
                info,
                stats,
                skipped,
            };
            quarantine_run((*info).index.cast(), 1, &mut vc)
        });
        stats
    }
}
/* ---- Parallel VACUUM Owed Pre-Commit & Online Cut ---- */
pub unsafe extern "C" fn sift_rs_maint_owed_space_cb(arg: *mut c_void) {
    unsafe {
        let r = &*arg.cast::<OwedRun>();
        (r.space)(r.index, r.arg, r.message_level);
    }
}
pub unsafe extern "C" fn sift_rs_maint_owed_xact_cb(event: c_int) {
    let due = VAC_OWED.with(|v| core::mem::take(&mut *v.borrow_mut()));
    if event != XACT_EVENT_PRE_COMMIT || due.is_empty() {
        return;
    }
    pg_call(|| {
        for o in due {
            let mut oa = pg::TableOpen {
                value1: u64::from(o.heap),
                value2: u64::from(o.index),
                ..Default::default()
            };
            oa.execute()?;
            let (heap, idx) = (oa.arg0, oa.arg1);
            let mut run = OwedRun {
                space: o.space,
                arg: o.arg,
                message_level: o.message_level,
                index: idx.cast(),
            };
            let mut qa = pg::QuarantineRun {
                arg0: (idx),
                arg1: (&raw mut run).cast(),
                number1: 2,
                ..Default::default()
            };
            let qres = qa.execute();
            let mut ca = pg::VacUpdateRelstats {
                arg0: (heap),
                arg1: (idx),
                value1: u64::from(qres.is_ok() && qa.value1 != 0),
            };
            let cres = ca.execute();
            qres?;
            cres?;
        }
        Ok(())
    });
}
fn owe(
    info: *const CIndexVacuumInfo,
    space: unsafe extern "C" fn(*mut HostRel, *const c_void, c_int),
    arg: *const c_void,
) -> bool {
    pg_call(|| {
        sift_xact_touch();
        let (idx_oid, heap_oid, msg_lvl) = unsafe {
            let i = &*info;
            (
                rel_id(i.index.cast()),
                rel_id(i.heaprel.cast()),
                i.message_level,
            )
        };
        VAC_OWED.with(|v| {
            v.borrow_mut().push(OwedItem {
                index: idx_oid,
                heap: heap_oid,
                message_level: msg_lvl,
                space,
                arg,
            });
        });
        if !OWED_HOOKED.with(Cell::get) {
            let mut a = pg::XactCallback { number1: 0 };
            a.execute()?;
            OWED_HOOKED.with(|h| h.set(true));
        }
        Ok(())
    });
    true
}
pub fn sift_vacuum_snapshot_blocked() -> bool {
    maintenance_reads::is_in_parallel_mode()
        && sift_rs_vacuum_parallel_defer(true, maintenance_reads::active_snapshot_set() != 0)
}
pub extern "C" fn sift_vacuum_maint_snap(latest: bool) -> *mut sift_abi::HostSnap {
    if maintenance_reads::is_in_parallel_mode() {
        if maintenance_reads::active_snapshot_set() == 0 {
            return ptr::null_mut();
        }
        let mut out = ptr::null_mut();
        pg_call(|| {
            let mut a = pg::GetLatestSnapshot {
                number1: 1,
                ..Default::default()
            };
            a.execute()?;
            out = a.value0 as usize as *mut sift_abi::HostSnap;
            Ok(())
        });
        return out;
    }
    let mut out = ptr::null_mut();
    pg_call(|| {
        let mut a = pg::GetLatestSnapshot {
            number1: i64::from(!latest),
            ..Default::default()
        };
        a.execute()?;
        out = a.value0 as usize as *mut sift_abi::HostSnap;
        Ok(())
    });
    out
}
pub unsafe extern "C" fn sift_vacuum_owes(
    info: *mut CIndexVacuumInfo,
    space: unsafe extern "C" fn(*mut HostRel, *const c_void, c_int),
    arg: *const c_void,
) -> bool {
    (unsafe { sift_xid_unassignable() }) && owe(info, space, arg)
}
pub unsafe extern "C" fn sift_vacuum_defer(
    info: *mut CIndexVacuumInfo,
    space: unsafe extern "C" fn(*mut HostRel, *const c_void, c_int),
    arg: *const c_void,
) -> bool {
    sift_vacuum_snapshot_blocked()
        && !unsafe { externs::sift_pg_is_parallel_worker() }
        && owe(info, space, arg)
}
fn online_shrink_impl(
    ops: *const sift_abi::HostMaintOps,
    index: *mut HostRel,
    elevel: c_int,
) -> Result<u64, SiftError> {
    let mut a = pg::MaintBufferAboveShrink {
        arg0: ops.cast_mut().cast(),
        arg2: (index).cast(),
        number1: i64::from(elevel),
        ..Default::default()
    };
    a.execute()?;
    Ok(a.value1)
}
pub unsafe extern "C" fn sift_rs_maint_online_fallback_body(
    ops: *const sift_abi::HostMaintOps,
    index: *mut HostRel,
    elevel: c_int,
) {
    pg_call(|| {
        let moved = online_shrink_impl(ops, index, elevel)?;
        let mut budget = pg::MaintSpaceBudget {
            arg2: (index).cast(),
            number1: i64::from(elevel),
            ..Default::default()
        };
        budget.execute()?;
        // SAFETY: `index` is a valid open `Relation`; runs inside `PG_TRY`.
        unsafe {
            sift_pg_base::pg::pg_try_call(|| {
                sift_pg_f1::store::entry::sift_maint_report_fallback(
                    index,
                    elevel,
                    moved,
                    budget.value1 as u32,
                );
            })
        }
    });
}
fn online_fallback_impl(
    ops: *const sift_abi::HostMaintOps,
    index: *mut HostRel,
    elevel: c_int,
) -> Result<(), SiftError> {
    if !sift_maint_cut_lock_busy() {
        return Ok(());
    }
    sift_maint_online_fallback(true);
    let mut a = pg::RsMaintVaccleanupBodyCb {
        arg0: ops.cast_mut().cast(),
        arg1: (index).cast(),
        number1: 1,
        number2: i64::from(elevel),
        ..Default::default()
    };
    let res = a.execute();
    sift_maint_online_fallback(false);
    res
}
fn can_reclaim_space(
    ops: *const sift_abi::HostMaintOps,
    index: *mut HostRel,
) -> Result<bool, SiftError> {
    let mut ta = pg::VacuumTruncate {
        arg0: ops.cast_mut().cast(),
        arg2: (index).cast(),
        ..Default::default()
    };
    ta.execute()?;
    Ok(ta.value1 != 0)
}
fn reclaim_space_impl(
    ops: *const sift_abi::HostMaintOps,
    index: *mut HostRel,
    elevel: c_int,
) -> Result<(), SiftError> {
    if !can_reclaim_space(ops, index)? {
        return Ok(());
    }
    let _ = online_shrink_impl(ops, index, elevel)?;
    // SAFETY: `index` is a valid open `Relation`; runs inside `PG_TRY`.
    let cap = sift_vacuum_rewrite_cap();
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            sift_pg_f1::store::entry::sift_maint_space_rounds(index, ptr::null(), elevel, cap);
        })
    }?;
    online_fallback_impl(ops, index, elevel)
}
pub unsafe extern "C" fn sift_mops_reclaim_space(
    ops: *const sift_abi::HostMaintOps,
    index: *mut HostRel,
    elevel: c_int,
) {
    pg_call(|| reclaim_space_impl(ops, index, elevel));
}
pub(crate) fn cut_free_end_impl(
    ops: *const sift_abi::HostMaintOps,
    index: *mut HostRel,
    released: bool,
) -> Result<(), SiftError> {
    if !can_reclaim_space(ops, index)? || recovery_in_progress() {
        return Ok(());
    }
    if sift_worker_paced()
        && !sift_maint_step_cold_admitted()
        && sift_pacer_defer(SIFT_TIER_P3, rel_id(index.cast()))
    {
        return Ok(());
    }
    let _ = unsafe { sift_maint_lock(index, true) };
    let mut ba = pg::MaintSpaceBudget {
        arg2: (index).cast(),
        number1: i64::from(DEBUG1),
        number2: i64::from(released),
        ..Default::default()
    };
    let r1 = ba.execute();
    let r2 = if r1.is_ok() {
        online_fallback_impl(ops, index, DEBUG1)
    } else {
        Ok(())
    };
    unsafe { sift_maint_unlock(index) };
    r1?;
    r2
}
pub fn cut_free_end(ops: *const sift_abi::HostMaintOps, index: *mut HostRel, released: bool) {
    pg_call(|| cut_free_end_impl(ops, index, released));
}
