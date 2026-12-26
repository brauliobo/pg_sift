//! Live C-ABI cutover for `src/core/maint/{maint.c, sched_pg.c, vacuum.c}` orchestration,
//! backed by `sift-maint::orch` and `sift-maint::step_acct`.

use core::cell::RefCell;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_maint::orch::{
    MakeRoomAction, SIFT_DIR_POLICY_MAX, SIFT_STEP_DONE, SIFT_STEP_IDLE, eval_make_room_step,
    self_promote_threshold, should_self_promote,
};

use crate::ffi_guard;
use crate::guard::{host_try, opt_slice};
use crate::r3_f1_ct_ffi::{CSiftExtent, CSiftSegEntry, pg_alloc};

const MAX_MOPS_KINDS: usize = 4;
pub(crate) const SIFT_JOB_PROMOTE: c_int = 1;
pub(crate) const SIFT_JOB_MERGE: c_int = 2;
const SIFT_JOB_REWRITE: c_int = 3;
use crate::abi::consts::SIFT_GOAL_ANY;
const SIFT_GOAL_BACKGROUND: c_int = 1;
const SIFT_GOAL_REWRITE: c_int = 3;

static MAINT_WRITTEN: AtomicU64 = AtomicU64::new(0);

struct MopsRegistry {
    kinds: [*const c_void; MAX_MOPS_KINDS],
    n: usize,
}

thread_local! {
static MOPS_REG: RefCell<MopsRegistry> = const {
    RefCell::new(MopsRegistry {
        kinds: [ptr::null(); MAX_MOPS_KINDS],
        n: 0,
    })
};
}

/// C-ABI `SiftMaintInputs` matching `core/maint/dir_maint.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftMaintInputs {
    pub gens: *mut u64,
    pub release: *mut CSiftExtent,
    pub nrelease: c_int,
    pub _pad: c_int,
    pub bytes: u64,
}

pub(crate) use crate::maint_pg_ffi::core_ops::{
    host_async_request_try as sift_maint_host_async_request_try,
    host_bulk_load_pending as sift_maint_host_bulk_load_pending,
    host_bulk_load_publish as sift_maint_host_bulk_load_publish,
    host_check_interrupts_try as sift_maint_host_check_interrupts_try,
    host_cut_free_end_try as sift_maint_host_cut_free_end_try,
    host_dir_snap_info_try as sift_maint_host_dir_snap_info_try,
    host_errctx_pop as sift_maint_host_errctx_pop, host_errctx_push as sift_maint_host_errctx_push,
    host_imm_extents_try as sift_maint_host_imm_extents_try,
    host_lock_try as sift_maint_host_lock_try,
    host_log_rewrite_try as sift_maint_host_log_rewrite_try,
    host_log_stall_try as sift_maint_host_log_stall_try,
    host_merge_next_try as sift_maint_host_merge_next_try,
    host_mops_is_index_try as sift_maint_host_mops_is_index_try,
    host_note_wait_done as sift_maint_host_note_wait_done, host_now_us as sift_maint_host_now_us,
    host_page_unlock as sift_maint_host_page_unlock,
    host_progress_begin_try as sift_maint_host_progress_begin_try,
    host_progress_end as sift_maint_host_progress_end,
    host_promote_next_try as sift_maint_host_promote_next_try,
    host_rewrite_due_try as sift_maint_host_rewrite_due_try,
    host_schedule_f1_retry_try as sift_maint_host_schedule_f1_retry_try,
    host_seal_try as sift_maint_host_seal_try,
    host_step_lock_mode as sift_maint_host_step_lock_mode,
    host_wait_claim_try as sift_maint_host_wait_claim_try,
    host_worker_ok_try as sift_maint_host_worker_ok_try,
};
pub(crate) use crate::maint_pg_ffi::vacuum::{
    host_claim_wait_try as sift_maint_host_claim_wait_try,
    host_vac_budget_try as sift_maint_host_vac_budget_try,
    host_vac_ops_flags as sift_maint_host_vac_ops_flags,
    host_vac_say_deferred_try as sift_maint_host_vac_say_deferred_try,
};

