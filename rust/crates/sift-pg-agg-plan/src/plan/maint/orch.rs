//! Live C-ABI cutover for `src/core/maint/{maint.c, sched_pg.c, vacuum.c}` orchestration,
//! backed by `sift-maint::orch` and `sift-maint::step_acct`.

use core::cell::RefCell;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};
use sift_pg_base::host_result;

use sift_host::SiftError;
use sift_maint::orch::{
    MakeRoomAction, SIFT_DIR_POLICY_MAX, SIFT_STEP_DONE, SIFT_STEP_IDLE, eval_make_room_step,
    self_promote_threshold, should_self_promote,
};

use crate::guard::opt_slice;
use crate::hooks::pg_alloc_u8 as pg_alloc;
use sift_abi::ffi::CSiftExtent;
use sift_pg_base::abi::engine::CSiftSegEntry;

const MAX_MOPS_KINDS: usize = 4;
use crate::abi::consts::SIFT_GOAL_ANY;
use sift_abi::engine::GOAL_REWRITE as SIFT_GOAL_REWRITE;
pub use sift_abi::engine::JOB_MERGE as SIFT_JOB_MERGE;
use sift_abi::engine::JOB_REWRITE as SIFT_JOB_REWRITE;
use sift_abi::engine::SIFT_GOAL_BACKGROUND;
pub use sift_pg_bm25::pg_b::maint::SIFT_JOB_PROMOTE;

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

pub use sift_pg_base::abi::engine::CSiftMaintInputs;

