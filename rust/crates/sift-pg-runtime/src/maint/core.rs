pub(super) use crate::abi::consts::SIFT_STEP_DONE;
use crate::crt::errctx_extlock::{sift_errctx_pop, sift_errctx_push};
use crate::crt::progress_ops::sift_progress_end;
use crate::f1::dml::maint_orch::{sift_tbl_bulk_load_pending, sift_tbl_bulk_load_publish};
use crate::f1::store::types::{CSiftExtent, CSiftSegEntry};
use crate::maint::{EXCLUSIVE_LOCK, maintenance_reads, now_ts, pg_call, rel_id, sift_dir_free};
use crate::maint::{pg, vacuum};
use core::cell::Cell;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicI64, Ordering};
use sift_abi::{HostMaintOps, HostRel, SiftErrBuf, SiftStatus};
use sift_pg_agg_plan_cold::plan::maint::orch::DirSnapInfo;
use sift_pg_agg_plan_cold::plan::maint::orch_ext::{sift_rs_maint_count_sealed, sift_rs_maint_room_segments};
use sift_pg_agg_plan_cold::plan::maint::step::{sift_rs_maint_f1_in_backoff, sift_rs_maint_f1_retry_at};
use sift_pg_base::guard::{self, opt_slice};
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
    OPTIONS_INDEX.with(|c| c.set(rel_id(index.cast())));
    OPTIONS_XID.with(|c| c.set(maintenance_reads::get_top_transaction_id() as u32));
}
pub unsafe fn maint_lock_mode(index: *mut HostRel, wait: bool, mode: c_int) -> bool {
    let mut got = false;
    pg_call(|| {
        got = unsafe { pg::lock_page(index, mode, wait)? };
        Ok(())
    });
    got
}
pub unsafe fn maint_unlock_mode(index: *mut HostRel, mode: c_int) {
    let cur_xid = maintenance_reads::get_top_transaction_id_if_any();
    if OPTIONS_INDEX.with(Cell::get) == rel_id(index.cast()) && OPTIONS_XID.with(Cell::get) == cur_xid {
        return;
    }
    let _ = unsafe { maintenance_reads::unlock_page(index, mode) };
}
pub unsafe extern "C" fn sift_maint_lock(index: *mut HostRel, wait: bool) -> bool {
    unsafe { maint_lock_mode(index, wait, EXCLUSIVE_LOCK) }
}
pub unsafe extern "C" fn sift_maint_unlock(index: *mut HostRel) {
    unsafe { maint_unlock_mode(index, EXCLUSIVE_LOCK) }
}
pub fn host_mops_is_index_try(ops: &HostMaintOps, index: &HostRel) -> Result<bool, sift_host::SiftError> {
    let mut v = 0u64;
    // SAFETY: `ops` and `index` are valid references for this call; PG errors are captured into `err`.
    unsafe {
        sift_pg_base::host_result!(pg::sift_pg_maint_is_index(
            crate::ffi_ptr(core::ptr::from_ref(ops)),
            index.as_ptr(),
            &mut v,
        ))?;
    }
    Ok(v != 0)
}
pub fn host_imm_extents_extend(
    index: &HostRel,
    seg: &CSiftSegEntry,
    out: &mut Vec<CSiftExtent>,
) -> Result<(), sift_host::SiftError> {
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
pub fn host_dir_snap_info_try(index: &HostRel) -> Result<DirSnapInfo, sift_host::SiftError> {
    // SAFETY: `index` is an open relation; `dir_read_raw` runs under `pg_try_call` and its snapshot is freed below.
    unsafe {
        let d = sift_pg_base::pg::pg_try_call(|| pg::dir_read_raw(index.as_ptr()))?;
        let (snap, nsegs, segs, cap, flags, req_at) = (d.snap, d.nsegs, d.segs, d.cap, d.flags, d.req_at);
        let mut ti = [0u64; 6];
        let _ = maintenance_reads::strstr(ptr::null(), ti.as_mut_ptr().cast());
        let test_room = ti[0] as i64 as i32;
        let nsealed = sift_rs_maint_count_sealed(opt_slice(segs, nsegs.max(0) as usize));
        let nap = maintenance_reads::maintenance_naptime() as i64;
        let bo_lim = maintenance_reads::limit_or() as i64;
        let now = now_ts();
        let info = DirSnapInfo {
            nsegs,
            nsealed,
            room: sift_rs_maint_room_segments(cap, test_room),
            flags,
            in_bo: sift_rs_maint_f1_in_backoff(now, req_at, flags, nap, false, bo_lim),
            in_p0: sift_rs_maint_f1_in_backoff(now, req_at, flags, nap, true, bo_lim),
            retry_at: sift_rs_maint_f1_retry_at(req_at, flags, nap, nsealed > 0, bo_lim),
        };
        sift_dir_free(snap.cast());
        Ok(info)
    }
}
pub unsafe fn host_step_lock_mode(ops: *const HostMaintOps) -> c_int {
    unsafe { (*ops.cast::<CMaintOpsHead>()).step_lock }
}
pub unsafe fn host_lock_try(
    index: *mut HostRel,
    wait: bool,
    mode: c_int,
    got_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut got = 0u64;
    let st = unsafe { pg::sift_pg_maint_lock_page(index, i64::from(mode), u64::from(wait), &mut got, err) };
    if st.is_ok() {
        unsafe { *got_out = got != 0 };
    }
    st
}
pub unsafe fn host_page_unlock(index: *mut HostRel, mode: c_int) {
    unsafe { maint_unlock_mode(index, mode) };
}
pub fn host_wait_claim_try(index: &HostRel, generation: u64) -> Result<(), sift_host::SiftError> {
    let start = now_ts();
    // SAFETY: `index` is an open relation; PG errors are captured by `pg::claim`.
    unsafe { pg::claim(index.as_ptr(), generation)? };
    host_note_wait_done(start);
    Ok(())
}
pub fn host_promote_next_try(
    ops: &HostMaintOps,
    index: &HostRel,
    propagate: bool,
) -> Result<(c_int, u64), sift_host::SiftError> {
    let (mut v0, mut v1) = (u64::from(propagate), 0u64);
    // SAFETY: `ops` and `index` are valid references for this call; PG errors are captured into `err`.
    unsafe {
        sift_pg_base::host_result!(pg::sift_pg_maint_promote_next(
            crate::ffi_ptr(core::ptr::from_ref(ops)),
            index.as_ptr(),
            &mut v0,
            &mut v1,
        ))?;
    }
    Ok((v0 as c_int, v1))
}
pub fn host_merge_next_try(
    ops: &HostMaintOps,
    index: &HostRel,
    force: bool,
    goal: c_int,
    propagate: bool,
) -> Result<(c_int, u64), sift_host::SiftError> {
    let (mut v0, mut v2) = (u64::from(force), 0u64);
    // SAFETY: `ops` and `index` are valid references for this call; PG errors are captured into `err`.
    unsafe {
        sift_pg_base::host_result!(pg::sift_pg_maint_merge_next(
            crate::ffi_ptr(core::ptr::from_ref(ops)),
            index.as_ptr(),
            i64::from(goal),
            &mut v0,
            u64::from(propagate),
            &mut v2,
        ))?;
    }
    Ok((v0 as c_int, v2))
}
pub fn host_seal_try(ops: &HostMaintOps, index: &HostRel, force: bool) -> Result<u64, sift_host::SiftError> {
    let mut v0 = u64::from(force);
    // SAFETY: `ops` and `index` are valid references for this call; PG errors are captured into `err`.
    unsafe {
        sift_pg_base::host_result!(pg::sift_pg_maint_seal(
            crate::ffi_ptr(core::ptr::from_ref(ops)),
            index.as_ptr(),
            &mut v0,
        ))?;
    }
    Ok(v0)
}
pub unsafe fn host_check_interrupts_try(err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { sift_pg_base::pg::externs::sift_r3_host_check_interrupts(err) }
}
pub unsafe fn host_progress_begin_try(
    index: *mut HostRel,
    job: c_int,
    phase: *const c_char,
    began_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_pg_base::pg::pg_try_eb(err, || {
            if job >= 0 {
                *began_out = crate::crt::progress_ops::sift_progress_begin(index, job);
            }
            crate::crt::progress_ops::sift_progress_phase(index, phase);
        })
    }
}
pub fn host_progress_end(began: bool) {
    sift_progress_end(began);
}
pub unsafe fn host_errctx_push(ctx: *mut c_void, index: *mut HostRel) {
    unsafe { sift_errctx_push(ctx.cast(), rel_id(index.cast())) };
}
pub unsafe fn host_errctx_pop(ctx: *mut c_void) {
    unsafe { sift_errctx_pop(ctx.cast()) };
}
pub unsafe fn host_bulk_load_pending(index: *mut HostRel) -> bool {
    let indrelid = unsafe { maintenance_reads::index_relation_id(index) } as u32;
    sift_tbl_bulk_load_pending(indrelid)
}
pub unsafe fn host_bulk_load_publish(index: *mut HostRel) {
    let indrelid = unsafe { maintenance_reads::index_relation_id(index) } as u32;
    sift_tbl_bulk_load_publish(indrelid);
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
pub unsafe fn host_log_stall_try(index: *mut HostRel, start_us: i64, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { sift_pg_base::pg::pg_try_eb(err, || crate::crt::ops_inspect::sift_log_stall(index, start_us)) }
}
pub unsafe fn host_async_request_try(
    ops: *const HostMaintOps,
    index: *mut HostRel,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            if maintenance_reads::async_maintenance() != 0 {
                let wk = (*ops.cast::<CMaintOpsHead>()).worker;
                let _ = request_worker_impl(index, wk)?;
            }
            Ok(())
        };
        guard::run_ffi(err, _f)
    }
}
pub unsafe fn host_rewrite_due_try(
    ops: *const HostMaintOps,
    index: *mut HostRel,
    why_out: *mut *const c_char,
    all_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (mut why, mut all) = (ptr::null(), 0u64);
        let st = pg::sift_pg_maint_rewrite_due(crate::ffi_ptr(ops), index, &mut why, &mut all, err);
        if st.is_ok() {
            *why_out = why;
            *all_out = all != 0;
        }
        st
    }
}
pub unsafe fn host_cut_free_end_try(
    ops: *const HostMaintOps,
    index: *mut HostRel,
    released: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    {
        let _f = || vacuum::cut_free_end_impl(ops, index, released);
        unsafe { guard::run_ffi(err, _f) }
    }
}
pub unsafe fn host_log_rewrite_try(
    index: *mut HostRel,
    all: bool,
    why: *const c_char,
    start_us: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg::sift_pg_maint_log_maint(index, why, start_us, -1, 1, u64::from(all), u64::MAX, err) }
}
pub unsafe fn host_worker_ok_try(index: *mut HostRel, job: c_int, began_us: i64, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { sift_pg_base::pg::pg_try_eb(err, || crate::crt::host::worker_par::sift_worker_ok(index, job, began_us)) }
}
pub unsafe fn host_schedule_f1_retry_try(index: *mut HostRel, retry_at: i64, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let _f = || {
            sift_maint_schedule_f1_retry(index, retry_at);
            Ok(())
        };
        guard::run_ffi(err, _f)
    }
}
pub(super) use crate::abi::consts::SIFT_META_FAILURES_MASK;
pub use crate::maint::core_ops_req::*;