/// Direct C export: `maint_written_bytes`.
pub extern "C" fn maint_written_bytes() -> u64 {
    MAINT_WRITTEN.load(Ordering::Relaxed)
}

/// Adds written bytes to the backend maintenance counter.
pub(crate) fn sift_rs_maint_add_written(bytes: u64) {
    MAINT_WRITTEN.fetch_add(bytes, Ordering::Relaxed);
}

/// Direct C export: `sift_mops_register`.
///
/// # Safety
/// `ops` must be a static `SiftMaintOps` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mops_register(ops: *const c_void) {
    MOPS_REG.with(|r| {
        let mut reg = r.borrow_mut();
        if reg.n < MAX_MOPS_KINDS {
            let idx = reg.n;
            reg.kinds[idx] = ops;
            reg.n += 1;
        }
    });
}

/// FFI entrypoint for `sift_mops_of`.
///
/// # Safety
/// `index`, `out`, `err` must be valid.
pub unsafe extern "C" fn sift_rs_mops_of(
    index: *mut c_void,
    out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let (kinds, n) = MOPS_REG.with(|r| {
            let reg = r.borrow();
            (reg.kinds, reg.n)
        });
        let mut found: *const c_void = ptr::null();
        for ops in kinds.iter().take(n) {
            let mut hit = false;
            host_try(|eb| {
                // SAFETY: invokes `ops->is_index(index)`.
                unsafe { sift_maint_host_mops_is_index_try(*ops, index, &mut hit, eb) }
            })?;
            if hit {
                found = *ops;
                break;
            }
        }
        // SAFETY: `out` is writable.
        if let Some(o) = unsafe { out.as_mut() } {
            *o = found;
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_maint_inputs`.
///
/// # Safety
/// `index`, `segs`, `out`, `err` must be valid.
pub unsafe extern "C" fn sift_rs_maint_inputs(
    index: *mut c_void,
    segs: *const CSiftSegEntry,
    n: c_int,
    out: *mut CSiftMaintInputs,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let n_u = n.max(0) as usize;
        // SAFETY: `segs` holds `n_u` entries.
        let sl = unsafe { opt_slice(segs, n_u) };
        // SAFETY: allocates `gens` in `CurrentMemoryContext`.
        let gens_ptr = unsafe { pg_alloc(ptr::null_mut(), n_u.max(1) * size_of::<u64>(), false)? }
            .cast::<u64>();
        let mut release_vec: Vec<CSiftExtent> = Vec::new();
        let mut total_bytes = 0u64;
        for (i, seg) in sl.iter().enumerate() {
            let mut ext_p: *const CSiftExtent = ptr::null();
            let mut k: c_int = 0;
            host_try(|eb| {
                // SAFETY: reads immutable segment extents.
                unsafe { sift_maint_host_imm_extents_try(index, seg, &mut ext_p, &mut k, eb) }
            })?;
            // SAFETY: `ext_p` holds `k` extents.
            let exts = unsafe { opt_slice(ext_p, k.max(0) as usize) };
            release_vec.extend_from_slice(exts);
            // SAFETY: `i < n_u`.
            unsafe { *gens_ptr.add(i) = seg.generation };
            total_bytes = total_bytes.saturating_add(seg.bytes);
        }
        // SAFETY: allocates `release` array in `CurrentMemoryContext`.
        let rel_ptr = unsafe {
            pg_alloc(
                ptr::null_mut(),
                release_vec.len().max(1) * size_of::<CSiftExtent>(),
                false,
            )?
        }
        .cast::<CSiftExtent>();
        if !release_vec.is_empty() {
            // SAFETY: `rel_ptr` has capacity for `release_vec.len()` extents.
            unsafe { ptr::copy_nonoverlapping(release_vec.as_ptr(), rel_ptr, release_vec.len()) };
        }
        // SAFETY: `out` is writable.
        if let Some(o) = unsafe { out.as_mut() } {
            *o = CSiftMaintInputs {
                gens: gens_ptr,
                release: rel_ptr,
                nrelease: release_vec.len() as c_int,
                _pad: 0,
                bytes: total_bytes,
            };
        }
        Ok(())
    })
}

unsafe fn promote_sealed_inner(
    ops: *const c_void,
    index: *mut c_void,
    propagate: bool,
    limit: c_int,
) -> Result<c_int, SiftError> {
    let mut n = 0;
    while n < limit {
        let mut busy = 0u64;
        let mut res = SIFT_STEP_IDLE;
        host_try(|eb| {
            // SAFETY: invokes `ops->promote_next`.
            unsafe {
                sift_maint_host_promote_next_try(ops, index, propagate, &mut busy, &mut res, eb)
            }
        })?;
        if res != SIFT_STEP_DONE {
            break;
        }
        n += 1;
        host_try(|eb| {
            // SAFETY: checks interrupts.
            unsafe { sift_maint_host_check_interrupts_try(eb) }
        })?;
    }
    Ok(n)
}

/// Directory snapshot summary fetched from the host.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct DirSnapInfo {
    pub nsegs: c_int,
    pub nsealed: c_int,
    pub room: c_int,
    pub flags: u32,
    pub in_bo: bool,
    pub in_p0: bool,
    pub retry_at: i64,
}

/// Reads F1 directory snapshot summary fields under `SIFT_HOST_TRY`.
pub(crate) unsafe fn read_dir_snap_info(index: *mut c_void) -> Result<DirSnapInfo, SiftError> {
    let mut s = DirSnapInfo::default();
    host_try(|eb| {
        // SAFETY: reads directory snapshot summary from host.
        unsafe { sift_maint_host_dir_snap_info_try(index, &mut s, eb) }
    })?;
    Ok(s)
}

unsafe fn with_step_lock_progress<R>(
    ops: *const c_void,
    index: *mut c_void,
    wait: bool,
    errctx_buf: *mut c_void,
    job: c_int,
    phase: *const c_char,
    f: impl FnOnce() -> Result<R, SiftError>,
) -> Result<Option<R>, SiftError> {
    // SAFETY: reads `ops->step_lock`.
    let mode = unsafe { sift_maint_host_step_lock_mode(ops) };
    let mut got = false;
    host_try(|eb| {
        // SAFETY: acquires maintenance lock.
        unsafe { sift_maint_host_lock_try(index, wait, mode, &mut got, eb) }
    })?;
    if !got {
        return Ok(None);
    }
    // SAFETY: pushes errctx.
    unsafe { sift_maint_host_errctx_push(errctx_buf, index) };
    let mut began = false;
    let res = (|| -> Result<R, SiftError> {
        host_try(|eb| {
            // SAFETY: starts progress reporting for `job` / `phase`.
            unsafe { sift_maint_host_progress_begin_try(index, job, phase, &mut began, eb) }
        })?;
        f()
    })();
    // SAFETY: always releases progress, errctx, and lock.
    unsafe {
        sift_maint_host_progress_end(began);
        sift_maint_host_errctx_pop(errctx_buf);
        sift_maint_host_page_unlock(index, mode);
    }
    res.map(Some)
}

unsafe fn make_room_locked_inner(
    ops: *const c_void,
    index: *mut c_void,
) -> Result<bool, SiftError> {
    loop {
        // SAFETY: reads directory snapshot summary.
        let snap = unsafe { read_dir_snap_info(index)? };
        if snap.nsegs < snap.room {
            return Ok(true);
        }
        let mut busy = 0u64;
        let mut r = SIFT_STEP_IDLE;
        host_try(|eb| {
            // SAFETY: attempts promotion first.
            unsafe { sift_maint_host_promote_next_try(ops, index, false, &mut busy, &mut r, eb) }
        })?;
        if r == SIFT_STEP_IDLE {
            host_try(|eb| {
                // SAFETY: falls back to merge step.
                unsafe {
                    sift_maint_host_merge_next_try(
                        ops,
                        index,
                        false,
                        SIFT_GOAL_ANY,
                        false,
                        &mut busy,
                        &mut r,
                        eb,
                    )
                }
            })?;
        }
        match eval_make_room_step(r, busy) {
            MakeRoomAction::WaitClaim(sgen) => {
                host_try(|eb| {
                    // SAFETY: waits for concurrent claim holder.
                    unsafe { sift_maint_host_wait_claim_try(index, sgen, eb) }
                })?;
            }
            MakeRoomAction::Continue => {
                host_try(|eb| {
                    // SAFETY: checks interrupts.
                    unsafe { sift_maint_host_check_interrupts_try(eb) }
                })?;
            }
            MakeRoomAction::Stop => return Ok(false),
        }
    }
}

/// FFI entrypoint for `promote_locked`.
///
/// # Safety
/// `ops`, `index`, `out`, `err` must be valid.
pub unsafe extern "C" fn sift_rs_mops_promote_locked(
    ops: *const c_void,
    index: *mut c_void,
    seal_active: bool,
    propagate: bool,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if seal_active {
            // SAFETY: frees directory entries before sealing active write buffer.
            let _ = unsafe { make_room_locked_inner(ops, index)? };
            let mut sgen = 0u64;
            host_try(|eb| {
                // SAFETY: invokes `ops->seal(index, true)`.
                unsafe { sift_maint_host_seal_try(ops, index, true, &mut sgen, eb) }
            })?;
        }
        // SAFETY: promotes all sealed write buffers.
        let n = unsafe { promote_sealed_inner(ops, index, propagate, i32::MAX)? };
        // SAFETY: `out` is writable.
        if let Some(o) = unsafe { out.as_mut() } {
            *o = n;
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_mops_promote`.
///
/// # Safety
/// `ops`, `index`, `errctx_buf`, `out`, `err` must be valid.
pub unsafe extern "C" fn sift_rs_mops_promote(
    ops: *const c_void,
    index: *mut c_void,
    wait: bool,
    limit: c_int,
    errctx_buf: *mut c_void,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: acquires maintenance lock and runs bounded promotion under progress.
        let n = unsafe {
            with_step_lock_progress(
                ops,
                index,
                wait,
                errctx_buf,
                SIFT_JOB_PROMOTE,
                c"promote".as_ptr(),
                || promote_sealed_inner(ops, index, false, limit),
            )?
        }
        .unwrap_or(0);
        // SAFETY: `out` is writable.
        if let Some(o) = unsafe { out.as_mut() } {
            *o = n;
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_mops_make_room`.
///
/// # Safety
/// `ops`, `index`, `errctx_buf`, `out`, `err` must be valid.
pub unsafe extern "C" fn sift_rs_mops_make_room(
    ops: *const c_void,
    index: *mut c_void,
    errctx_buf: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: publishes pending bulk load for index heap.
        unsafe { sift_maint_host_bulk_load_publish(index) };
        // SAFETY: reads directory snapshot summary.
        let snap = unsafe { read_dir_snap_info(index)? };
        let mut made = false;
        if !snap.in_bo {
            // SAFETY: reads timestamp and step lock mode.
            let start = unsafe { sift_maint_host_now_us() };
            // SAFETY: reads `ops->step_lock`.
            let mode = unsafe { sift_maint_host_step_lock_mode(ops) };
            let mut got = false;
            host_try(|eb| {
                // SAFETY: acquires maintenance lock waiting.
                unsafe { sift_maint_host_lock_try(index, true, mode, &mut got, eb) }
            })?;
            // SAFETY: records wait time and pushes errctx.
            unsafe {
                sift_maint_host_note_wait_done(start);
                sift_maint_host_errctx_push(errctx_buf, index);
            }
            // SAFETY: promotes and merges until room is available.
            let res = unsafe { make_room_locked_inner(ops, index) };
            // SAFETY: pops errctx and unlocks.
            unsafe {
                sift_maint_host_errctx_pop(errctx_buf);
                sift_maint_host_page_unlock(index, mode);
            }
            made = res?;
            host_try(|eb| {
                // SAFETY: logs stall duration.
                unsafe { sift_maint_host_log_stall_try(index, start, eb) }
            })?;
        }
        // SAFETY: `out` is writable.
        if let Some(o) = unsafe { out.as_mut() } {
            *o = made;
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_mops_merge_step`.
///
/// # Safety
/// `ops`, `index`, `errctx_buf`, `out`, `err` must be valid.
pub unsafe extern "C" fn sift_rs_mops_merge_step(
    ops: *const c_void,
    index: *mut c_void,
    wait: bool,
    errctx_buf: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: acquires maintenance lock and runs one background merge step.
        let r = unsafe {
            with_step_lock_progress(
                ops,
                index,
                wait,
                errctx_buf,
                SIFT_JOB_MERGE,
                c"merge".as_ptr(),
                || {
                    let mut busy = 0u64;
                    let mut step = SIFT_STEP_IDLE;
                    host_try(|eb| {
                        // SAFETY: runs one background merge step.
                        sift_maint_host_merge_next_try(
                            ops,
                            index,
                            false,
                            SIFT_GOAL_BACKGROUND,
                            false,
                            &mut busy,
                            &mut step,
                            eb,
                        )
                    })?;
                    Ok(step)
                },
            )?
        };
        // SAFETY: `out` is writable.
        if let Some(o) = unsafe { out.as_mut() } {
            *o = r == Some(SIFT_STEP_DONE);
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_mops_after_seal` and `sift_mops_self_promote`.
///
/// # Safety
/// `ops`, `index`, `errctx_buf`, `err` must be valid.
pub unsafe extern "C" fn sift_rs_mops_after_seal(
    ops: *const c_void,
    index: *mut c_void,
    do_seal: bool,
    allow_self_promote: bool,
    errctx_buf: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let threshold = self_promote_threshold(allow_self_promote);
        if do_seal {
            // SAFETY: reads directory snapshot summary.
            let snap = unsafe { read_dir_snap_info(index)? };
            if snap.nsegs >= snap.room {
                let mut made = false;
                host_try(|eb| {
                    // SAFETY: makes room in directory.
                    unsafe { sift_rs_mops_make_room(ops, index, errctx_buf, &mut made, eb) }
                })?;
            }
            let mut sgen = 0u64;
            host_try(|eb| {
                // SAFETY: seals active write buffer.
                unsafe { sift_maint_host_seal_try(ops, index, false, &mut sgen, eb) }
            })?;
            if sgen == 0 {
                return Ok(());
            }
            host_try(|eb| {
                // SAFETY: requests async worker when enabled.
                unsafe { sift_maint_host_async_request_try(ops, index, eb) }
            })?;
        }
        // SAFETY: reads directory snapshot summary for self-promote check.
        let snap2 = unsafe { read_dir_snap_info(index)? };
        // SAFETY: checks if bulk load is pending.
        let bulk_pend = unsafe { sift_maint_host_bulk_load_pending(index) };
        if should_self_promote(snap2.nsealed, threshold, snap2.in_bo, bulk_pend) {
            let mut promoted = 0;
            host_try(|eb| {
                // SAFETY: self-promotes one sealed segment.
                unsafe {
                    sift_rs_mops_promote(
                        ops,
                        index,
                        false,
                        sift_maint::orch::SELF_PROMOTE_BUDGET,
                        errctx_buf,
                        &mut promoted,
                        eb,
                    )
                }
            })?;
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_mops_rewrite_ex`.
///
/// # Safety
/// `ops`, `index`, `errctx_buf`, `out`, `err` must be valid; `promoted_out` may be null.
pub unsafe extern "C" fn sift_rs_mops_rewrite_ex(
    ops: *const c_void,
    index: *mut c_void,
    errctx_buf: *mut c_void,
    promoted_out: *mut c_int,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: reads timestamp and step lock mode.
        let start = unsafe { sift_maint_host_now_us() };
        // SAFETY: reads `ops->step_lock`.
        let mode = unsafe { sift_maint_host_step_lock_mode(ops) };
        let mut got = false;
        host_try(|eb| {
            // SAFETY: tries non-blocking maintenance lock.
            unsafe { sift_maint_host_lock_try(index, false, mode, &mut got, eb) }
        })?;
        if !got {
            // SAFETY: `out` is writable.
            if let Some(o) = unsafe { out.as_mut() } {
                *o = -1;
            }
            return Ok(());
        }
        // SAFETY: pushes errctx.
        unsafe { sift_maint_host_errctx_push(errctx_buf, index) };
        let mut why: *const c_char = ptr::null();
        let mut all = true;
        let due_res = host_try(|eb| {
            // SAFETY: checks `ops->rewrite_due` and `ops->rewrite_all`.
            unsafe { sift_maint_host_rewrite_due_try(ops, index, &mut why, &mut all, eb) }
        });
        if due_res.is_err() || why.is_null() {
            // SAFETY: pops errctx and unlocks.
            unsafe {
                sift_maint_host_errctx_pop(errctx_buf);
                sift_maint_host_page_unlock(index, mode);
            }
            due_res?;
            // SAFETY: `out` is writable.
            if let Some(o) = unsafe { out.as_mut() } {
                *o = -1;
            }
            return Ok(());
        }
        let mut began = false;
        let mut locked = true;
        let mut n = 0i32;
        let run_res = (|| -> Result<(), SiftError> {
            host_try(|eb| {
                // SAFETY: begins rewrite progress in promote phase.
                unsafe {
                    sift_maint_host_progress_begin_try(
                        index,
                        SIFT_JOB_REWRITE,
                        c"promote".as_ptr(),
                        &mut began,
                        eb,
                    )
                }
            })?;
            let mut sealed = 0;
            host_try(|eb| {
                // SAFETY: seals active buffer and promotes all sealed segments.
                unsafe { sift_rs_mops_promote_locked(ops, index, true, true, &mut sealed, eb) }
            })?;
            // SAFETY: writes `promoted_out` if non-null.
            if let Some(po) = unsafe { promoted_out.as_mut() } {
                *po = sealed;
            }
            host_try(|eb| {
                // SAFETY: updates progress phase to merge.
                unsafe {
                    let mut dummy = false;
                    sift_maint_host_progress_begin_try(index, -1, c"merge".as_ptr(), &mut dummy, eb)
                }
            })?;
            loop {
                let mut busy = 0u64;
                let mut r = SIFT_STEP_IDLE;
                let goal = if all {
                    SIFT_GOAL_REWRITE
                } else {
                    SIFT_GOAL_ANY
                };
                let step_res = host_try(|eb| {
                    // SAFETY: runs one rewrite merge step.
                    unsafe {
                        sift_maint_host_merge_next_try(
                            ops, index, false, goal, true, &mut busy, &mut r, eb,
                        )
                    }
                });
                // SAFETY: releases errctx and lock between steps.
                unsafe {
                    sift_maint_host_errctx_pop(errctx_buf);
                    sift_maint_host_page_unlock(index, mode);
                }
                locked = false;
                step_res?;
                if r != SIFT_STEP_DONE {
                    break;
                }
                n += 1;
                host_try(|eb| {
                    // SAFETY: checks interrupts.
                    unsafe { sift_maint_host_check_interrupts_try(eb) }
                })?;
                if n >= SIFT_DIR_POLICY_MAX {
                    break;
                }
                let mut g2 = false;
                host_try(|eb| {
                    // SAFETY: re-acquires maintenance lock.
                    unsafe { sift_maint_host_lock_try(index, true, mode, &mut g2, eb) }
                })?;
                // SAFETY: re-pushes errctx.
                unsafe { sift_maint_host_errctx_push(errctx_buf, index) };
                locked = true;
            }
            if n > 0 {
                host_try(|eb| {
                    // SAFETY: updates progress phase to space.
                    unsafe {
                        let mut dummy = false;
                        sift_maint_host_progress_begin_try(
                            index,
                            -1,
                            c"space".as_ptr(),
                            &mut dummy,
                            eb,
                        )
                    }
                })?;
                host_try(|eb| {
                    // SAFETY: cuts free end after rewrite.
                    unsafe { sift_maint_host_cut_free_end_try(ops, index, true, eb) }
                })?;
            }
            Ok(())
        })();
        if locked {
            // SAFETY: cleans up lock/errctx on error exit.
            unsafe {
                sift_maint_host_errctx_pop(errctx_buf);
                sift_maint_host_page_unlock(index, mode);
            }
        }
        // SAFETY: ends progress reporting.
        unsafe { sift_maint_host_progress_end(began) };
        run_res?;
        host_try(|eb| {
            // SAFETY: logs maintenance rewrite completion.
            unsafe { sift_maint_host_log_rewrite_try(index, all, why, start, eb) }
        })?;
        // SAFETY: `out` is writable.
        if let Some(o) = unsafe { out.as_mut() } {
            *o = n;
        }
        Ok(())
    })
}
