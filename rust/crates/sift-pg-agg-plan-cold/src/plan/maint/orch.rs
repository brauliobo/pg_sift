use crate::abi::consts::SIFT_GOAL_ANY;
pub use crate::hooks::{
    host_async_request_try as sift_maint_host_async_request_try,
    host_bulk_load_pending as sift_maint_host_bulk_load_pending,
    host_bulk_load_publish as sift_maint_host_bulk_load_publish,
    host_cut_free_end_try as sift_maint_host_cut_free_end_try,
    host_dir_snap_info_try as sift_maint_host_dir_snap_info_try, host_imm_extents_extend,
    host_log_rewrite_try as sift_maint_host_log_rewrite_try, host_log_stall_try as sift_maint_host_log_stall_try,
    host_merge_next_try as sift_maint_host_merge_next_try, host_mops_is_index_try as sift_maint_host_mops_is_index_try,
    host_note_wait_done as sift_maint_host_note_wait_done, host_now_us as sift_maint_host_now_us,
    host_progress_begin_try as sift_maint_host_progress_begin_try, host_progress_end as sift_maint_host_progress_end,
    host_promote_next_try as sift_maint_host_promote_next_try, host_rewrite_due_try as sift_maint_host_rewrite_due_try,
    host_schedule_f1_retry_try as sift_maint_host_schedule_f1_retry_try, host_seal_try as sift_maint_host_seal_try,
    host_step_lock_mode as sift_maint_host_step_lock_mode, host_vac_budget_try as sift_maint_host_vac_budget_try,
    host_vac_ops_flags as sift_maint_host_vac_ops_flags,
    host_vac_say_deferred_try as sift_maint_host_vac_say_deferred_try,
    host_wait_claim_try as sift_maint_host_wait_claim_try, host_with_page_lock,
    host_worker_ok_try as sift_maint_host_worker_ok_try,
};
pub use crate::plan::maint_types::DirSnapInfo;
use core::cell::RefCell;
use core::ffi::{CStr, c_int};
use core::sync::atomic::{AtomicU64, Ordering};
use sift_abi::engine::GOAL_REWRITE as SIFT_GOAL_REWRITE;
pub use sift_abi::engine::JOB_MERGE as SIFT_JOB_MERGE;
pub use sift_abi::engine::JOB_PROMOTE as SIFT_JOB_PROMOTE;
use sift_abi::engine::{JOB_REWRITE as SIFT_JOB_REWRITE, SIFT_GOAL_BACKGROUND};
use sift_abi::ffi::CSiftExtent;
use sift_abi::{HostMaintOps, HostRel};
use sift_host::SiftError;
use sift_maint::orch::{
    MakeRoomAction, SIFT_DIR_POLICY_MAX, SIFT_STEP_DONE, SIFT_STEP_IDLE, eval_make_room_step, self_promote_threshold,
    should_self_promote,
};
pub use sift_pg_base::abi::engine::CSiftMaintInputs;
use sift_pg_base::abi::engine::CSiftSegEntry;
use sift_pg_base::pg::check_interrupts;
const MAX_MOPS_KINDS: usize = 4;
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
struct ProgressGuard(bool);
impl Drop for ProgressGuard {
    fn drop(&mut self) {
        sift_maint_host_progress_end(self.0);
    }
}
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
pub fn read_dir_snap_info(index: &HostRel) -> Result<DirSnapInfo, SiftError> {
    sift_maint_host_dir_snap_info_try(index)
}
fn with_step_lock_progress<R>(
    ops: &HostMaintOps,
    index: &HostRel,
    wait: bool,
    job: c_int,
    phase: &CStr,
    f: impl FnOnce() -> Result<R, SiftError>,
) -> Result<Option<R>, SiftError> {
    let mode = sift_maint_host_step_lock_mode(ops);
    let mut f = Some(f);
    let mut out = None;
    let got = host_with_page_lock(index, wait, mode, &mut || {
        let began = sift_maint_host_progress_begin_try(index, job, phase)?;
        let _prog = ProgressGuard(began);
        if let Some(cb) = f.take() {
            out = Some(cb()?);
        }
        Ok(())
    })?;
    Ok(if got { out } else { None })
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
pub fn sift_rs_mops_promote(ops: &HostMaintOps, index: &HostRel, wait: bool, limit: c_int) -> Result<c_int, SiftError> {
    Ok(with_step_lock_progress(ops, index, wait, SIFT_JOB_PROMOTE, c"promote", || {
        promote_sealed_inner(ops, index, false, limit)
    })?
    .unwrap_or(0))
}
pub fn sift_rs_mops_make_room(ops: &HostMaintOps, index: &HostRel) -> Result<bool, SiftError> {
    sift_maint_host_bulk_load_publish(index);
    let snap = read_dir_snap_info(index)?;
    if snap.in_bo {
        return Ok(false);
    }
    let start = sift_maint_host_now_us();
    let mode = sift_maint_host_step_lock_mode(ops);
    let mut made = false;
    let _got = host_with_page_lock(index, true, mode, &mut || {
        sift_maint_host_note_wait_done(start);
        made = make_room_locked_inner(ops, index)?;
        Ok(())
    })?;
    sift_maint_host_log_stall_try(index, start)?;
    Ok(made)
}
pub fn sift_rs_mops_merge_step(ops: &HostMaintOps, index: &HostRel, wait: bool) -> Result<bool, SiftError> {
    let r = with_step_lock_progress(ops, index, wait, SIFT_JOB_MERGE, c"merge", || {
        let (step, _busy) = sift_maint_host_merge_next_try(ops, index, false, SIFT_GOAL_BACKGROUND, false)?;
        Ok(step)
    })?;
    Ok(r == Some(SIFT_STEP_DONE))
}
pub fn sift_rs_mops_after_seal(
    ops: &HostMaintOps,
    index: &HostRel,
    do_seal: bool,
    allow_self_promote: bool,
) -> Result<(), SiftError> {
    let threshold = self_promote_threshold(allow_self_promote);
    if do_seal {
        let snap = read_dir_snap_info(index)?;
        if snap.nsegs >= snap.room {
            let _ = sift_rs_mops_make_room(ops, index)?;
        }
        let sgen = sift_maint_host_seal_try(ops, index, false)?;
        if sgen == 0 {
            return Ok(());
        }
        sift_maint_host_async_request_try(ops, index)?;
    }
    let snap2 = read_dir_snap_info(index)?;
    let bulk_pend = sift_maint_host_bulk_load_pending(index);
    if should_self_promote(snap2.nsealed, threshold, snap2.in_bo, bulk_pend) {
        let _ = sift_rs_mops_promote(ops, index, false, sift_maint::orch::SELF_PROMOTE_BUDGET)?;
    }
    Ok(())
}
pub fn sift_rs_mops_rewrite_ex(ops: &HostMaintOps, index: &HostRel) -> Result<(c_int, Option<c_int>), SiftError> {
    let start = sift_maint_host_now_us();
    let mode = sift_maint_host_step_lock_mode(ops);
    let mut why_all = None;
    let mut promoted = None;
    let mut first_step = SIFT_STEP_IDLE;
    let mut prog = ProgressGuard(false);
    let got = host_with_page_lock(index, false, mode, &mut || {
        let Some((why, all)) = sift_maint_host_rewrite_due_try(ops, index)? else {
            return Ok(());
        };
        why_all = Some((why, all));
        prog.0 = sift_maint_host_progress_begin_try(index, SIFT_JOB_REWRITE, c"promote")?;
        promoted = Some(sift_rs_mops_promote_locked(ops, index, true, true)?);
        let _ = sift_maint_host_progress_begin_try(index, -1, c"merge")?;
        let goal = if all { SIFT_GOAL_REWRITE } else { SIFT_GOAL_ANY };
        let (r, _busy) = sift_maint_host_merge_next_try(ops, index, false, goal, true)?;
        first_step = r;
        Ok(())
    })?;
    let Some((why, all)) = why_all else {
        let _ = got;
        return Ok((-1, None));
    };
    let mut n = 0i32;
    if first_step == SIFT_STEP_DONE {
        n = 1;
        let goal = if all { SIFT_GOAL_REWRITE } else { SIFT_GOAL_ANY };
        for _ in 1..SIFT_DIR_POLICY_MAX {
            check_interrupts()?;
            let mut r = SIFT_STEP_IDLE;
            let _ = host_with_page_lock(index, true, mode, &mut || {
                let (step, _busy) = sift_maint_host_merge_next_try(ops, index, false, goal, true)?;
                r = step;
                Ok(())
            })?;
            if r != SIFT_STEP_DONE {
                break;
            }
            n += 1;
        }
    }
    if n > 0 {
        let _ = sift_maint_host_progress_begin_try(index, -1, c"space")?;
        sift_maint_host_cut_free_end_try(ops, index, true)?;
    }
    drop(prog);
    sift_maint_host_log_rewrite_try(index, all, &why, start)?;
    Ok((n, promoted))
}
pub fn maint_written_bytes() -> u64 {
    MAINT_WRITTEN.load(Ordering::Relaxed)
}
pub fn sift_rs_maint_add_written(bytes: u64) {
    MAINT_WRITTEN.fetch_add(bytes, Ordering::Relaxed);
}
