//! Rust replacement for `maint_vacuum_pg.c` and the VACUUM/cut section of `maint_pg_exec.c`:
//! `sift_mops_bulkdelete`, `sift_mops_vacuumcleanup`, `sift_vacuum_*`, `online_shrink`,
//! `online_fallback`, `sift_mops_reclaim_space`, `cut_free_end`.

use super::maintenance_pg::{self, Request};
use core::cell::{Cell, RefCell};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::crt::dispatch::sift_xact_touch;
use crate::crt::errctx_extlock::{sift_errctx_pop, sift_errctx_push};
use crate::crt::progress_ops::sift_progress_end;
use crate::crt::worker::sift_worker_paced;
use crate::f1::store::space_ops::{sift_maint_cut_lock_busy, sift_maint_online_fallback};
use crate::f1::store::types::CSiftSegEntry;
use crate::runtime::maint_policy::{
    sift_rs_vacuum_parallel_defer, sift_rs_vacuum_rewrite_budget, sift_rs_vacuum_rewrite_cap,
};
use crate::shm::maint_types::{
    CMaintReq, SIFT_MAINT_TIER_DEFAULT, SIFT_MK_BM25_MERGE, SIFT_TIER_P3,
};
use sift_pg_agg_plan::plan::maint::entry::promote_locked;
use sift_pg_agg_plan::plan::maint::orch_ext::sift_rs_maint_vacuum_merge;
use sift_pg_agg_plan::plan::maint::step::sift_maint_step_cold_admitted;
use sift_pg_f2_storage::storage::common::{pg_alloc_cur, pg_mcxt_delete};

use super::core_ops::{
    CMaintOpsHead, maint_lock_mode, maint_unlock_mode, sift_maint_lock, sift_maint_unlock,
};
use super::pacer::sift_pacer_defer;
use super::runtime::sift_maint_enqueue_here;
use super::step_drain::{sift_maint_rel_vacuum_begin, sift_maint_rel_vacuum_end};
use super::{
    EXCLUSIVE_LOCK, RELPERSISTENCE_TEMP, SIFT_JOB_VACUUM, SIFT_WK_BM25_READ_PROMOTE, leaf_q,
    maint_opts, my_db_id, pg_call, recovery_in_progress, rel_id, sift_dir_clear_order,
    sift_dir_free, sift_xid_unassignable,
};
use crate::abi::consts::XACT_EVENT_PRE_COMMIT;

use sift_abi::pg::DEBUG1;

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

pub use sift_pg_f2_storage::host::CIndexVacuumInfo;

pub use sift_pg_f2_storage::host::CIndexBulkDeleteResult;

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

thread_local! {
    static VAC_OWED: RefCell<Vec<OwedItem>> = const { RefCell::new(Vec::new()) };
    static OWED_HOOKED: Cell<bool> = const { Cell::new(false) };
}

pub unsafe fn host_vac_ops_flags(
    ops: *const sift_abi::HostMaintOps,
    to_fixed_point: *mut bool,
    has_budget: *mut bool,
) {
    // SAFETY: `ops` and out pointers are valid.
    unsafe {
        let h = &*ops.cast::<CMaintOpsHead>();
        *to_fixed_point = h.vacuum_to_fixed_point;
        *has_budget = h.vacuum_budget;
    }
}

pub unsafe fn host_vac_budget_try(limit_out: *mut u64, _err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: `limit_out` is writable.
    unsafe { *limit_out = sift_vacuum_rewrite_budget(false) };
    SiftStatus::Ok
}

pub unsafe fn host_vac_say_deferred_try(
    msg_level: c_int,
    written: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = maintenance_pg::Ereport {
        number2: i64::from(msg_level),
        value1: written,
    };
    // SAFETY: runs inside `SIFT_HOST_TRY`.
    unsafe { a.call(err) }
}

pub unsafe fn host_claim_wait_try(
    index: *mut HostRel,
    generation: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = maintenance_pg::Claim {
        arg0: (index).cast(),
        value0: generation,
    };
    // SAFETY: runs inside `SIFT_HOST_TRY`.
    unsafe { a.call(err) }
}

/* ---- bulkdelete / vacuumcleanup ---- */

#[repr(C, align(8))]
struct Scratch256([u8; 256]);

