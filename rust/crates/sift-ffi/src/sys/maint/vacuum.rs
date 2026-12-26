//! Rust replacement for `maint_vacuum_pg.c` and the VACUUM/cut section of `maint_pg_exec.c`:
//! `sift_mops_bulkdelete`, `sift_mops_vacuumcleanup`, `sift_vacuum_*`, `online_shrink`,
//! `online_fallback`, `sift_mops_reclaim_space`, `cut_free_end`.

use core::cell::{Cell, RefCell};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f1::store::space_ops::{sift_maint_cut_lock_busy, sift_maint_online_fallback};
use crate::f1::store::types::CSiftSegEntry;
use crate::f2::storage::common::{pg_alloc_cur, pg_mcxt_delete};
use crate::r3_ajsp_ffi::maint_orch_ext::sift_rs_maint_vacuum_merge;
use crate::r3_ajsp_ffi::maint_quar_entry_ffi::promote_locked;
use crate::r3_ajsp_ffi::maint_step::sift_maint_step_cold_admitted;
use crate::sys::crt::dispatch::sift_xact_touch;
use crate::sys::crt::errctx_extlock::{sift_errctx_pop, sift_errctx_push};
use crate::sys::crt::progress_ops::sift_progress_end;
use crate::sys::crt::worker::sift_worker_paced;
use crate::sys::runtime::maint_policy::{
    sift_rs_vacuum_parallel_defer, sift_rs_vacuum_rewrite_budget, sift_rs_vacuum_rewrite_cap,
};
use crate::sys::shm::maint_types::{
    CMaintReq, SIFT_MAINT_TIER_DEFAULT, SIFT_MK_BM25_MERGE, SIFT_TIER_P3,
};

use super::core_ops::{
    CMaintOpsHead, maint_lock_mode, maint_unlock_mode, sift_maint_lock, sift_maint_unlock,
};
use super::pacer::sift_pacer_defer;
use super::runtime::sift_maint_enqueue_here;
use super::step_drain::{sift_maint_rel_vacuum_begin, sift_maint_rel_vacuum_end};
use super::{
    EXCLUSIVE_LOCK, RELPERSISTENCE_TEMP, SIFT_JOB_VACUUM, SIFT_WK_BM25_READ_PROMOTE,
    SiftPmLeafArgs, leaf_op, leaf_op_st, leaf_q, maint_opts, my_db_id, pg_call,
    recovery_in_progress, rel_id, sift_dir_clear_order, sift_dir_free, sift_xid_unassignable,
};
use crate::abi::consts::XACT_EVENT_PRE_COMMIT;

const DEBUG1: c_int = 14;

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
    ops: *const c_void,
    info: *mut CIndexVacuumInfo,
    stats: *mut CIndexBulkDeleteResult,
    skipped: bool,
}

/// Prefix of PG `IndexVacuumInfo` (`access/genam.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CIndexVacuumInfo {
    pub index: *mut c_void,
    pub heaprel: *mut c_void,
    pub analyze_only: bool,
    pub report_progress: bool,
    pub estimated_count: bool,
    pub _pad: u8,
    pub message_level: c_int,
    pub _tail: [u8; 16],
}

/// Prefix of PG `IndexBulkDeleteResult` (`access/genam.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CIndexBulkDeleteResult {
    pub num_pages: u32,
    pub estimated_count: bool,
    pub _pad: [u8; 3],
    pub num_index_tuples: f64,
    pub tuples_removed: f64,
    pub pages_newly_deleted: u32,
    pub pages_deleted: u32,
    pub pages_free: u32,
}

#[derive(Copy, Clone)]
struct OwedItem {
    index: u32,
    heap: u32,
    message_level: c_int,
    space: unsafe extern "C" fn(*mut c_void, *const c_void, c_int),
    arg: *const c_void,
}

#[repr(C)]
struct OwedRun {
    space: unsafe extern "C" fn(*mut c_void, *const c_void, c_int),
    arg: *const c_void,
    message_level: c_int,
    index: *mut c_void,
}

thread_local! {
    static VAC_OWED: RefCell<Vec<OwedItem>> = const { RefCell::new(Vec::new()) };
    static OWED_HOOKED: Cell<bool> = const { Cell::new(false) };
}