pub use crate::hooks::{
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
pub use crate::hooks::{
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
pub fn sift_rs_maint_add_written(bytes: u64) {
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

/// # Safety
/// `index`, `out` must be valid.
pub unsafe fn sift_rs_mops_of(
    index: *mut sift_abi::HostRel,
    out: *mut *const c_void,
) -> Result<(), SiftError> {
    let (kinds, n) = MOPS_REG.with(|r| {
        let reg = r.borrow();
        (reg.kinds, reg.n)
    });
    let mut found: *const c_void = ptr::null();
    for ops in kinds.iter().take(n) {
        let hit = sift_pg_base::guard::host_out(false, |output, eb| {
            // SAFETY: invokes `ops->is_index(index)`.
            unsafe { sift_maint_host_mops_is_index_try(*ops, index, output, eb) }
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
}

/// # Safety
/// `index`, `segs`, `out` must be valid.
pub unsafe fn sift_rs_maint_inputs(
    index: *mut sift_abi::HostRel,
    segs: *const CSiftSegEntry,
    n: c_int,
    out: *mut CSiftMaintInputs,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let n_u = n.max(0) as usize;
        let sl = opt_slice(segs, n_u);
        let gens_ptr =
            pg_alloc(ptr::null_mut(), n_u.max(1) * size_of::<u64>(), false)?.cast::<u64>();
        let mut release_vec: Vec<CSiftExtent> = Vec::new();
        let mut total_bytes = 0u64;
        for (i, seg) in sl.iter().enumerate() {
            let mut ext_p = ptr::null();
            let k: c_int = sift_pg_base::guard::host_out(0, |output, eb| {
                sift_maint_host_imm_extents_try(index, seg, &mut ext_p, output, eb)
            })?;
            let exts = opt_slice(ext_p, k.max(0) as usize);
            release_vec.extend_from_slice(exts);
            *gens_ptr.add(i) = seg.generation;
            total_bytes = total_bytes.saturating_add(seg.bytes);
        }
        let rel_ptr = pg_alloc(
            ptr::null_mut(),
            release_vec.len().max(1) * size_of::<CSiftExtent>(),
            false,
        )?
        .cast::<CSiftExtent>();
        sift_pg_base::guard::write_slice(rel_ptr, release_vec.as_ref());
        if let Some(o) = out.as_mut() {
            *o = CSiftMaintInputs {
                gens: gens_ptr,
                release: rel_ptr,
                nrelease: release_vec.len() as c_int,
                _pad: 0,
                bytes: total_bytes,
            };
        }
        Ok(())
    }
}

unsafe fn promote_sealed_inner(
    ops: *const sift_abi::HostMaintOps,
    index: *mut sift_abi::HostRel,
    propagate: bool,
    limit: c_int,
) -> Result<c_int, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut n = 0;
        while n < limit {
            let mut busy = 0u64;
            let res = sift_pg_base::guard::host_out(SIFT_STEP_IDLE, |output, eb| {
                sift_maint_host_promote_next_try(ops, index, propagate, &mut busy, output, eb)
            })?;
            if res != SIFT_STEP_DONE {
                break;
            }
            n += 1;
            host_result!(sift_maint_host_check_interrupts_try())?;
        }
        Ok(n)
    }
}

/// Directory snapshot summary fetched from the host.
#[derive(Copy, Clone, Debug, Default)]
pub struct DirSnapInfo {
    pub nsegs: c_int,
    pub nsealed: c_int,
    pub room: c_int,
    pub flags: u32,
    pub in_bo: bool,
    pub in_p0: bool,
    pub retry_at: i64,
}

/// Reads F1 directory snapshot summary fields under `SIFT_HOST_TRY`.
pub unsafe fn read_dir_snap_info(index: *mut sift_abi::HostRel) -> Result<DirSnapInfo, SiftError> {
    sift_pg_base::guard::host_out(DirSnapInfo::default(), |output, eb| {
        // SAFETY: reads directory snapshot summary from host.
        unsafe { sift_maint_host_dir_snap_info_try(index, output, eb) }
    })
}

unsafe fn with_step_lock_progress<R>(
    ops: *const sift_abi::HostMaintOps,
    index: *mut sift_abi::HostRel,
    wait: bool,
    errctx_buf: *mut c_void,
    job: c_int,
    phase: *const c_char,
    f: impl FnOnce() -> Result<R, SiftError>,
) -> Result<Option<R>, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mode = sift_maint_host_step_lock_mode(ops);
        let got = sift_pg_base::guard::host_out(false, |output, eb| {
            sift_maint_host_lock_try(index, wait, mode, output, eb)
        })?;
        if !got {
            return Ok(None);
        }
        sift_maint_host_errctx_push(errctx_buf, index);
        let mut began = false;
        let res = (|| -> Result<R, SiftError> {
            sift_pg_base::host_result!(sift_maint_host_progress_begin_try(
                index, job, phase, &mut began
            ))?;
            f()
        })();

        sift_maint_host_progress_end(began);
        sift_maint_host_errctx_pop(errctx_buf);
        sift_maint_host_page_unlock(index, mode);

        res.map(Some)
    }
}

unsafe fn make_room_locked_inner(
    ops: *const sift_abi::HostMaintOps,
    index: *mut sift_abi::HostRel,
) -> Result<bool, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        loop {
            let snap = read_dir_snap_info(index)?;
            if snap.nsegs < snap.room {
                return Ok(true);
            }
            let mut busy = 0u64;
            let mut r = sift_pg_base::guard::host_out(SIFT_STEP_IDLE, |output, eb| {
                sift_maint_host_promote_next_try(ops, index, false, &mut busy, output, eb)
            })?;
            if r == SIFT_STEP_IDLE {
                host_result!(sift_maint_host_merge_next_try(
                    ops,
                    index,
                    false,
                    SIFT_GOAL_ANY,
                    false,
                    &mut busy,
                    &mut r
                ))?;
            }
            match eval_make_room_step(r, busy) {
                MakeRoomAction::WaitClaim(sgen) => {
                    host_result!(sift_maint_host_wait_claim_try(index, sgen))?;
                }
                MakeRoomAction::Continue => {
                    host_result!(sift_maint_host_check_interrupts_try())?;
                }
                MakeRoomAction::Stop => return Ok(false),
            }
        }
    }
}

/// # Safety
/// `ops`, `index`, `out` must be valid.
pub unsafe fn sift_rs_mops_promote_locked(
    ops: *const sift_abi::HostMaintOps,
    index: *mut sift_abi::HostRel,
    seal_active: bool,
    propagate: bool,
    out: *mut c_int,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if seal_active {
            let _ = make_room_locked_inner(ops, index)?;
            let _sgen = sift_pg_base::guard::host_out(0u64, |output, eb| {
                sift_maint_host_seal_try(ops, index, true, output, eb)
            })?;
        }
        let n = promote_sealed_inner(ops, index, propagate, i32::MAX)?;
        if let Some(o) = out.as_mut() {
            *o = n;
        }
        Ok(())
    }
}

