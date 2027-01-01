pub(super) use crate::abi::consts::SIFT_STEP_DONE;
use crate::crt::errctx_extlock::{CErrCtx, sift_errctx_pop, sift_errctx_push};
use crate::crt::progress_ops::sift_progress_end;
use crate::f1::dml::maint_orch::{sift_tbl_bulk_load_pending, sift_tbl_bulk_load_publish};
use crate::f1::store::types::{CSiftExtent, CSiftSegEntry};
use crate::maint::{EXCLUSIVE_LOCK, maintenance_reads, now_ts, pg_call};
use crate::maint::{pg, vacuum};
use core::cell::Cell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicI64, Ordering};
use sift_abi::{HostMaintOps, HostRel};
use sift_host::SiftError;
use sift_pg_agg_plan_cold::plan::maint::orch::DirSnapInfo;
use sift_pg_agg_plan_cold::plan::maint::orch_ext::{sift_rs_maint_count_sealed, sift_rs_maint_room_segments};
use sift_pg_agg_plan_cold::plan::maint::step::{sift_rs_maint_f1_in_backoff, sift_rs_maint_f1_retry_at};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::RelFields;
use sift_pg_base::zero::FromZeros;
use std::ffi::CString;
sift_pg_base::pg_backend_local! {
    static OPTIONS_INDEX: Cell<u32> = const { Cell::new(0) };
    static OPTIONS_XID: Cell<u32> = const { Cell::new(0) };
}
/// Prefix of `SiftMaintOps` (`src/core/ffi.h`).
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
pub use sift_maint::maint_core_abi_types::{CMetaPageHead, CMetaStamp};
pub(crate) fn ops_head(ops: &HostMaintOps) -> &CMaintOpsHead {
    // SAFETY: every operation table starts with `CMaintOpsHead`.
    unsafe { &*core::ptr::from_ref(ops).cast::<CMaintOpsHead>() }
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
const _: () = assert!(core::mem::offset_of!(CDirectoryHead, nsegs) == 4);
const _: () = assert!(core::mem::offset_of!(CDirectoryHead, segs) == 8);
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
pub unsafe extern "C" fn sift_maint_options_written(index: *mut HostRel) {
    // SAFETY: C passes an open relation.
    let index = unsafe { &*index };
    OPTIONS_INDEX.with(|c| c.set(index.oid()));
    OPTIONS_XID.with(|c| c.set(maintenance_reads::get_top_transaction_id() as u32));
}
pub fn maint_lock_mode(index: &HostRel, wait: bool, mode: c_int) -> bool {
    let mut got = false;
    pg_call(|| {
        got = pg::lock_page(index, mode, wait)?;
        Ok(())
    });
    got
}
pub fn maint_unlock_mode(index: &HostRel, mode: c_int) {
    let cur_xid = maintenance_reads::get_top_transaction_id_if_any();
    if OPTIONS_INDEX.with(Cell::get) == index.oid() && OPTIONS_XID.with(Cell::get) == cur_xid {
        return;
    }
    maintenance_reads::unlock_page(index, mode);
}
pub unsafe extern "C" fn sift_maint_lock(index: *mut HostRel, wait: bool) -> bool {
    // SAFETY: C passes an open index.
    maint_lock_mode(unsafe { &*index }, wait, EXCLUSIVE_LOCK)
}
pub unsafe extern "C" fn sift_maint_unlock(index: *mut HostRel) {
    // SAFETY: C passes an open index.
    maint_unlock_mode(unsafe { &*index }, EXCLUSIVE_LOCK);
}
pub fn host_mops_is_index_try(ops: &HostMaintOps, index: &HostRel) -> Result<bool, SiftError> {
    pg::is_index(ops, index)
}
pub fn host_imm_extents_extend(
    index: &HostRel,
    seg: &CSiftSegEntry,
    out: &mut Vec<CSiftExtent>,
) -> Result<(), SiftError> {
    let mut k: c_int = 0;
    // SAFETY: `index` and `seg` are valid references; `pg_try_call` catches PG errors; `ext` is valid for `k` items.
    let ext = unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            crate::crt::host::io_meta::sift_store_immutable_extents(
                index.as_ptr(),
                core::ptr::from_ref(seg).cast(),
                &mut k,
            )
        })?
    };
    let ext: *const CSiftExtent = ext.cast();
    let exts = unsafe { opt_slice(ext, k.max(0) as usize) };
    out.extend_from_slice(exts);
    Ok(())
}
pub fn host_dir_snap_info_try(index: &HostRel) -> Result<DirSnapInfo, SiftError> {
    let d = pg::dir_read(index)?;
    let (flags, req_at) = (d.meta().flags, d.meta().maint_requested_at);
    let mut ti = [0u64; 6];
    // SAFETY: the testing read fills at most the six words.
    let _ = unsafe { maintenance_reads::strstr(ptr::null(), ti.as_mut_ptr().cast()) };
    let test_room = ti[0] as i64 as i32;
    let nsealed = sift_rs_maint_count_sealed(d.segs());
    let nap = maintenance_reads::maintenance_naptime() as i64;
    let bo_lim = maintenance_reads::limit_or() as i64;
    let now = now_ts();
    Ok(DirSnapInfo {
        nsegs: d.snap().nsegs,
        nsealed,
        room: sift_rs_maint_room_segments(d.capacity(), test_room),
        flags,
        in_bo: sift_rs_maint_f1_in_backoff(now, req_at, flags, nap, false, bo_lim),
        in_p0: sift_rs_maint_f1_in_backoff(now, req_at, flags, nap, true, bo_lim),
        retry_at: sift_rs_maint_f1_retry_at(req_at, flags, nap, nsealed > 0, bo_lim),
    })
}
pub fn host_step_lock_mode(ops: &HostMaintOps) -> c_int {
    ops_head(ops).step_lock
}
pub fn host_with_page_lock(
    index: &HostRel,
    wait: bool,
    mode: c_int,
    f: &mut dyn FnMut() -> Result<(), SiftError>,
) -> Result<bool, SiftError> {
    if !pg::lock_page(index, mode, wait)? {
        return Ok(false);
    }
    let done = named_in_errors(index, f);
    maint_unlock_mode(index, mode);
    done.map(|()| true)
}
/// Runs `f` with the index named in the context of errors.
pub(crate) fn named_in_errors<R>(index: &HostRel, f: impl FnOnce() -> R) -> R {
    let mut ctx: CErrCtx = FromZeros::new_zeroed();
    // SAFETY: `ctx` stays in place until it is taken off again below. An error that jumps over this frame
    // resets PostgreSQL's context stack.
    unsafe { sift_errctx_push(&raw mut ctx, index.oid()) };
    let done = f();
    // SAFETY: `ctx` was pushed above.
    unsafe { sift_errctx_pop(&raw mut ctx) };
    done
}
pub fn host_wait_claim_try(index: &HostRel, generation: u64) -> Result<(), SiftError> {
    let start = now_ts();
    pg::claim(index, generation)?;
    host_note_wait_done(start);
    Ok(())
}
pub fn host_promote_next_try(ops: &HostMaintOps, index: &HostRel, propagate: bool) -> Result<(c_int, u64), SiftError> {
    let (mut v0, mut v1) = (u64::from(propagate), 0u64);
    pg::promote_next(ops, index, &mut v0, &mut v1)?;
    Ok((v0 as c_int, v1))
}
pub fn host_merge_next_try(
    ops: &HostMaintOps,
    index: &HostRel,
    force: bool,
    goal: c_int,
    propagate: bool,
) -> Result<(c_int, u64), SiftError> {
    let (mut v0, mut v2) = (u64::from(force), 0u64);
    pg::merge_next(ops, index, i64::from(goal), &mut v0, u64::from(propagate), &mut v2)?;
    Ok((v0 as c_int, v2))
}
pub fn host_seal_try(ops: &HostMaintOps, index: &HostRel, force: bool) -> Result<u64, SiftError> {
    let mut v0 = u64::from(force);
    pg::seal(ops, index, &mut v0)?;
    Ok(v0)
}
pub fn host_progress_begin_try(index: &HostRel, job: c_int, phase: &CStr) -> Result<bool, SiftError> {
    // SAFETY: `index` is an open relation and `phase` is a valid NUL-terminated C string.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let began =
                if job >= 0 { crate::crt::progress_ops::sift_progress_begin(index.as_ptr(), job) } else { false };
            crate::crt::progress_ops::sift_progress_phase(index.as_ptr(), phase.as_ptr());
            began
        })
    }
}
pub fn host_progress_end(began: bool) {
    sift_progress_end(began);
}
pub fn host_bulk_load_pending(index: &HostRel) -> bool {
    index.indexed_table().is_some_and(sift_tbl_bulk_load_pending)
}
pub fn host_bulk_load_publish(index: &HostRel) {
    if let Some(table) = index.indexed_table() {
        sift_tbl_bulk_load_publish(table);
    }
}
pub fn host_now_us() -> i64 {
    now_ts()
}
pub fn host_note_wait_done(start_us: i64) {
    let mut ti = [core::ptr::null_mut::<c_void>(); 6];
    let _ = unsafe { maintenance_reads::strstr(ptr::null(), ti.as_mut_ptr().cast()) };
    let ptr = ti[3].cast::<AtomicI64>();
    if !ptr.is_null() {
        let elapsed = now_ts() - start_us;
        let _ = unsafe { (*ptr).fetch_max(elapsed, Ordering::Relaxed) };
    }
}
pub fn host_log_stall_try(index: &HostRel, start_us: i64) -> Result<(), SiftError> {
    // SAFETY: `index` is an open relation; `pg_try_call` catches PG errors.
    unsafe { sift_pg_base::pg::pg_try_call(|| crate::crt::ops_inspect::sift_log_stall(&*index.as_ptr(), start_us)) }
}
pub fn host_async_request_try(ops: &HostMaintOps, index: &HostRel) -> Result<(), SiftError> {
    if maintenance_reads::async_maintenance() != 0 {
        let wk = ops_head(ops).worker;
        let _ = request_worker_impl(index, wk)?;
    }
    Ok(())
}
pub fn host_rewrite_due_try(ops: &HostMaintOps, index: &HostRel) -> Result<Option<(CString, bool)>, SiftError> {
    let (mut why, mut all) = (ptr::null(), 0u64);
    pg::rewrite_due(ops, index, &mut why, &mut all)?;
    // SAFETY: a reason that is not null is a NUL-terminated string that lives for the call.
    Ok((!why.is_null()).then(|| (unsafe { CStr::from_ptr(why) }.to_owned(), all != 0)))
}
pub fn host_cut_free_end_try(ops: &HostMaintOps, index: &HostRel, released: bool) -> Result<(), SiftError> {
    vacuum::cut_free_end_impl(ops, index, released)
}
pub fn host_log_rewrite_try(index: &HostRel, all: bool, why: &CStr, start_us: i64) -> Result<(), SiftError> {
    // SAFETY: `why` is a NUL-terminated string.
    unsafe { pg::log_maint(index, why.as_ptr(), start_us, -1, true, all, u64::MAX) }
}
pub fn host_worker_ok_try(index: &HostRel, job: c_int, began_us: i64) -> Result<(), SiftError> {
    // SAFETY: `index` is an open relation; `pg_try_call` catches PG errors.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| crate::crt::host::worker_par::sift_worker_ok(index.as_ptr(), job, began_us))
    }
}
pub fn host_schedule_f1_retry_try(index: &HostRel, retry_at: i64) -> Result<(), SiftError> {
    schedule_f1_retry(index, retry_at);
    Ok(())
}
pub(super) use crate::abi::consts::SIFT_META_FAILURES_MASK;
pub use crate::maint::core_ops_req::*;