/* ---- Direct Rust host hooks for `r3_ajsp_ffi::maint_orch_ext` ---- */

pub(crate) unsafe fn host_vac_ops_flags(
    ops: *const c_void,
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

pub(crate) unsafe fn host_vac_budget_try(limit_out: *mut u64, _err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: `limit_out` is writable.
    unsafe { *limit_out = sift_vacuum_rewrite_budget(false) };
    SiftStatus::Ok
}

pub(crate) unsafe fn host_vac_say_deferred_try(
    msg_level: c_int,
    written: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftPmLeafArgs::default();
    a.i[0] = 3;
    a.i[2] = i64::from(msg_level);
    a.u[0] = 4;
    a.u[1] = written;
    // SAFETY: runs inside `SIFT_HOST_TRY`.
    unsafe { leaf_op_st(2, &mut a, err) }
}

pub(crate) unsafe fn host_claim_wait_try(
    index: *mut c_void,
    generation: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftPmLeafArgs::default();
    a.i[0] = 9;
    a.p[0] = index;
    a.u[0] = generation;
    // SAFETY: runs inside `SIFT_HOST_TRY`.
    unsafe { leaf_op_st(1, &mut a, err) }
}

/* ---- bulkdelete / vacuumcleanup ---- */

#[repr(C, align(8))]
struct Scratch256([u8; 256]);

fn vac_alloc_switch_ctx() -> Result<(*mut c_void, *mut c_void), SiftError> {
    let mut ca = SiftPmLeafArgs::default();
    ca.i[0] = 3;
    ca.p[0] = leaf_q(4, ptr::null(), ptr::null(), 0) as usize as *mut c_void;
    ca.p[2] = c"sift index vacuum".as_ptr().cast_mut().cast();
    ca.u[0] = 5;
    leaf_op(2, &mut ca)?;
    let cx = ca.p[1];
    let mut sw = SiftPmLeafArgs::default();
    sw.i[0] = 3;
    sw.i[1] = 1;
    sw.p[0] = cx;
    sw.u[0] = 5;
    leaf_op(2, &mut sw)?;
    Ok((cx, sw.p[1]))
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
        let mut mi = SiftPmLeafArgs::default();
        mi.i[0] = 3;
        mi.p[0] = (&raw mut mt).cast();
        mi.p[1] = cx;
        mi.u[0] = 7;
        leaf_op(2, &mut mi)?;
        // SAFETY: `index` is valid.
        let _ = unsafe { sift_maint_lock(index, true) };
        // SAFETY: `ctx` is valid scratch.
        unsafe { sift_errctx_push((&raw mut ctx).cast(), rel_id(index)) };
        let mut da = SiftPmLeafArgs::default();
        da.i[0] = 7;
        da.p[0] = index;
        leaf_op(1, &mut da)?;
        let (snap, nsegs, segs) = (da.p[1], da.i[1] as c_int, da.p[2].cast::<CSiftSegEntry>());
        let mut order: Vec<c_int> = vec![0; (nsegs.max(1)) as usize];
        // SAFETY: `snap` and `order` are valid.
        let n = unsafe { sift_dir_clear_order(snap, order.as_mut_ptr()) };
        let mut out = false;
        for &ord in order.iter().take(n.max(0) as usize) {
            let mut ba = SiftPmLeafArgs::default();
            ba.i[0] = 3;
            ba.i[1] = i64::from(ord);
            ba.p[0] = arg;
            ba.p[1] = snap;
            ba.u[0] = 1;
            leaf_op(2, &mut ba)?;
            if ba.u[1] != 0 {
                out = true;
                break;
            }
            let mut ma = SiftPmLeafArgs::default();
            ma.i[0] = 3;
            ma.p[0] = (&raw mut mt).cast();
            ma.u[0] = 8;
            leaf_op(2, &mut ma)?;
        }
        if !out && !report_prog {
            for i in 0..nsegs {
                // SAFETY: `segs` has `nsegs` entries; `SIFT_SEG_TOMB == 4`.
                if unsafe { (*segs.add(i as usize)).kind } == 4 {
                    let mut ta = SiftPmLeafArgs::default();
                    ta.i[0] = 3;
                    ta.i[1] = i64::from(i);
                    ta.p[0] = arg;
                    ta.p[1] = snap;
                    ta.u[0] = 2;
                    leaf_op(2, &mut ta)?;
                }
            }
        }
        // SAFETY: `bd.stats` is valid.
        if unsafe { (*bd.stats).tuples_removed } > removed && !out {
            let mut ua = SiftPmLeafArgs::default();
            ua.i[0] = 3;
            ua.p[0] = index;
            ua.u[0] = 3;
            leaf_op(2, &mut ua)?;
        }
        // SAFETY: cleanup matches push/lock/alloc order.
        unsafe {
            sift_errctx_pop((&raw mut ctx).cast());
            sift_maint_unlock(index);
            sift_dir_free(snap);
        }
        let mut sw = SiftPmLeafArgs::default();
        sw.i[0] = 3;
        sw.i[1] = 1;
        sw.p[0] = old;
        sw.u[0] = 5;
        leaf_op(2, &mut sw)?;
        // SAFETY: `cx` is valid.
        unsafe { pg_mcxt_delete(cx) };
        if out {
            // SAFETY: `index` is valid.
            unsafe { crate::r3_ajsp_ffi::maint_quar_entry_ffi::sift_quarantine_stopped(index, 10) };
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
        let mut qa = SiftPmLeafArgs::default();
        qa.i[0] = 3;
        qa.i[1] = 0;
        // SAFETY: `info` is valid.
        qa.p[0] = unsafe { (*info).index };
        qa.p[1] = (&raw mut bd).cast();
        qa.u[0] = 0;
        leaf_op(2, &mut qa)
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
        let mut a = SiftPmLeafArgs::default();
        a.i[0] = 3;
        a.i[2] = i64::from(message_level);
        a.u[0] = 4;
        a.u[1] = written;
        leaf_op(2, &mut a)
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
        let mut mi = SiftPmLeafArgs::default();
        mi.i[0] = 3;
        mi.p[0] = (&raw mut mt).cast();
        mi.p[1] = st.cx;
        mi.u[0] = 7;
        leaf_op(2, &mut mi)?;
        // SAFETY: `vc.ops` is valid.
        let (step_lock, worker_kind) = unsafe {
            let h = &*vc.ops.cast::<CMaintOpsHead>();
            (h.step_lock, h.worker)
        };
        // SAFETY: acquires step_lock.
        let _ = unsafe { maint_lock_mode(index, true, step_lock) };
        // SAFETY: pushes errctx.
        unsafe { sift_errctx_push((&raw mut ctx).cast(), st.relid) };
        let mut pa = SiftPmLeafArgs::default();
        pa.i[0] = 10;
        pa.i[1] = i64::from(SIFT_JOB_VACUUM);
        pa.p[0] = index;
        pa.p[1] = c"promote".as_ptr().cast_mut().cast();
        leaf_op(1, &mut pa)?;
        let began = pa.u[0] != 0;

        let mut va = SiftPmLeafArgs::default();
        va.i[0] = 4;
        va.p[0] = vc.ops.cast_mut();
        va.p[1] = vc.info.cast();
        va.p[2] = index;
        va.u[0] = 0;
        leaf_op(2, &mut va)?;
        // SAFETY: promotes sealed write buffers.
        let _ = unsafe { promote_locked(vc.ops, index, false, false) };
        va.u[0] = 1;
        va.u[1] = u64::from(vc.skipped);
        leaf_op(2, &mut va)?;

        pa.i[1] = -1;
        pa.p[1] = c"merge".as_ptr().cast_mut().cast();
        leaf_op(1, &mut pa)?;
        let mut ti = [0u64; 6];
        let _ = leaf_q(3, ptr::null(), ti.as_mut_ptr().cast(), 14);
        let mut limited = false;
        if ti[4] == 0 {
            crate::guard::host_try(|eb| {
                // SAFETY: `vc.ops`, `index`, `&mut limited` are valid.
                unsafe { sift_rs_maint_vacuum_merge(vc.ops, index, msg_level, &mut limited, eb) }
            })?;
        }
        let mut ma = SiftPmLeafArgs::default();
        ma.i[0] = 3;
        ma.p[0] = (&raw mut mt).cast();
        ma.u[0] = 8;
        leaf_op(2, &mut ma)?;
        va.u[0] = 2;
        leaf_op(2, &mut va)?;
        if step_lock != EXCLUSIVE_LOCK as c_int {
            // SAFETY: upgrades step_lock to ExclusiveLock.
            unsafe {
                maint_unlock_mode(index, step_lock);
                maint_lock_mode(index, true, EXCLUSIVE_LOCK as c_int);
            }
        }
        va.u[0] = 3;
        leaf_op(2, &mut va)?;
        pa.p[1] = c"space".as_ptr().cast_mut().cast();
        leaf_op(1, &mut pa)?;
        va.u[0] = 4;
        leaf_op(2, &mut va)?;
        let vac_owed = va.u[1] != 0;
        if !vac_owed {
            reclaim_space_impl(vc.ops, index, msg_level)?;
        }
        sift_progress_end(began);
        // SAFETY: pops errctx and unlocks maintenance page lock.
        unsafe {
            sift_errctx_pop((&raw mut ctx).cast());
            sift_maint_unlock(index);
        }
        let pers = leaf_q(2, index, ptr::null(), 16) as u8;
        // SAFETY: `maint_opts(index)` is valid.
        if limited
            && worker_kind == SIFT_WK_BM25_READ_PROMOTE
            && unsafe { (*maint_opts(index)).enabled }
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
        va.u[0] = 5;
        leaf_op(2, &mut va)?;
        let mut da = SiftPmLeafArgs::default();
        da.i[0] = 7;
        da.p[0] = index;
        leaf_op(1, &mut da)?;
        let (snap, nsegs, segs) = (da.p[1], da.i[1] as c_int, da.p[2].cast::<CSiftSegEntry>());
        let mut ba = SiftPmLeafArgs::default();
        ba.i[0] = 3;
        ba.p[0] = index;
        ba.u[0] = 6;
        leaf_op(2, &mut ba)?;
        // SAFETY: `vc.stats` and `segs` are valid.
        unsafe {
            (*vc.stats).num_pages = ba.u[1] as u32;
            (*vc.stats).estimated_count = false;
            if (*vc.stats).num_index_tuples == 0.0 {
                for i in 0..(nsegs.max(0) as usize) {
                    (*vc.stats).num_index_tuples += (*segs.add(i)).ndocs as f64;
                }
            }
            sift_dir_free(snap);
        }
        let mut sw = SiftPmLeafArgs::default();
        sw.i[0] = 3;
        sw.i[1] = 1;
        sw.p[0] = st.old;
        sw.u[0] = 5;
        leaf_op(2, &mut sw)?;
        // SAFETY: `st.cx` is valid.
        unsafe { pg_mcxt_delete(st.cx) };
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
        let relid = rel_id(index);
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
        let mut ta = SiftPmLeafArgs::default();
        ta.i[0] = 4;
        ta.i[1] = 0;
        ta.p[0] = (&raw mut st).cast();
        ta.u[0] = 3;
        ta.u[1] = u64::from(if vac_hold { relid } else { 0 });
        let res = leaf_op(4, &mut ta);
        if vac_hold && res.is_ok() {
            // SAFETY: releases vacuum hold.
            unsafe { sift_maint_rel_vacuum_end(relid, st.vac_succeeded, st.keep_hold) };
        }
        res
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mops_vacuumcleanup(
    ops: *const c_void,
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
        let mut qa = SiftPmLeafArgs::default();
        qa.i[0] = 3;
        qa.i[1] = 1;
        // SAFETY: `info` is valid.
        qa.p[0] = unsafe { (*info).index };
        qa.p[1] = (&raw mut vc).cast();
        qa.u[0] = 0;
        leaf_op(2, &mut qa)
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
            let mut oa = SiftPmLeafArgs::default();
            oa.i[0] = 8;
            oa.u[0] = 4;
            oa.u[1] = u64::from(o.heap);
            oa.u[2] = u64::from(o.index);
            leaf_op(3, &mut oa)?;
            let (heap, idx) = (oa.p[0], oa.p[1]);
            let mut run = OwedRun {
                space: o.space,
                arg: o.arg,
                message_level: o.message_level,
                index: idx,
            };
            let mut qa = SiftPmLeafArgs::default();
            qa.i[0] = 3;
            qa.i[1] = 2;
            qa.p[0] = idx;
            qa.p[1] = (&raw mut run).cast();
            qa.u[0] = 0;
            let qres = leaf_op(2, &mut qa);
            let mut ca = SiftPmLeafArgs::default();
            ca.i[0] = 8;
            ca.p[0] = heap;
            ca.p[1] = idx;
            ca.u[0] = 5;
            ca.u[1] = u64::from(qres.is_ok() && qa.u[1] != 0);
            let cres = leaf_op(3, &mut ca);
            qres?;
            cres?;
        }
        Ok(())
    });
}

