//! Rust replacement for `maint_core_pg.c`:
//! Maintenance page locks,
//! segment switch/replace/promote, F1 backoff, index open, worker request & stay loop.

use super::maintenance_pg::{self, Request};
use core::cell::Cell;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicI64, Ordering};

use sift_abi::{HostMaintOps, HostRel, SiftErrBuf, SiftStatus};

use crate::crt::errctx_extlock::{sift_errctx_pop, sift_errctx_push};
use crate::crt::progress_ops::sift_progress_end;
use crate::f1::dml::maint_orch::{sift_tbl_bulk_load_pending, sift_tbl_bulk_load_publish};
use crate::f1::store::types::{CSiftExtent, CSiftSegEntry};
use sift_pg_agg_plan::plan::maint::orch::DirSnapInfo;
use sift_pg_agg_plan::plan::maint::orch_ext::{
    sift_rs_maint_count_sealed, sift_rs_maint_room_segments,
};
use sift_pg_agg_plan::plan::maint::step::{sift_rs_maint_f1_in_backoff, sift_rs_maint_f1_retry_at};

use super::{EXCLUSIVE_LOCK, leaf_q, now_ts, pg_call, rel_id, sift_dir_free};

pub(super) use crate::abi::consts::SIFT_STEP_DONE;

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

/// Mirror of `SiftMaintSwitch` (`src/core/maint/ffi.h`).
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
pub unsafe extern "C" fn sift_maint_options_written(index: *mut HostRel) {
    OPTIONS_INDEX.with(|c| c.set(rel_id(index.cast())));
    OPTIONS_XID.with(|c| c.set(leaf_q(2, ptr::null(), ptr::null(), 19) as u32));
}

pub unsafe fn maint_lock_mode(index: *mut HostRel, wait: bool, mode: c_int) -> bool {
    let mut got = false;
    pg_call(|| {
        let mut a = maintenance_pg::LockPage {
            arg0: (index).cast(),
            number1: i64::from(mode),
            value0: u64::from(wait),
            ..Default::default()
        };
        a.execute()?;
        got = a.value1 != 0;
        Ok(())
    });
    got
}

