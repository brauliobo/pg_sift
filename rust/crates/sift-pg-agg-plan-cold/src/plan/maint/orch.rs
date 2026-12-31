use core::cell::RefCell;
use core::ffi::{c_char, c_int};
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};
use sift_abi::ffi::CSiftExtent;
use sift_abi::{HostMaintOps, HostRel};
use sift_host::SiftError;
use sift_maint::orch::{
    MakeRoomAction, SIFT_DIR_POLICY_MAX, SIFT_STEP_DONE, SIFT_STEP_IDLE, eval_make_room_step, self_promote_threshold,
    should_self_promote,
};
use sift_pg_base::abi::engine::CSiftSegEntry;
use sift_pg_base::host_result;
use sift_pg_base::pg::check_interrupts;
const MAX_MOPS_KINDS: usize = 4;
use crate::abi::consts::SIFT_GOAL_ANY;
use sift_abi::engine::GOAL_REWRITE as SIFT_GOAL_REWRITE;
pub use sift_abi::engine::JOB_MERGE as SIFT_JOB_MERGE;
use sift_abi::engine::{JOB_REWRITE as SIFT_JOB_REWRITE, SIFT_GOAL_BACKGROUND};
pub use sift_pg_bm25::pg_b::maint::SIFT_JOB_PROMOTE;
static MAINT_WRITTEN: AtomicU64 = AtomicU64::new(0);
struct MopsRegistry {
    kinds: [Option<&'static HostMaintOps>; MAX_MOPS_KINDS],
    n: usize,
}
sift_pg_base::pg_backend_local! {
static MOPS_REG: RefCell<MopsRegistry> = const {
    RefCell::new(MopsRegistry {
        kinds: [None; MAX_MOPS_KINDS],
        n: 0,
    })
};
}
pub use crate::hooks::{
    host_async_request_try as sift_maint_host_async_request_try,
    host_bulk_load_pending as sift_maint_host_bulk_load_pending,
    host_bulk_load_publish as sift_maint_host_bulk_load_publish,
    host_check_interrupts_try as sift_maint_host_check_interrupts_try,
    host_claim_wait_try as sift_maint_host_claim_wait_try, host_cut_free_end_try as sift_maint_host_cut_free_end_try,
    host_dir_snap_info_try as sift_maint_host_dir_snap_info_try, host_errctx_pop as sift_maint_host_errctx_pop,
    host_errctx_push as sift_maint_host_errctx_push, host_imm_extents_extend,
    host_lock_try as sift_maint_host_lock_try, host_log_rewrite_try as sift_maint_host_log_rewrite_try,
    host_log_stall_try as sift_maint_host_log_stall_try, host_merge_next_try as sift_maint_host_merge_next_try,
    host_mops_is_index_try as sift_maint_host_mops_is_index_try, host_note_wait_done as sift_maint_host_note_wait_done,
    host_now_us as sift_maint_host_now_us, host_page_unlock as sift_maint_host_page_unlock,
    host_progress_begin_try as sift_maint_host_progress_begin_try, host_progress_end as sift_maint_host_progress_end,
    host_promote_next_try as sift_maint_host_promote_next_try, host_rewrite_due_try as sift_maint_host_rewrite_due_try,
    host_schedule_f1_retry_try as sift_maint_host_schedule_f1_retry_try, host_seal_try as sift_maint_host_seal_try,
    host_step_lock_mode as sift_maint_host_step_lock_mode, host_vac_budget_try as sift_maint_host_vac_budget_try,
    host_vac_ops_flags as sift_maint_host_vac_ops_flags,
    host_vac_say_deferred_try as sift_maint_host_vac_say_deferred_try,
    host_wait_claim_try as sift_maint_host_wait_claim_try, host_worker_ok_try as sift_maint_host_worker_ok_try,
};
pub use sift_pg_base::abi::engine::CSiftMaintInputs;
pub unsafe extern "C" fn sift_mops_register(ops: *const HostMaintOps) {
    // SAFETY: C AM init registers static `SiftMaintOps` tables that live for the process lifetime.
    let Some(ops) = (unsafe { ops.as_ref() }) else {
        return;
    };
    MOPS_REG.with(|r| {
        let mut reg = r.borrow_mut();
        if reg.n < MAX_MOPS_KINDS {
            let idx = reg.n;
            reg.kinds[idx] = Some(ops);
            reg.n += 1;
        }
    });
}
pub fn sift_rs_mops_of(index: &HostRel) -> Result<Option<&'static HostMaintOps>, SiftError> {
    let (kinds, n) = MOPS_REG.with(|r| {
        let reg = r.borrow();
        (reg.kinds, reg.n)
    });
    for ops in kinds.into_iter().take(n).flatten() {
        if sift_maint_host_mops_is_index_try(ops, index)? {
            return Ok(Some(ops));
        }
    }
    Ok(None)
}
pub fn sift_rs_maint_inputs(index: &HostRel, segs: &[CSiftSegEntry]) -> Result<CSiftMaintInputs, SiftError> {
    let mut gens = Vec::with_capacity(segs.len());
    let mut release_vec: Vec<CSiftExtent> = Vec::new();
    let mut total_bytes = 0u64;
    for seg in segs {
        host_imm_extents_extend(index, seg, &mut release_vec)?;
        gens.push(seg.generation);
        total_bytes = total_bytes.saturating_add(seg.bytes);
    }
    let gens_ptr = sift_pg_base::pg::mem::alloc_slice_current(&gens)?;
    let rel_ptr = sift_pg_base::pg::mem::alloc_slice_current(&release_vec)?;
    Ok(CSiftMaintInputs {
        gens: gens_ptr,
        release: rel_ptr,
        nrelease: release_vec.len() as i32,
        _pad: 0,
        bytes: total_bytes,
    })
}
fn promote_sealed_inner(
    ops: &HostMaintOps,
    index: &HostRel,
    propagate: bool,
    limit: c_int,
) -> Result<c_int, SiftError> {
    let mut n = 0;
    for _ in 0..limit {
        let (res, _busy) = sift_maint_host_promote_next_try(ops, index, propagate)?;
        if res != SIFT_STEP_DONE {
            break;
        }
        n += 1;
        check_interrupts()?;
    }
    Ok(n)
}
pub use crate::plan::maint_types::DirSnapInfo;
pub fn read_dir_snap_info(index: &HostRel) -> Result<DirSnapInfo, SiftError> {
    sift_maint_host_dir_snap_info_try(index)
}
unsafe fn with_step_lock_progress<R>(
    ops: *const sift_abi::HostMaintOps,
    index: *mut sift_abi::HostRel,
    wait: bool,
    errctx_buf: *mut sift_abi::PgNode,
    job: c_int,
    phase: *const c_char,
    f: impl FnOnce() -> Result<R, SiftError>,
) -> Result<Option<R>, SiftError> {
    unsafe {
        let mode = sift_maint_host_step_lock_mode(ops);
        let got =
            sift_pg_base::guard::host_out(false, |output, eb| sift_maint_host_lock_try(index, wait, mode, output, eb))?;
        if !got {
            return Ok(None);
        }
        sift_maint_host_errctx_push(errctx_buf, index);
        let mut began = false;
        let res = (|| -> Result<R, SiftError> {
            sift_pg_base::host_result!(sift_maint_host_progress_begin_try(index, job, phase, &mut began))?;
            f()
        })();
        sift_maint_host_progress_end(began);
        sift_maint_host_errctx_pop(errctx_buf);
        sift_maint_host_page_unlock(index, mode);
        res.map(Some)
    }
}
fn make_room_locked_inner(ops: &HostMaintOps, index: &HostRel) -> Result<bool, SiftError> {
    loop {
        let snap = read_dir_snap_info(index)?;
        if snap.nsegs < snap.room {
            return Ok(true);
        }
        let (mut r, mut busy) = sift_maint_host_promote_next_try(ops, index, false)?;
        if r == SIFT_STEP_IDLE {
            (r, busy) = sift_maint_host_merge_next_try(ops, index, false, SIFT_GOAL_ANY, false)?;
        }
        match eval_make_room_step(r, busy) {
            MakeRoomAction::WaitClaim(sgen) => sift_maint_host_wait_claim_try(index, sgen)?,
            MakeRoomAction::Continue => check_interrupts()?,
            MakeRoomAction::Stop => return Ok(false),
        }
    }
}
pub fn sift_rs_mops_promote_locked(
    ops: &HostMaintOps,
    index: &HostRel,
    seal_active: bool,
    propagate: bool,
) -> Result<c_int, SiftError> {
    if seal_active {
        let _ = make_room_locked_inner(ops, index)?;
        let _sgen = sift_maint_host_seal_try(ops, index, true)?;
    }
    promote_sealed_inner(ops, index, propagate, i32::MAX)
}
pub unsafe fn sift_rs_mops_promote(
    ops: *const sift_abi::HostMaintOps,
    index: *mut sift_abi::HostRel,
    wait: bool,
    limit: c_int,
    errctx_buf: *mut sift_abi::PgNode,
    out: *mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        let n = with_step_lock_progress(ops, index, wait, errctx_buf, SIFT_JOB_PROMOTE, c"promote".as_ptr(), || {
            promote_sealed_inner(&*ops, &*index, false, limit)
        })?
        .unwrap_or(0);
        if let Some(o) = out.as_mut() {
            *o = n;
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_mops_make_room(
    ops: *const sift_abi::HostMaintOps,
    index: *mut sift_abi::HostRel,
    errctx_buf: *mut sift_abi::PgNode,
    out: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        sift_maint_host_bulk_load_publish(index);
        let snap = read_dir_snap_info(&*index)?;
        let mut made = false;
        if !snap.in_bo {
            let start = sift_maint_host_now_us();
            let mode = sift_maint_host_step_lock_mode(ops);
            let _got = sift_pg_base::guard::host_out(false, |output, eb| {
                sift_maint_host_lock_try(index, true, mode, output, eb)
            })?;
            sift_maint_host_note_wait_done(start);
            sift_maint_host_errctx_push(errctx_buf, index);
            let res = make_room_locked_inner(&*ops, &*index);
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
pub unsafe fn sift_rs_mops_merge_step(
    ops: *const sift_abi::HostMaintOps,
    index: *mut sift_abi::HostRel,
    wait: bool,
    errctx_buf: *mut sift_abi::PgNode,
    out: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let r = with_step_lock_progress(ops, index, wait, errctx_buf, SIFT_JOB_MERGE, c"merge".as_ptr(), || {
            let (step, _busy) = sift_maint_host_merge_next_try(&*ops, &*index, false, SIFT_GOAL_BACKGROUND, false)?;
            Ok(step)
        })?;
        if let Some(o) = out.as_mut() {
            *o = r == Some(SIFT_STEP_DONE);
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_mops_after_seal(
    ops: *const sift_abi::HostMaintOps,
    index: *mut sift_abi::HostRel,
    do_seal: bool,
    allow_self_promote: bool,
    errctx_buf: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    unsafe {
        let threshold = self_promote_threshold(allow_self_promote);
        if do_seal {
            let snap = read_dir_snap_info(&*index)?;
            if snap.nsegs >= snap.room {
                let mut made = false;
                sift_rs_mops_make_room(ops, index, errctx_buf, &mut made)?;
            }
            let sgen = sift_maint_host_seal_try(&*ops, &*index, false)?;
            if sgen == 0 {
                return Ok(());
            }
            host_result!(sift_maint_host_async_request_try(ops, index))?;
        }
        let snap2 = read_dir_snap_info(&*index)?;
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
pub unsafe fn sift_rs_mops_rewrite_ex(
    ops: *const sift_abi::HostMaintOps,
    index: *mut sift_abi::HostRel,
    errctx_buf: *mut sift_abi::PgNode,
    promoted_out: *mut c_int,
    out: *mut c_int,
) -> Result<(), SiftError> {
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
        let due_res = sift_pg_base::host_result!(sift_maint_host_rewrite_due_try(ops, index, &mut why, &mut all));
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
            host_result!(sift_maint_host_progress_begin_try(index, SIFT_JOB_REWRITE, c"promote".as_ptr(), &mut began))?;
            let sealed = sift_rs_mops_promote_locked(&*ops, &*index, true, true)?;
            if let Some(po) = promoted_out.as_mut() {
                *po = sealed;
            }
            let mut dummy = false;
            host_result!(sift_maint_host_progress_begin_try(index, -1, c"merge".as_ptr(), &mut dummy))?;
            loop {
                let goal = if all { SIFT_GOAL_REWRITE } else { SIFT_GOAL_ANY };
                let step_res = sift_maint_host_merge_next_try(&*ops, &*index, false, goal, true);
                sift_maint_host_errctx_pop(errctx_buf);
                sift_maint_host_page_unlock(index, mode);
                locked = false;
                let (r, _busy) = step_res?;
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
                host_result!(sift_maint_host_progress_begin_try(index, -1, c"space".as_ptr(), &mut dummy))?;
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
pub fn maint_written_bytes() -> u64 {
    MAINT_WRITTEN.load(Ordering::Relaxed)
}
pub fn sift_rs_maint_add_written(bytes: u64) {
    MAINT_WRITTEN.fetch_add(bytes, Ordering::Relaxed);
}