/// # Safety
/// `ops`, `index`, `errctx_buf`, `out` must be valid.
pub unsafe fn sift_rs_mops_promote(
    ops: *const sift_abi::HostMaintOps,
    index: *mut sift_abi::HostRel,
    wait: bool,
    limit: c_int,
    errctx_buf: *mut c_void,
    out: *mut c_int,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let n = with_step_lock_progress(
            ops,
            index,
            wait,
            errctx_buf,
            SIFT_JOB_PROMOTE,
            c"promote".as_ptr(),
            || promote_sealed_inner(ops, index, false, limit),
        )?
        .unwrap_or(0);
        if let Some(o) = out.as_mut() {
            *o = n;
        }
        Ok(())
    }
}

/// # Safety
/// `ops`, `index`, `errctx_buf`, `out` must be valid.
pub unsafe fn sift_rs_mops_make_room(
    ops: *const sift_abi::HostMaintOps,
    index: *mut sift_abi::HostRel,
    errctx_buf: *mut c_void,
    out: *mut bool,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        sift_maint_host_bulk_load_publish(index);
        let snap = read_dir_snap_info(index)?;
        let mut made = false;
        if !snap.in_bo {
            let start = sift_maint_host_now_us();
            let mode = sift_maint_host_step_lock_mode(ops);
            let _got = sift_pg_base::guard::host_out(false, |output, eb| {
                sift_maint_host_lock_try(index, true, mode, output, eb)
            })?;

            sift_maint_host_note_wait_done(start);
            sift_maint_host_errctx_push(errctx_buf, index);

            let res = make_room_locked_inner(ops, index);

            sift_maint_host_errctx_pop(errctx_buf);
            sift_maint_host_page_unlock(index, mode);

            made = res?;
            host_result!(sift_maint_host_log_stall_try(index, start))?;
        }
        if let Some(o) = out.as_mut() {
            *o = made;
        }
        Ok(())
    }
}

/// # Safety
/// `ops`, `index`, `errctx_buf`, `out` must be valid.
pub unsafe fn sift_rs_mops_merge_step(
    ops: *const sift_abi::HostMaintOps,
    index: *mut sift_abi::HostRel,
    wait: bool,
    errctx_buf: *mut c_void,
    out: *mut bool,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let r = with_step_lock_progress(
            ops,
            index,
            wait,
            errctx_buf,
            SIFT_JOB_MERGE,
            c"merge".as_ptr(),
            || {
                let (_busy, step) =
                    sift_pg_base::guard::host_out((0u64, SIFT_STEP_IDLE), |(busy, step), eb| {
                        sift_maint_host_merge_next_try(
                            ops,
                            index,
                            false,
                            SIFT_GOAL_BACKGROUND,
                            false,
                            busy,
                            step,
                            eb,
                        )
                    })?;
                Ok(step)
            },
        )?;
        if let Some(o) = out.as_mut() {
            *o = r == Some(SIFT_STEP_DONE);
        }
        Ok(())
    }
}

/// # Safety
/// `ops`, `index`, `errctx_buf` must be valid.
pub unsafe fn sift_rs_mops_after_seal(
    ops: *const sift_abi::HostMaintOps,
    index: *mut sift_abi::HostRel,
    do_seal: bool,
    allow_self_promote: bool,
    errctx_buf: *mut c_void,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let threshold = self_promote_threshold(allow_self_promote);
        if do_seal {
            let snap = read_dir_snap_info(index)?;
            if snap.nsegs >= snap.room {
                let mut made = false;
                sift_rs_mops_make_room(ops, index, errctx_buf, &mut made)?;
            }
            let sgen = sift_pg_base::guard::host_out(0u64, |output, eb| {
                sift_maint_host_seal_try(ops, index, false, output, eb)
            })?;
            if sgen == 0 {
                return Ok(());
            }
            host_result!(sift_maint_host_async_request_try(ops, index))?;
        }
        let snap2 = read_dir_snap_info(index)?;
        let bulk_pend = sift_maint_host_bulk_load_pending(index);
        if should_self_promote(snap2.nsealed, threshold, snap2.in_bo, bulk_pend) {
            let mut promoted = 0;
            {
                sift_rs_mops_promote(
                    ops,
                    index,
                    false,
                    sift_maint::orch::SELF_PROMOTE_BUDGET,
                    errctx_buf,
                    &mut promoted,
                )
            }?;
        }
        Ok(())
    }
}