pub unsafe fn maint_unlock_mode(index: *mut HostRel, mode: c_int) {
    let cur_xid = leaf_q(1, ptr::null(), ptr::null(), 23) as u32;
    if OPTIONS_INDEX.with(Cell::get) == rel_id(index.cast())
        && OPTIONS_XID.with(Cell::get) == cur_xid
    {
        return;
    }
    let _ = leaf_q(3, index.cast(), mode as usize as *const c_void, 0);
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_lock(index: *mut HostRel, wait: bool) -> bool {
    // SAFETY: `index` is valid.
    unsafe { maint_lock_mode(index, wait, EXCLUSIVE_LOCK) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_unlock(index: *mut HostRel) {
    // SAFETY: `index` is valid.
    unsafe { maint_unlock_mode(index, EXCLUSIVE_LOCK) }
}

pub unsafe fn host_mops_is_index_try(
    ops: *const c_void,
    index: *mut HostRel,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = maintenance_pg::IsIndex {
        arg0: (ops.cast_mut()),
        arg1: (index).cast(),
        ..Default::default()
    };
    // SAFETY: runs inside `SIFT_HOST_TRY`.
    let st = unsafe { a.call(err) };
    if st.is_ok() {
        // SAFETY: `out` is writable.
        unsafe { *out = a.value0 != 0 };
    }
    st
}

pub unsafe fn host_imm_extents_try(
    index: *mut HostRel,
    seg: *const CSiftSegEntry,
    ext_out: *mut *const CSiftExtent,
    k_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = maintenance_pg::StoreImmutableExtents {
        arg0: (index).cast(),
        arg1: (seg.cast_mut()).cast(),
        ..Default::default()
    };
    // SAFETY: runs inside `SIFT_HOST_TRY`.
    let st = unsafe { a.call(err) };
    if st.is_ok() {
        // SAFETY: out pointers are writable.
        unsafe {
            *ext_out = a.value0 as usize as *const CSiftExtent;
            *k_out = a.number1 as c_int;
        }
    }
    st
}

pub unsafe fn host_dir_snap_info_try(
    index: *mut HostRel,
    out: *mut DirSnapInfo,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = maintenance_pg::DirRead {
        arg0: (index).cast(),
        ..Default::default()
    };
    // SAFETY: runs inside `SIFT_HOST_TRY`.
    let st = unsafe { a.call(err) };
    if !st.is_ok() {
        return st;
    }
    let snap = a.arg1;
    let nsegs = a.number1 as c_int;
    let segs = a.arg2.cast::<CSiftSegEntry>();
    let cap = a.number2 as c_int;
    let flags = a.value0 as u32;
    let req_at = a.value1 as i64;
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

pub unsafe fn host_step_lock_mode(ops: *const HostMaintOps) -> c_int {
    // SAFETY: `ops` is a valid `SiftMaintOps`.
    unsafe { (*ops.cast::<CMaintOpsHead>()).step_lock }
}

pub unsafe fn host_lock_try(
    index: *mut HostRel,
    wait: bool,
    mode: c_int,
    got_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = maintenance_pg::LockPage {
        arg0: (index).cast(),
        number1: i64::from(mode),
        value0: u64::from(wait),
        ..Default::default()
    };
    // SAFETY: runs inside `SIFT_HOST_TRY`.
    let st = unsafe { a.call(err) };
    if st.is_ok() {
        // SAFETY: `got_out` is writable.
        unsafe { *got_out = a.value1 != 0 };
    }
    st
}

pub unsafe fn host_page_unlock(index: *mut HostRel, mode: c_int) {
    // SAFETY: `index` is valid.
    unsafe { maint_unlock_mode(index, mode) };
}

pub unsafe fn host_wait_claim_try(
    index: *mut HostRel,
    generation: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let start = now_ts();
    let mut a = maintenance_pg::Claim {
        arg0: (index).cast(),
        value0: generation,
    };
    // SAFETY: runs inside `SIFT_HOST_TRY`.
    let st = unsafe { a.call(err) };
    if st.is_ok() {
        host_note_wait_done(start);
    }
    st
}

unsafe fn step_result(
    status: SiftStatus,
    result: u64,
    busy: u64,
    res_out: &mut c_int,
    busy_out: *mut u64,
) -> SiftStatus {
    if status.is_ok() {
        unsafe {
            *res_out = result as c_int;
            if let Some(out) = busy_out.as_mut() {
                *out = busy;
            }
        }
    }
    status
}

pub unsafe fn host_promote_next_try(
    ops: *const HostMaintOps,
    index: *mut HostRel,
    propagate: bool,
    busy_out: *mut u64,
    res_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = maintenance_pg::PromoteNext {
        arg0: ops.cast_mut().cast(),
        arg1: (index).cast(),
        value0: u64::from(propagate),
        ..Default::default()
    };
    // SAFETY: runs inside `SIFT_HOST_TRY`.
    let st = unsafe { a.call(err) };
    unsafe { step_result(st, a.value0, a.value1, &mut *(res_out), busy_out) }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn host_merge_next_try(
    ops: *const HostMaintOps,
    index: *mut HostRel,
    force: bool,
    goal: c_int,
    propagate: bool,
    busy_out: *mut u64,
    res_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = maintenance_pg::MergeNext {
        arg0: ops.cast_mut().cast(),
        arg1: (index).cast(),
        number2: i64::from(goal),
        value0: u64::from(force),
        value1: u64::from(propagate),
        ..Default::default()
    };
    // SAFETY: runs inside `SIFT_HOST_TRY`.
    let st = unsafe { a.call(err) };
    unsafe { step_result(st, a.value0, a.value2, &mut *(res_out), busy_out) }
}

pub unsafe fn host_seal_try(
    ops: *const HostMaintOps,
    index: *mut HostRel,
    force: bool,
    gen_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = maintenance_pg::Seal {
        arg0: ops.cast_mut().cast(),
        arg1: (index).cast(),
        value0: u64::from(force),
    };
    // SAFETY: runs inside `SIFT_HOST_TRY`.
    let st = unsafe { a.call(err) };
    if st.is_ok() {
        // SAFETY: `gen_out` is writable.
        unsafe { *gen_out = a.value0 };
    }
    st
}

pub unsafe fn host_check_interrupts_try(err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = maintenance_pg::CheckForInterrupts::default();
    // SAFETY: runs inside `SIFT_HOST_TRY`.
    unsafe { a.call(err) }
}

pub unsafe fn host_progress_begin_try(
    index: *mut HostRel,
    job: c_int,
    phase: *const c_char,
    began_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = maintenance_pg::ProgressBegin {
        arg0: (index).cast(),
        arg1: (phase.cast_mut()).cast(),
        number1: i64::from(job),
        ..Default::default()
    };
    // SAFETY: runs inside `SIFT_HOST_TRY`.
    let st = unsafe { a.call(err) };
    if st.is_ok() && job >= 0 {
        // SAFETY: `began_out` is writable.
        unsafe { *began_out = a.value0 != 0 };
    }
    st
}

pub fn host_progress_end(began: bool) {
    sift_progress_end(began);
}
pub unsafe fn host_errctx_push(ctx: *mut c_void, index: *mut HostRel) {
    // SAFETY: `ctx` is a valid `SiftErrCtx`.
    unsafe { sift_errctx_push(ctx.cast(), rel_id(index.cast())) };
}
pub unsafe fn host_errctx_pop(ctx: *mut c_void) {
    // SAFETY: `ctx` was pushed.
    unsafe { sift_errctx_pop(ctx.cast()) };
}
pub unsafe fn host_bulk_load_pending(index: *mut HostRel) -> bool {
    let indrelid = leaf_q(2, index.cast(), ptr::null(), 15) as u32;
    sift_tbl_bulk_load_pending(indrelid)
}
pub unsafe fn host_bulk_load_publish(index: *mut HostRel) {
    let indrelid = leaf_q(2, index.cast(), ptr::null(), 15) as u32;
    sift_tbl_bulk_load_publish(indrelid);
}
pub fn host_now_us() -> i64 {
    now_ts()
}
pub fn host_note_wait_done(start_us: i64) {
    let mut ti = [0u64; 6];
    let _ = leaf_q(3, ptr::null(), ti.as_mut_ptr().cast(), 14);
    let ptr = ti[3] as usize as *const AtomicI64;
    if !ptr.is_null() {
        let elapsed = now_ts() - start_us;
        // SAFETY: `sift_maint_wait_max_us` is a valid `i64` global under `SIFT_TESTING`.
        let _ = unsafe { (*ptr).fetch_max(elapsed, Ordering::Relaxed) };
    }
}

pub unsafe fn host_log_stall_try(
    index: *mut HostRel,
    start_us: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = maintenance_pg::LogStall {
        arg0: (index).cast(),
        number1: start_us,
    };
    // SAFETY: runs inside `SIFT_HOST_TRY`.
    unsafe { a.call(err) }
}

pub unsafe fn host_async_request_try(
    ops: *const HostMaintOps,
    index: *mut HostRel,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    {
        let _f = || {
            if leaf_q(2, ptr::null(), ptr::null(), 0) != 0 {
                // SAFETY: `ops` is valid.
                let wk = unsafe { (*ops.cast::<CMaintOpsHead>()).worker };
                let _ = request_worker_impl(index, wk)?;
            }
            Ok(())
        };
        unsafe { sift_pg_base::guard::run_ffi(err, _f) }
    }
}

pub unsafe fn host_rewrite_due_try(
    ops: *const HostMaintOps,
    index: *mut HostRel,
    why_out: *mut *const c_char,
    all_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = maintenance_pg::RewriteDue {
        arg0: ops.cast_mut().cast(),
        arg1: (index).cast(),
        ..Default::default()
    };
    // SAFETY: runs inside `SIFT_HOST_TRY`.
    let st = unsafe { a.call(err) };
    if st.is_ok() {
        // SAFETY: out pointers are writable.
        unsafe {
            *why_out = a.arg2.cast();
            *all_out = a.value0 != 0;
        }
    }
    st
}

pub unsafe fn host_cut_free_end_try(
    ops: *const HostMaintOps,
    index: *mut HostRel,
    released: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    {
        let _f = || super::vacuum::cut_free_end_impl(ops, index, released);
        unsafe { sift_pg_base::guard::run_ffi(err, _f) }
    }
}

pub unsafe fn host_log_rewrite_try(
    index: *mut HostRel,
    all: bool,
    why: *const c_char,
    start_us: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = maintenance_pg::LogMaint {
        arg0: (index).cast(),
        arg1: (why.cast_mut()).cast(),
        number1: start_us,
        number2: -1,
        value0: 1,
        value1: u64::from(all),
        value2: u64::MAX,
    };
    // SAFETY: runs inside `SIFT_HOST_TRY`.
    unsafe { a.call(err) }
}

pub unsafe fn host_worker_ok_try(
    index: *mut HostRel,
    job: c_int,
    began_us: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = maintenance_pg::WorkerOk {
        arg0: (index).cast(),
        number1: i64::from(job),
        number2: began_us,
    };
    // SAFETY: runs inside `SIFT_HOST_TRY`.
    unsafe { a.call(err) }
}

pub unsafe fn host_schedule_f1_retry_try(
    index: *mut HostRel,
    retry_at: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    {
        let _f = || {
            // SAFETY: `index` is valid.
            unsafe { sift_maint_schedule_f1_retry(index, retry_at) };
            Ok(())
        };
        unsafe { sift_pg_base::guard::run_ffi(err, _f) }
    }
}

pub use super::core_ops_req::*;
pub(super) use crate::abi::consts::SIFT_META_FAILURES_MASK;
