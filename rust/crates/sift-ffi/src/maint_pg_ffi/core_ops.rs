//! Rust replacement for `maint_core_pg.c`:
//! Maintenance page locks, direct Rust host hooks for `r3_ajsp_ffi::maint_orch`,
//! segment switch/replace/promote, F1 backoff, index open, worker request & stay loop.

use core::cell::Cell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicI64, AtomicU32, Ordering};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f1_tbl_dml_ffi::f1_maint_orch::{
    sift_tbl_bulk_load_pending, sift_tbl_bulk_load_publish,
};
use crate::plan_pg_ffi::{err_limit, err_sqlstate};
use crate::r3_ajsp_ffi::maint_orch::{DirSnapInfo, sift_rs_maint_add_written};
use crate::r3_ajsp_ffi::maint_orch_ext::{
    sift_maint_async_enabled, sift_rs_maint_count_sealed, sift_rs_maint_room_segments,
};
use crate::r3_ajsp_ffi::maint_quar_entry_ffi::sift_mops_of;
use crate::r3_ajsp_ffi::maint_step::{
    sift_rs_maint_eval_request_worker, sift_rs_maint_f1_backoff_ms, sift_rs_maint_f1_in_backoff,
    sift_rs_maint_f1_retry_at, sift_rs_maint_stay_next_nap, sift_rs_maint_switch_segments,
};
use crate::r3_core_ffi::errctx_extlock::{sift_errctx_pop, sift_errctx_push};
use crate::r3_core_ffi::progress_ops::{sift_progress_end, sift_progress_step};
use crate::r3_core_ffi::worker::{sift_worker_in_queue, sift_worker_stays};
use crate::r3_f1_ct_ffi::{CSiftExtent, CSiftSegEntry};
use crate::tbc_rest_ffi::maint_kick::sift_maint_dispatch;
use crate::tbc_rest_ffi::maint_sched::sift_maint_enqueue;
use crate::tbc_rest_ffi::maint_types::{
    CMaintReq, SIFT_ENQ_UNAVAILABLE, SIFT_MAINT_TIER_DEFAULT, SIFT_MK_BM25_MERGE,
};

use super::pacer::sift_pacer_running_backends;
use super::runtime::{sift_maint_table, sift_maint_wake_here};
use super::vacuum::cut_free_end;
use super::{
    EXCLUSIVE_LOCK, RELPERSISTENCE_TEMP, ROW_EXCLUSIVE_LOCK, SIFT_MAINT_MODE_LAUNCHER,
    SIFT_WK_BM25_READ_PROMOTE, SIFT_WK_COL_READ_PROMOTE, SIFT_WK_TBL_SETTLE, SiftPmLeafArgs,
    fetch_shmem_ptrs, leaf_op, leaf_op_st, leaf_q, maint_opts, my_db_id, now_ts, pg_call,
    recovery_in_progress, rel_id, server_host_ptr, sift_dir_free, sift_maint_context,
};

pub(super) const SIFT_DIR_WIDE_MAX: c_int = 32_768;
pub(super) const SIFT_META_FAILURES_MASK: u32 = 0xFF;
pub(super) const SIFT_STEP_DONE: u32 = 1;
pub(super) const SIFT_STEP_FAILED: u32 = 2;

thread_local! {
    static OPTIONS_INDEX: Cell<u32> = const { Cell::new(0) };
    static OPTIONS_XID: Cell<u32> = const { Cell::new(0) };
}

/// Prefix of `SiftMaintOps` (`src/core/maint/maint.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMaintOpsHead {
    pub name: *const c_char,
    pub worker: u32,
    pub step_lock: c_int,
    pub vacuum_to_fixed_point: bool,
    pub vacuum_budget: bool,
    pub force_seals: bool,
}

/// Exact-layout mirror of `SiftMetaPageData` (`src/core/f1/page.h`, size 704).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMetaPageHead {
    pub magic: u32,
    pub format_major: u16,
    pub format_minor: u16,
    pub k1: f32,
    pub b: f32,
    pub analyzer_hash: u32,
    pub flags: u32,
    pub next_gen: u64,
    pub ndocs: u64,
    pub sum_dl: u64,
    pub freelist_head: u32,
    pub high_water: u32,
    pub maint_requested_at: i64,
    pub _tail: [u8; 700 - 64],
    pub inserted: u32,
}

/// Prefix of `SiftDirectoryData` (`src/core/f1/page.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDirectoryHead {
    pub version: u32,
    pub nsegs: u16,
    pub reserved: u16,
    pub segs: [CSiftSegEntry; 1],
}