/// # Safety
/// `ops`, `index`, `errctx_buf`, `out` must be valid; `promoted_out` may be null.
pub unsafe fn sift_rs_mops_rewrite_ex(
    ops: *const sift_abi::HostMaintOps,
    index: *mut sift_abi::HostRel,
    errctx_buf: *mut c_void,
    promoted_out: *mut c_int,
    out: *mut c_int,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let start = sift_maint_host_now_us();
        let mode = sift_maint_host_step_lock_mode(ops);
        let got = sift_pg_base::guard::host_out(false, |output, eb| {
            sift_maint_host_lock_try(index, false, mode, output, eb)
        })?;
        if !got {
            if let Some(o) = out.as_mut() {
                *o = -1;
            }
            return Ok(());
        }
        sift_maint_host_errctx_push(errctx_buf, index);
        let mut why = ptr::null();
        let mut all = true;
        let due_res = sift_pg_base::host_result!(sift_maint_host_rewrite_due_try(
            ops, index, &mut why, &mut all
        ));
        if due_res.is_err() || why.is_null() {
            sift_maint_host_errctx_pop(errctx_buf);
            sift_maint_host_page_unlock(index, mode);

            due_res?;
            if let Some(o) = out.as_mut() {
                *o = -1;
            }
            return Ok(());
        }
        let mut began = false;
        let mut locked = true;
        let mut n = 0i32;
        let run_res = (|| -> Result<(), SiftError> {
            host_result!(sift_maint_host_progress_begin_try(
                index,
                SIFT_JOB_REWRITE,
                c"promote".as_ptr(),
                &mut began
            ))?;
            let mut sealed = 0;
            sift_rs_mops_promote_locked(ops, index, true, true, &mut sealed)?;
            if let Some(po) = promoted_out.as_mut() {
                *po = sealed;
            }
            let mut dummy = false;

            host_result!(sift_maint_host_progress_begin_try(
                index,
                -1,
                c"merge".as_ptr(),
                &mut dummy
            ))?;
            loop {
                let mut busy = 0u64;
                let mut r = SIFT_STEP_IDLE;
                let goal = if all {
                    SIFT_GOAL_REWRITE
                } else {
                    SIFT_GOAL_ANY
                };
                let step_res = sift_pg_base::host_result!(sift_maint_host_merge_next_try(
                    ops, index, false, goal, true, &mut busy, &mut r
                ));

                sift_maint_host_errctx_pop(errctx_buf);
                sift_maint_host_page_unlock(index, mode);

                locked = false;
                step_res?;
                if r != SIFT_STEP_DONE {
                    break;
                }
                n += 1;
                host_result!(sift_maint_host_check_interrupts_try())?;
                if n >= SIFT_DIR_POLICY_MAX {
                    break;
                }
                let _g2 = sift_pg_base::guard::host_out(false, |output, eb| {
                    sift_maint_host_lock_try(index, true, mode, output, eb)
                })?;
                sift_maint_host_errctx_push(errctx_buf, index);
                locked = true;
            }
            if n > 0 {
                let mut dummy = false;

                host_result!(sift_maint_host_progress_begin_try(
                    index,
                    -1,
                    c"space".as_ptr(),
                    &mut dummy
                ))?;
                host_result!(sift_maint_host_cut_free_end_try(ops, index, true))?;
            }
            Ok(())
        })();
        if locked {
            sift_maint_host_errctx_pop(errctx_buf);
            sift_maint_host_page_unlock(index, mode);
        }
        sift_maint_host_progress_end(began);
        run_res?;
        host_result!(sift_maint_host_log_rewrite_try(index, all, why, start))?;
        if let Some(o) = out.as_mut() {
            *o = n;
        }
        Ok(())
    }
}