fn quarantine_run<T>(index: *mut c_void, kind: i64, state: &mut T) -> Result<(), SiftError> {
    maintenance_pg::QuarantineRun {
        arg0: index,
        arg1: core::ptr::from_mut(state).cast(),
        number1: kind,
        ..Default::default()
    }
    .execute()
}

fn vac_alloc_switch_ctx() -> Result<(*mut c_void, *mut c_void), SiftError> {
    let mut ca = maintenance_pg::MemAllocsetCreate {
        arg0: (leaf_q(4, ptr::null(), ptr::null(), 0) as usize as *mut c_void),
        arg1: (ptr::null_mut::<c_void>()),
        arg2: (c"sift index vacuum".as_ptr().cast_mut()).cast(),
        ..Default::default()
    };
    ca.execute()?;
    let cx = ca.arg1;
    let mut sw = maintenance_pg::MemAllocsetCreate {
        arg0: (cx),
        number1: 1,
        ..Default::default()
    };
    sw.execute()?;
    Ok((cx, sw.arg1))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_bulkdelete_cb(arg: *mut c_void) {
    pg_call(|| {
        // SAFETY: `arg` points to `CBulkDelete`.
        let bd = unsafe { &mut *arg.cast::<CBulkDelete>() };
        // SAFETY: `bd.info` and `bd.stats` are valid.
        let (index, report_prog, removed) = unsafe {
            (
                (*bd.info).index,
                (*bd.info).report_progress,
                (*bd.stats).tuples_removed,
            )
        };
        let (cx, old) = vac_alloc_switch_ctx()?;
        let mut mt = Scratch256([0; 256]);
        let mut ctx = Scratch256([0; 256]);
        let mut mi = maintenance_pg::MemInitSub {
            arg0: (&raw mut mt).cast(),
            arg1: (cx),
        };
        mi.execute()?;
        // SAFETY: `index` is valid.
        let _ = unsafe { sift_maint_lock(index, true) };
        // SAFETY: `ctx` is valid scratch.
        unsafe { sift_errctx_push((&raw mut ctx).cast(), rel_id(index.cast())) };
        let mut da = maintenance_pg::DirRead {
            arg0: (index).cast(),
            ..Default::default()
        };
        da.execute()?;
        let (snap, nsegs, segs) = (
            da.arg1,
            da.number1 as c_int,
            da.arg2.cast::<CSiftSegEntry>(),
        );
        let mut order: Vec<c_int> = vec![0; (nsegs.max(1)) as usize];
        // SAFETY: `snap` and `order` are valid.
        let n = unsafe { sift_dir_clear_order(snap, order.as_mut_ptr()) };
        let mut out = false;
        for &ord in order.iter().take(n.max(0) as usize) {
            let mut ba = maintenance_pg::IndexKnownOut {
                arg0: (arg),
                arg1: (snap),
                number1: i64::from(ord),
                ..Default::default()
            };
            ba.execute()?;
            if ba.value1 != 0 {
                out = true;
                break;
            }
            let mut ma = maintenance_pg::MemAssertWithin {
                arg0: (&raw mut mt).cast(),
            };
            ma.execute()?;
        }
        if !out && !report_prog {
            for i in 0..nsegs {
                // SAFETY: `segs` has `nsegs` entries; `SIFT_SEG_TOMB == 4`.
                if unsafe { (*segs.add(i as usize)).kind } == 4 {
                    let mut ta = maintenance_pg::BulkdeleteTomb {
                        arg0: (arg),
                        arg1: (snap),
                        number1: i64::from(i),
                    };
                    ta.execute()?;
                }
            }
        }
        // SAFETY: `bd.stats` is valid.
        if unsafe { (*bd.stats).tuples_removed } > removed && !out {
            let mut ua = maintenance_pg::DirUpdate {
                arg0: (index).cast(),
            };
            ua.execute()?;
        }
        // SAFETY: cleanup matches push/lock/alloc order.
        unsafe {
            sift_errctx_pop((&raw mut ctx).cast());
            sift_maint_unlock(index);
            sift_dir_free(snap);
        }
        let mut sw = maintenance_pg::MemAllocsetCreate {
            arg0: (old),
            number1: 1,
            ..Default::default()
        };
        sw.execute()?;
        // SAFETY: `cx` is valid.
        unsafe { pg_mcxt_delete(cx.cast()) };
        if out {
            // SAFETY: `index` is valid.
            unsafe { sift_pg_agg_plan::plan::maint::entry::sift_quarantine_stopped(index, 10) };
        }
        Ok(())
    });
}

#[unsafe(no_mangle)]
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
            caller: leaf_q(4, ptr::null(), ptr::null(), 1) as usize as *mut c_void,
        };
        quarantine_run(unsafe { (*info).index.cast() }, 0, &mut bd)
    });
    stats
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_vacuum_rewrite_cap() -> u64 {
    sift_rs_vacuum_rewrite_cap(leaf_q(2, ptr::null(), ptr::null(), 5) as i64 as i32)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_vacuum_rewrite_budget(aggressive: bool) -> u64 {
    sift_rs_vacuum_rewrite_budget(
        leaf_q(2, ptr::null(), ptr::null(), 5) as i64 as i32,
        aggressive,
        leaf_q(1, ptr::null(), ptr::null(), 9) != 0,
    )
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_vacuum_say_deferred(message_level: c_int, written: u64) {
    pg_call(|| {
        let mut a = maintenance_pg::Ereport {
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_vaccleanup_body_cb(arg: *mut c_void) {
    pg_call(|| {
        // SAFETY: `arg` points to `VacCleanupState`.
        let st = unsafe { &mut *arg.cast::<VacCleanupState>() };
        // SAFETY: `st.vc` is valid.
        let vc = unsafe { &mut *st.vc };
        // SAFETY: `vc.info` is valid.
        let (index, msg_level) = unsafe { ((*vc.info).index, (*vc.info).message_level) };
        let mut mt = Scratch256([0; 256]);
        let mut ctx = Scratch256([0; 256]);
        let mut mi = maintenance_pg::MemInitSub {
            arg0: (&raw mut mt).cast(),
            arg1: (st.cx),
        };
        mi.execute()?;
        // SAFETY: `vc.ops` is valid.
        let (step_lock, worker_kind) = unsafe {
            let h = &*vc.ops.cast::<CMaintOpsHead>();
            (h.step_lock, h.worker)
        };
        // SAFETY: acquires step_lock.
        let _ = unsafe { maint_lock_mode(index, true, step_lock) };
        // SAFETY: pushes errctx.
        unsafe { sift_errctx_push((&raw mut ctx).cast(), st.relid) };
        let mut pa = maintenance_pg::ProgressBegin {
            arg0: (index).cast(),
            arg1: (c"promote".as_ptr().cast_mut()).cast(),
            number1: i64::from(SIFT_JOB_VACUUM),
            ..Default::default()
        };
        pa.execute()?;
        let began = pa.value0 != 0;

        let mut va = maintenance_pg::VacuumSeal {
            arg0: vc.ops.cast_mut().cast(),
            arg2: (index).cast(),
        };
        va.execute()?;
        // SAFETY: promotes sealed write buffers.
        let _ = unsafe { promote_locked(vc.ops, index, false, false) };
        let mut va = maintenance_pg::VacuumLog {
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
        let _ = leaf_q(3, ptr::null(), ti.as_mut_ptr().cast(), 14);
        let mut limited = false;
        if ti[4] == 0 {
            // SAFETY: `vc.ops`, `index`, `&mut limited` are valid.
            unsafe { sift_rs_maint_vacuum_merge(vc.ops, index, msg_level, &mut limited) }?;
        }
        let mut ma = maintenance_pg::MemAssertWithin {
            arg0: (&raw mut mt).cast(),
        };
        ma.execute()?;
        let mut va = maintenance_pg::SiftTestGate {
            arg0: vc.ops.cast_mut().cast(),
            arg2: (index).cast(),
        };
        va.execute()?;
        if step_lock != EXCLUSIVE_LOCK {
            // SAFETY: upgrades step_lock to ExclusiveLock.
            unsafe {
                maint_unlock_mode(index, step_lock);
                maint_lock_mode(index, true, EXCLUSIVE_LOCK);
            }
        }
        let mut va = maintenance_pg::Recycle {
            arg2: (index).cast(),
        };
        va.execute()?;
        pa.arg1 = c"space".as_ptr().cast_mut().cast();
        pa.execute()?;
        let mut va = maintenance_pg::VacuumOwes {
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
        // SAFETY: pops errctx and unlocks maintenance page lock.
        unsafe {
            sift_errctx_pop((&raw mut ctx).cast());
            sift_maint_unlock(index);
        }
        let pers = leaf_q(2, index.cast(), ptr::null(), 16) as u8;
        // SAFETY: `maint_opts(index)` is valid.
        if limited
            && worker_kind == SIFT_WK_BM25_READ_PROMOTE
            && unsafe { (*maint_opts(index.cast())).enabled }
            && pers != RELPERSISTENCE_TEMP
        {
            let req = CMaintReq {
                db: my_db_id(),
                rel: st.relid,
                kind: SIFT_MK_BM25_MERGE,
                tier: SIFT_MAINT_TIER_DEFAULT,
                ..CMaintReq::default()
            };
            let _ = unsafe { sift_maint_enqueue_here(&req) };
        }
        let mut va = maintenance_pg::VacuumDone {
            arg0: vc.ops.cast_mut().cast(),
            arg2: (index).cast(),
        };
        va.execute()?;
        let mut da = maintenance_pg::DirRead {
            arg0: (index).cast(),
            ..Default::default()
        };
        da.execute()?;
        let (snap, nsegs, segs) = (
            da.arg1,
            da.number1 as c_int,
            da.arg2.cast::<CSiftSegEntry>(),
        );
        let mut ba = maintenance_pg::RelationGetNumberOfBlocks {
            arg0: (index).cast(),
            ..Default::default()
        };
        ba.execute()?;
        // SAFETY: `vc.stats` and `segs` are valid.
        unsafe {
            (*vc.stats).num_pages = ba.value1 as u32;
            (*vc.stats).estimated_count = false;
            if (*vc.stats).num_index_tuples == 0.0 {
                for i in 0..(nsegs.max(0) as usize) {
                    (*vc.stats).num_index_tuples += (*segs.add(i)).ndocs as f64;
                }
            }
            sift_dir_free(snap);
        }
        let mut sw = maintenance_pg::MemAllocsetCreate {
            arg0: (st.old),
            number1: 1,
            ..Default::default()
        };
        sw.execute()?;
        // SAFETY: `st.cx` is valid.
        unsafe { pg_mcxt_delete(st.cx.cast()) };
        st.vac_succeeded = !limited;
        st.keep_hold = vac_owed;
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_vaccleanup_cb(arg: *mut c_void) {
    pg_call(|| {
        let vc = arg.cast::<CVacuumCleanup>();
        // SAFETY: `vc` and `(*vc).info` are valid.
        let index = unsafe { (*(*vc).info).index };
        let relid = rel_id(index.cast());
        let (cx, old) = vac_alloc_switch_ctx()?;
        let is_av = leaf_q(1, ptr::null(), ptr::null(), 9) != 0;
        // SAFETY: registers vacuum hold when not autovacuum.
        let vac_hold = !is_av && unsafe { sift_maint_rel_vacuum_begin(relid, true) };
        let mut st = VacCleanupState {
            vc,
            cx,
            old,
            relid,
            vac_hold,
            keep_hold: false,
            vac_succeeded: false,
        };
        let mut ta = maintenance_pg::RsMaintVaccleanupBodyCb {
            arg0: (&raw mut st).cast(),
            number1: 0,
            value1: u64::from(if vac_hold { relid } else { 0 }),
            ..Default::default()
        };
        let res = ta.execute();
        if vac_hold && res.is_ok() {
            // SAFETY: releases vacuum hold.
            unsafe { sift_maint_rel_vacuum_end(relid, st.vac_succeeded, st.keep_hold) };
        }
        res
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mops_vacuumcleanup(
    ops: *const sift_abi::HostMaintOps,
    info: *mut CIndexVacuumInfo,
    mut stats: *mut CIndexBulkDeleteResult,
) -> *mut CIndexBulkDeleteResult {
    // SAFETY: `info` is valid.
    if unsafe { (*info).analyze_only } {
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
        quarantine_run(unsafe { (*info).index.cast() }, 1, &mut vc)
    });
    stats
}

/* ---- Parallel VACUUM Owed Pre-Commit & Online Cut ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_owed_space_cb(arg: *mut c_void) {
    // SAFETY: `arg` points to `OwedRun`.
    unsafe {
        let r = &*arg.cast::<OwedRun>();
        (r.space)(r.index, r.arg, r.message_level);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_owed_xact_cb(event: c_int) {
    let due = VAC_OWED.with(|v| core::mem::take(&mut *v.borrow_mut()));
    if event != XACT_EVENT_PRE_COMMIT || due.is_empty() {
        return;
    }
    pg_call(|| {
        for o in due {
            let mut oa = maintenance_pg::TableOpen {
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
            let mut qa = maintenance_pg::QuarantineRun {
                arg0: (idx),
                arg1: (&raw mut run).cast(),
                number1: 2,
                ..Default::default()
            };
            let qres = qa.execute();
            let mut ca = maintenance_pg::VacUpdateRelstats {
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
        // SAFETY: `info` is valid.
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
            let mut a = maintenance_pg::XactCallback { number1: 0 };
            a.execute()?;
            OWED_HOOKED.with(|h| h.set(true));
        }
        Ok(())
    });
    true
}

pub fn sift_vacuum_snapshot_blocked() -> bool {
    leaf_q(1, ptr::null(), ptr::null(), 7) != 0
        && sift_rs_vacuum_parallel_defer(true, leaf_q(1, ptr::null(), ptr::null(), 10) != 0)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_vacuum_maint_snap(latest: bool) -> *mut sift_abi::HostSnap {
    if leaf_q(1, ptr::null(), ptr::null(), 7) != 0 {
        if leaf_q(1, ptr::null(), ptr::null(), 10) == 0 {
            return ptr::null_mut();
        }
        let mut out = ptr::null_mut();
        pg_call(|| {
            let mut a = maintenance_pg::GetLatestSnapshot {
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
        let mut a = maintenance_pg::GetLatestSnapshot {
            number1: i64::from(!latest),
            ..Default::default()
        };
        a.execute()?;
        out = a.value0 as usize as *mut sift_abi::HostSnap;
        Ok(())
    });
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vacuum_owes(
    info: *mut CIndexVacuumInfo,
    space: unsafe extern "C" fn(*mut HostRel, *const c_void, c_int),
    arg: *const c_void,
) -> bool {
    // SAFETY: pure check.
    (unsafe { sift_xid_unassignable() }) && owe(info, space, arg)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vacuum_defer(
    info: *mut CIndexVacuumInfo,
    space: unsafe extern "C" fn(*mut HostRel, *const c_void, c_int),
    arg: *const c_void,
) -> bool {
    sift_vacuum_snapshot_blocked()
        && leaf_q(1, ptr::null(), ptr::null(), 8) == 0
        && owe(info, space, arg)
}

fn online_shrink_impl(
    ops: *const sift_abi::HostMaintOps,
    index: *mut HostRel,
    elevel: c_int,
) -> Result<u64, SiftError> {
    let mut a = maintenance_pg::MaintBufferAboveShrink {
        arg0: ops.cast_mut().cast(),
        arg2: (index).cast(),
        number1: i64::from(elevel),
        ..Default::default()
    };
    a.execute()?;
    Ok(a.value1)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_online_fallback_body(
    ops: *const sift_abi::HostMaintOps,
    index: *mut HostRel,
    elevel: c_int,
) {
    pg_call(|| {
        let moved = online_shrink_impl(ops, index, elevel)?;
        let mut budget = maintenance_pg::MaintSpaceBudget {
            arg2: (index).cast(),
            number1: i64::from(elevel),
            ..Default::default()
        };
        budget.execute()?;
        let mut report = maintenance_pg::MaintReportFallback {
            arg2: (index).cast(),
            number1: i64::from(elevel),
            value1: moved,
            value2: budget.value1,
        };
        report.execute()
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
    let mut a = maintenance_pg::RsMaintVaccleanupBodyCb {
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
    let mut ta = maintenance_pg::VacuumTruncate {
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
    let mut sa = maintenance_pg::MaintSpaceRounds {
        arg2: (index).cast(),
        number1: i64::from(elevel),
        value1: sift_vacuum_rewrite_cap(),
    };
    sa.execute()?;
    online_fallback_impl(ops, index, elevel)
}

#[unsafe(no_mangle)]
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
    // SAFETY: `index` is valid.
    let _ = unsafe { sift_maint_lock(index, true) };
    let mut ba = maintenance_pg::MaintSpaceBudget {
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
    // SAFETY: unlocks maintenance page lock.
    unsafe { sift_maint_unlock(index) };
    r1?;
    r2
}

pub unsafe fn cut_free_end(
    ops: *const sift_abi::HostMaintOps,
    index: *mut HostRel,
    released: bool,
) {
    pg_call(|| cut_free_end_impl(ops, index, released));
}