/// Mirror of `SiftMaintSwitch` (`src/core/maint/dir_maint.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMaintSwitch {
    pub part_first: c_int,
    pub part_n: c_int,
    pub part_lo: *const c_void,
    pub old: *const u64,
    pub nold: c_int,
    pub _pad0: c_int,
    pub neu: *const CSiftSegEntry,
    pub more: *const CSiftSegEntry,
    pub nmore: c_int,
    pub inserted: u32,
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_options_written(index: *mut c_void) {
    OPTIONS_INDEX.with(|c| c.set(rel_id(index)));
    OPTIONS_XID.with(|c| c.set(leaf_q(2, ptr::null(), ptr::null(), 19) as u32));
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn maint_lock_mode(index: *mut c_void, wait: bool, mode: c_int) -> bool {
    let mut got = false;
    pg_call(|| {
        let mut a = SiftPmLeafArgs::default();
        a.i[0] = 8;
        a.i[1] = i64::from(mode);
        a.p[0] = index;
        a.u[0] = u64::from(wait);
        leaf_op(1, &mut a)?;
        got = a.u[1] != 0;
        Ok(())
    });
    got
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn maint_unlock_mode(index: *mut c_void, mode: c_int) {
    let cur_xid = leaf_q(1, ptr::null(), ptr::null(), 23) as u32;
    if OPTIONS_INDEX.with(Cell::get) == rel_id(index) && OPTIONS_XID.with(Cell::get) == cur_xid {
        return;
    }
    let _ = leaf_q(3, index, mode as usize as *const c_void, 0);
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_lock(index: *mut c_void, wait: bool) -> bool {
    // SAFETY: `index` is valid.
    unsafe { maint_lock_mode(index, wait, EXCLUSIVE_LOCK as c_int) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_unlock(index: *mut c_void) {
    // SAFETY: `index` is valid.
    unsafe { maint_unlock_mode(index, EXCLUSIVE_LOCK as c_int) }
}

/* ---- Direct Rust host hooks for `r3_ajsp_ffi::maint_orch` & `maint_orch_ext` ---- */

pub(crate) unsafe fn host_mops_is_index_try(
    ops: *const c_void,
    index: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftPmLeafArgs::default();
    a.i[0] = 0;
    a.p[0] = ops.cast_mut();
    a.p[1] = index;
    // SAFETY: runs inside `SIFT_HOST_TRY`.
    let st = unsafe { leaf_op_st(1, &mut a, err) };
    if st.is_ok() {
        // SAFETY: `out` is writable.
        unsafe { *out = a.u[0] != 0 };
    }
    st
}

pub(crate) unsafe fn host_imm_extents_try(
    index: *mut c_void,
    seg: *const CSiftSegEntry,
    ext_out: *mut *const CSiftExtent,
    k_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftPmLeafArgs::default();
    a.i[0] = 1;
    a.p[0] = index;
    a.p[1] = seg.cast_mut().cast();
    // SAFETY: runs inside `SIFT_HOST_TRY`.
    let st = unsafe { leaf_op_st(1, &mut a, err) };
    if st.is_ok() {
        // SAFETY: out pointers are writable.
        unsafe {
            *ext_out = a.u[0] as usize as *const CSiftExtent;
            *k_out = a.i[1] as c_int;
        }
    }
    st
}

pub(crate) unsafe fn host_dir_snap_info_try(
    index: *mut c_void,
    out: *mut DirSnapInfo,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftPmLeafArgs::default();
    a.i[0] = 7;
    a.p[0] = index;
    // SAFETY: runs inside `SIFT_HOST_TRY`.
    let st = unsafe { leaf_op_st(1, &mut a, err) };
    if !st.is_ok() {
        return st;
    }
    let snap = a.p[1];
    let nsegs = a.i[1] as c_int;
    let segs = a.p[2].cast::<CSiftSegEntry>();
    let cap = a.i[2] as c_int;
    let flags = a.u[0] as u32;
    let req_at = a.u[1] as i64;
    let mut ti = [0u64; 6];
    let _ = leaf_q(3, ptr::null(), ti.as_mut_ptr().cast(), 14);
    let test_room = ti[0] as i64 as c_int;
    // SAFETY: `segs` holds `nsegs` entries.
    let nsealed = unsafe { sift_rs_maint_count_sealed(segs, nsegs) };
    let nap = leaf_q(2, ptr::null(), ptr::null(), 1) as i64;
    let bo_lim = leaf_q(2, ptr::null(), ptr::null(), 6) as i64;
    let now = now_ts();
    // SAFETY: `out` is writable; `snap` is freed.
    unsafe {
        *out = DirSnapInfo {
            nsegs,
            nsealed,
            room: sift_rs_maint_room_segments(cap, test_room),
            flags,
            in_bo: sift_rs_maint_f1_in_backoff(now, req_at, flags, nap, false, bo_lim),
            in_p0: sift_rs_maint_f1_in_backoff(now, req_at, flags, nap, true, bo_lim),
            retry_at: sift_rs_maint_f1_retry_at(req_at, flags, nap, nsealed > 0, bo_lim),
        };
        sift_dir_free(snap);
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn host_step_lock_mode(ops: *const c_void) -> c_int {
    // SAFETY: `ops` is a valid `SiftMaintOps`.
    unsafe { (*ops.cast::<CMaintOpsHead>()).step_lock }
}

pub(crate) unsafe fn host_lock_try(
    index: *mut c_void,
    wait: bool,
    mode: c_int,
    got_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftPmLeafArgs::default();
    a.i[0] = 8;
    a.i[1] = i64::from(mode);
    a.p[0] = index;
    a.u[0] = u64::from(wait);
    // SAFETY: runs inside `SIFT_HOST_TRY`.
    let st = unsafe { leaf_op_st(1, &mut a, err) };
    if st.is_ok() {
        // SAFETY: `got_out` is writable.
        unsafe { *got_out = a.u[1] != 0 };
    }
    st
}

pub(crate) unsafe fn host_page_unlock(index: *mut c_void, mode: c_int) {
    // SAFETY: `index` is valid.
    unsafe { maint_unlock_mode(index, mode) };
}

pub(crate) unsafe fn host_wait_claim_try(
    index: *mut c_void,
    generation: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let start = now_ts();
    let mut a = SiftPmLeafArgs::default();
    a.i[0] = 9;
    a.p[0] = index;
    a.u[0] = generation;
    // SAFETY: runs inside `SIFT_HOST_TRY`.
    let st = unsafe { leaf_op_st(1, &mut a, err) };
    if st.is_ok() {
        host_note_wait_done(start);
    }
    st
}

#[allow(clippy::too_many_arguments)]
unsafe fn host_step_next_try(
    sub: i64,
    ops: *const c_void,
    index: *mut c_void,
    u0: bool,
    u1: bool,
    goal: c_int,
    busy_slot: usize,
    busy_out: *mut u64,
    res_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftPmLeafArgs::default();
    a.i[0] = sub;
    a.i[2] = i64::from(goal);
    a.p[0] = ops.cast_mut();
    a.p[1] = index;
    a.u[0] = u64::from(u0);
    a.u[1] = u64::from(u1);
    // SAFETY: runs inside `SIFT_HOST_TRY`.
    let st = unsafe { leaf_op_st(1, &mut a, err) };
    if st.is_ok() {
        // SAFETY: out pointers are writable.
        unsafe {
            *res_out = a.u[0] as c_int;
            if !busy_out.is_null() {
                *busy_out = a.u[busy_slot];
            }
        }
    }
    st
}

pub(crate) unsafe fn host_promote_next_try(
    ops: *const c_void,
    index: *mut c_void,
    propagate: bool,
    busy_out: *mut u64,
    res_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards to `host_step_next_try` with valid out pointers.
    unsafe {
        host_step_next_try(
            2, ops, index, propagate, false, 0, 1, busy_out, res_out, err,
        )
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn host_merge_next_try(
    ops: *const c_void,
    index: *mut c_void,
    force: bool,
    goal: c_int,
    propagate: bool,
    busy_out: *mut u64,
    res_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards to `host_step_next_try` with valid out pointers.
    unsafe {
        host_step_next_try(
            3, ops, index, force, propagate, goal, 2, busy_out, res_out, err,
        )
    }
}

pub(crate) unsafe fn host_seal_try(
    ops: *const c_void,
    index: *mut c_void,
    force: bool,
    gen_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftPmLeafArgs::default();
    a.i[0] = 4;
    a.p[0] = ops.cast_mut();
    a.p[1] = index;
    a.u[0] = u64::from(force);
    // SAFETY: runs inside `SIFT_HOST_TRY`.
    let st = unsafe { leaf_op_st(1, &mut a, err) };
    if st.is_ok() {
        // SAFETY: `gen_out` is writable.
        unsafe { *gen_out = a.u[0] };
    }
    st
}

pub(crate) unsafe fn host_check_interrupts_try(err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = SiftPmLeafArgs::default();
    a.i[0] = 14;
    a.u[0] = 5;
    // SAFETY: runs inside `SIFT_HOST_TRY`.
    unsafe { leaf_op_st(1, &mut a, err) }
}

pub(crate) unsafe fn host_progress_begin_try(
    index: *mut c_void,
    job: c_int,
    phase: *const c_char,
    began_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftPmLeafArgs::default();
    a.i[0] = 10;
    a.i[1] = i64::from(job);
    a.p[0] = index;
    a.p[1] = phase.cast_mut().cast();
    // SAFETY: runs inside `SIFT_HOST_TRY`.
    let st = unsafe { leaf_op_st(1, &mut a, err) };
    if st.is_ok() && job >= 0 {
        // SAFETY: `began_out` is writable.
        unsafe { *began_out = a.u[0] != 0 };
    }
    st
}

pub(crate) unsafe fn host_progress_end(began: bool) {
    sift_progress_end(began);
}
pub(crate) unsafe fn host_errctx_push(ctx: *mut c_void, index: *mut c_void) {
    // SAFETY: `ctx` is a valid `SiftErrCtx`.
    unsafe { sift_errctx_push(ctx.cast(), rel_id(index)) };
}
pub(crate) unsafe fn host_errctx_pop(ctx: *mut c_void) {
    // SAFETY: `ctx` was pushed.
    unsafe { sift_errctx_pop(ctx.cast()) };
}
pub(crate) unsafe fn host_bulk_load_pending(index: *mut c_void) -> bool {
    let indrelid = leaf_q(2, index, ptr::null(), 15) as u32;
    sift_tbl_bulk_load_pending(indrelid)
}
pub(crate) unsafe fn host_bulk_load_publish(index: *mut c_void) {
    let indrelid = leaf_q(2, index, ptr::null(), 15) as u32;
    sift_tbl_bulk_load_publish(indrelid);
}
pub(crate) fn host_now_us() -> i64 {
    now_ts()
}
pub(crate) fn host_note_wait_done(start_us: i64) {
    let mut ti = [0u64; 6];
    let _ = leaf_q(3, ptr::null(), ti.as_mut_ptr().cast(), 14);
    let ptr = ti[3] as usize as *const AtomicI64;
    if !ptr.is_null() {
        let elapsed = now_ts() - start_us;
        // SAFETY: `sift_maint_wait_max_us` is a valid `i64` global under `SIFT_TESTING`.
        let _ = unsafe { (*ptr).fetch_max(elapsed, Ordering::Relaxed) };
    }
}

pub(crate) unsafe fn host_log_stall_try(
    index: *mut c_void,
    start_us: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftPmLeafArgs::default();
    a.i[0] = 14;
    a.i[1] = start_us;
    a.p[0] = index;
    a.u[0] = 3;
    // SAFETY: runs inside `SIFT_HOST_TRY`.
    unsafe { leaf_op_st(1, &mut a, err) }
}

pub(crate) unsafe fn host_async_request_try(
    ops: *const c_void,
    index: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        if leaf_q(2, ptr::null(), ptr::null(), 0) != 0 {
            // SAFETY: `ops` is valid.
            let wk = unsafe { (*ops.cast::<CMaintOpsHead>()).worker };
            let _ = request_worker_impl(index, wk)?;
        }
        Ok(())
    })
}

pub(crate) unsafe fn host_rewrite_due_try(
    ops: *const c_void,
    index: *mut c_void,
    why_out: *mut *const c_char,
    all_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftPmLeafArgs::default();
    a.i[0] = 11;
    a.p[0] = ops.cast_mut();
    a.p[1] = index;
    // SAFETY: runs inside `SIFT_HOST_TRY`.
    let st = unsafe { leaf_op_st(1, &mut a, err) };
    if st.is_ok() {
        // SAFETY: out pointers are writable.
        unsafe {
            *why_out = a.p[2].cast();
            *all_out = a.u[0] != 0;
        }
    }
    st
}

pub(crate) unsafe fn host_cut_free_end_try(
    ops: *const c_void,
    index: *mut c_void,
    released: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        super::vacuum::cut_free_end_impl(ops, index, released)
    })
}

pub(crate) unsafe fn host_log_rewrite_try(
    index: *mut c_void,
    all: bool,
    why: *const c_char,
    start_us: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftPmLeafArgs::default();
    a.i[0] = 12;
    a.i[1] = start_us;
    a.i[2] = -1;
    a.p[0] = index;
    a.p[1] = why.cast_mut().cast();
    a.u[0] = 1;
    a.u[1] = u64::from(all);
    a.u[2] = u64::MAX;
    // SAFETY: runs inside `SIFT_HOST_TRY`.
    unsafe { leaf_op_st(1, &mut a, err) }
}

pub(crate) unsafe fn host_worker_ok_try(
    index: *mut c_void,
    job: c_int,
    began_us: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftPmLeafArgs::default();
    a.i[0] = 14;
    a.i[1] = i64::from(job);
    a.i[2] = began_us;
    a.p[0] = index;
    a.u[0] = 4;
    // SAFETY: runs inside `SIFT_HOST_TRY`.
    unsafe { leaf_op_st(1, &mut a, err) }
}

pub(crate) unsafe fn host_schedule_f1_retry_try(
    index: *mut c_void,
    retry_at: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `index` is valid.
        unsafe { sift_maint_schedule_f1_retry(index, retry_at) };
        Ok(())
    })
}

pub use super::core_ops_req::*;