fn owe(
    info: *const CIndexVacuumInfo,
    space: unsafe extern "C" fn(*mut c_void, *const c_void, c_int),
    arg: *const c_void,
) -> bool {
    pg_call(|| {
        sift_xact_touch();
        // SAFETY: `info` is valid.
        let (idx_oid, heap_oid, msg_lvl) = unsafe {
            let i = &*info;
            (rel_id(i.index), rel_id(i.heaprel), i.message_level)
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
            let mut a = SiftPmLeafArgs::default();
            a.i[0] = 8;
            a.i[1] = 0;
            a.u[0] = 3;
            leaf_op(3, &mut a)?;
            OWED_HOOKED.with(|h| h.set(true));
        }
        Ok(())
    });
    true
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_vacuum_snapshot_blocked() -> bool {
    leaf_q(1, ptr::null(), ptr::null(), 7) != 0
        && sift_rs_vacuum_parallel_defer(true, leaf_q(1, ptr::null(), ptr::null(), 10) != 0)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_vacuum_maint_snap(latest: bool) -> *mut c_void {
    if leaf_q(1, ptr::null(), ptr::null(), 7) != 0 {
        if leaf_q(1, ptr::null(), ptr::null(), 10) == 0 {
            return ptr::null_mut();
        }
        let mut out = ptr::null_mut();
        pg_call(|| {
            let mut a = SiftPmLeafArgs::default();
            a.i[0] = 5;
            a.i[1] = 1;
            leaf_op(3, &mut a)?;
            out = a.u[0] as usize as *mut c_void;
            Ok(())
        });
        return out;
    }
    let mut out = ptr::null_mut();
    pg_call(|| {
        let mut a = SiftPmLeafArgs::default();
        a.i[0] = 5;
        a.i[1] = i64::from(!latest);
        leaf_op(3, &mut a)?;
        out = a.u[0] as usize as *mut c_void;
        Ok(())
    });
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vacuum_owes(
    info: *mut CIndexVacuumInfo,
    space: unsafe extern "C" fn(*mut c_void, *const c_void, c_int),
    arg: *const c_void,
) -> bool {
    // SAFETY: pure check.
    (unsafe { sift_xid_unassignable() }) && owe(info, space, arg)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vacuum_defer(
    info: *mut CIndexVacuumInfo,
    space: unsafe extern "C" fn(*mut c_void, *const c_void, c_int),
    arg: *const c_void,
) -> bool {
    sift_vacuum_snapshot_blocked()
        && leaf_q(1, ptr::null(), ptr::null(), 8) == 0
        && owe(info, space, arg)
}

fn online_shrink_impl(
    ops: *const c_void,
    index: *mut c_void,
    elevel: c_int,
) -> Result<u64, SiftError> {
    let mut a = SiftPmLeafArgs::default();
    a.i[0] = 4;
    a.i[1] = i64::from(elevel);
    a.p[0] = ops.cast_mut();
    a.p[2] = index;
    a.u[0] = 6;
    leaf_op(2, &mut a)?;
    Ok(a.u[1])
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_shrink(
    ops: *const c_void,
    index: *mut c_void,
    elevel: c_int,
) -> u64 {
    let mut out = 0u64;
    pg_call(|| {
        out = online_shrink_impl(ops, index, elevel)?;
        Ok(())
    });
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_online_fallback_body(
    ops: *const c_void,
    index: *mut c_void,
    elevel: c_int,
) {
    pg_call(|| {
        let moved = online_shrink_impl(ops, index, elevel)?;
        let mut ba = SiftPmLeafArgs::default();
        ba.i[0] = 4;
        ba.i[1] = i64::from(elevel);
        ba.i[2] = 0;
        ba.p[2] = index;
        ba.u[0] = 9;
        leaf_op(2, &mut ba)?;
        let freed = ba.u[1];
        let mut ra = SiftPmLeafArgs::default();
        ra.i[0] = 4;
        ra.i[1] = i64::from(elevel);
        ra.p[2] = index;
        ra.u[0] = 10;
        ra.u[1] = moved;
        ra.u[2] = freed;
        leaf_op(2, &mut ra)
    });
}

fn online_fallback_impl(
    ops: *const c_void,
    index: *mut c_void,
    elevel: c_int,
) -> Result<(), SiftError> {
    if !sift_maint_cut_lock_busy() {
        return Ok(());
    }
    sift_maint_online_fallback(true);
    let mut a = SiftPmLeafArgs::default();
    a.i[0] = 4;
    a.i[1] = 1;
    a.i[2] = i64::from(elevel);
    a.p[0] = ops.cast_mut();
    a.p[1] = index;
    a.u[0] = 3;
    let res = leaf_op(4, &mut a);
    sift_maint_online_fallback(false);
    res
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_fallback(ops: *const c_void, index: *mut c_void, elevel: c_int) {
    pg_call(|| online_fallback_impl(ops, index, elevel));
}

fn reclaim_space_impl(
    ops: *const c_void,
    index: *mut c_void,
    elevel: c_int,
) -> Result<(), SiftError> {
    let mut ta = SiftPmLeafArgs::default();
    ta.i[0] = 4;
    ta.p[0] = ops.cast_mut();
    ta.p[2] = index;
    ta.u[0] = 7;
    leaf_op(2, &mut ta)?;
    if ta.u[1] == 0 {
        return Ok(());
    }
    let _ = online_shrink_impl(ops, index, elevel)?;
    let mut sa = SiftPmLeafArgs::default();
    sa.i[0] = 4;
    sa.i[1] = i64::from(elevel);
    sa.p[2] = index;
    sa.u[0] = 8;
    sa.u[1] = sift_vacuum_rewrite_cap();
    leaf_op(2, &mut sa)?;
    online_fallback_impl(ops, index, elevel)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mops_reclaim_space(
    ops: *const c_void,
    index: *mut c_void,
    elevel: c_int,
) {
    pg_call(|| reclaim_space_impl(ops, index, elevel));
}

pub(crate) fn cut_free_end_impl(
    ops: *const c_void,
    index: *mut c_void,
    released: bool,
) -> Result<(), SiftError> {
    let mut ta = SiftPmLeafArgs::default();
    ta.i[0] = 4;
    ta.p[0] = ops.cast_mut();
    ta.p[2] = index;
    ta.u[0] = 7;
    leaf_op(2, &mut ta)?;
    if ta.u[1] == 0 || recovery_in_progress() {
        return Ok(());
    }
    if sift_worker_paced()
        && !sift_maint_step_cold_admitted()
        && sift_pacer_defer(SIFT_TIER_P3, rel_id(index))
    {
        return Ok(());
    }
    // SAFETY: `index` is valid.
    let _ = unsafe { sift_maint_lock(index, true) };
    let mut ba = SiftPmLeafArgs::default();
    ba.i[0] = 4;
    ba.i[1] = i64::from(DEBUG1);
    ba.i[2] = i64::from(released);
    ba.p[2] = index;
    ba.u[0] = 9;
    let r1 = leaf_op(2, &mut ba);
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn cut_free_end(ops: *const c_void, index: *mut c_void, released: bool) {
    pg_call(|| cut_free_end_impl(ops, index, released));
}
