//! Live C-ABI cutover replacing `src/core/f2/fsm/shrink.c`.
//!
//! Tail shrink policy, lock retry logic, coarse/pending metadata tail
//! computation, suffix preview, and full tail-shrink state machine.

use core::ffi::{c_char, c_int, c_void};

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_fsm::quarantine::{
    FsmHorizons, QuarantinePeek, TailCoarse, preview_horizon as fsm_preview_horizon,
    standby_feedback_pinned as fsm_standby_feedback_pinned, tail_enough,
};
use sift_f2_fsm::slab_reclaim::pending_meta_reclaimable_blocks;
use sift_f2_fsm::wire::INVALID_FULL_XID;
use sift_host::SiftError;

use crate::f2_fsm_manifest_ffi::CSiftTailCoarse;
use crate::f2_fsm_manifest_ffi::fsm_check::sift_rs_fsm_tail_coarse;
use crate::f2_fsm_manifest_ffi::fsm_rt_r3::{
    drain_meta_pool, high_water_locked, note_shrink_rel, pending_meta_info, sweep_if_due, tail_cut,
};
use crate::f2_fsm_manifest_ffi::pg_io::{
    rel_nblocks, sift_f2_pg_is_foreground, sift_f2_pg_next_fxid, sift_f2_pg_standby_blocks_tail,
    sift_f2_pg_standby_conflicts, sift_f2_pg_standby_safe_horizon_try, sift_f2_pg_standby_streams,
    sift_f2_pg_xid_unassignable,
};
use crate::ffi_guard;

use super::err_from_buf;
use super::fsm_quarantine::{
    SIFT_SHRINK_LOCK, SIFT_SHRINK_OPEN, SIFT_SHRINK_STANDBY, quarantine_peek_inner,
};

const SIFT_TAIL_SHRINK_FOREGROUND_TRIES: c_int = 50;
const SIFT_TAIL_SHRINK_BACKGROUND_TRIES: c_int = 10;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTailShrinkResult {
    pub blocks_truncated: u64,
    pub lock_skipped: bool,
    pub standby_skipped: bool,
}

use super::fm_leaf::{
    sift_r3_fsm_gate_tail_shrink_try, sift_r3_fsm_maint_step_note_cut,
    sift_r3_fsm_note_tail_deferred, sift_r3_fsm_truncate_main_try,
    sift_r3_fsm_try_lock_truncate_try, sift_r3_fsm_unlock_access_excl,
};

/// Direct C-ABI export replacing `sift_fsm_tail_policy`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_fsm_tail_policy() -> *const c_char {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    if !unsafe { sift_f2_pg_standby_streams() } {
        return c"allowed".as_ptr();
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    if unsafe { sift_f2_pg_standby_blocks_tail() } {
        c"standby_deferred".as_ptr()
    } else {
        c"standby_horizon".as_ptr()
    }
}

unsafe fn standby_feedback_pinned(rel: *mut c_void) -> Result<bool, SiftError> {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let (conflicts, streams) =
        unsafe { (sift_f2_pg_standby_conflicts(), sift_f2_pg_standby_streams()) };
    if !conflicts || !streams {
        return Ok(false);
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let p = unsafe { quarantine_peek_inner(rel)? };
    let qp = QuarantinePeek {
        blocks: p.blocks,
        min_safexid: p.min_safexid,
        horizon: p.horizon,
        standby_horizon: p.standby_horizon,
        feedback_horizon: p.feedback_horizon,
        struct_pending_blocks: p.struct_pending_blocks,
        vacuum_reading: p.vacuum_reading,
        struct_reader_blocked: p.struct_reader_blocked,
        struct_replay_blocked: p.struct_replay_blocked,
    };
    let horizons = FsmHorizons {
        standby_conflicts: conflicts,
        standby_streams: streams,
        ..FsmHorizons::default()
    };
    Ok(fsm_standby_feedback_pinned(&horizons, &qp))
}

unsafe fn try_lock_truncate_inner(
    rel: *mut c_void,
    foreground: bool,
    attempts: c_int,
) -> Result<CSiftTailShrinkResult, SiftError> {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    if unsafe { standby_feedback_pinned(rel)? } {
        return Ok(CSiftTailShrinkResult {
            blocks_truncated: 0,
            lock_skipped: true,
            standby_skipped: false,
        });
    }
    let mut out = CSiftTailShrinkResult::default();
    let mut eb = SiftErrBuf::default();
    let st =
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_fsm_try_lock_truncate_try(rel, foreground, attempts, &mut out, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok(out)
}

/// FFI entrypoint for `sift_fsm_tail_lock`.
///
/// # Safety
/// `rel` and `out` must be valid; `err` valid or null.
pub unsafe extern "C" fn sift_rs_fsm_tail_lock(
    rel: *mut c_void,
    retry_worker: bool,
    out: *mut CSiftTailShrinkResult,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let fg = unsafe { sift_f2_pg_is_foreground() };
        let attempts = if fg {
            SIFT_TAIL_SHRINK_FOREGROUND_TRIES
        } else if retry_worker {
            SIFT_TAIL_SHRINK_BACKGROUND_TRIES
        } else {
            1
        };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let res = unsafe { try_lock_truncate_inner(rel, fg, attempts)? };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = res };
        Ok(())
    })
}

/// FFI entrypoint for `sift_fsm_tail_pending_meta_blocks`.
///
/// # Safety
/// `rel` and `out_blocks` must be valid; `err` valid or null.
pub unsafe extern "C" fn sift_rs_fsm_tail_pending_meta_blocks(
    rel: *mut c_void,
    end: u32,
    out_blocks: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let peek = unsafe { quarantine_peek_inner(rel)? };
        let mut pending = if peek.struct_reader_blocked || peek.struct_replay_blocked {
            0
        } else {
            peek.struct_pending_blocks
        };
        let (pool_blocks, found_end_slab, slab_nblocks, slab_used, meta_free, nslabs) =
            pending_meta_info(rel, end)?;
        pending += pool_blocks;
        let reclaimable = pending_meta_reclaimable_blocks(
            pending,
            found_end_slab,
            slab_nblocks,
            slab_used,
            meta_free,
            nslabs,
        );
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out_blocks = reclaimable };
        Ok(())
    })
}

unsafe fn may_shrink(rel: *mut c_void, relocated: bool) -> Result<bool, SiftError> {
    let hw = high_water_locked(rel)?;
    let nblocks = rel_nblocks(rel)?;
    let mut eb = SiftErrBuf::default();
    let mut c = CSiftTailCoarse::default();
    let st3 =
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_rs_fsm_tail_coarse(rel.cast::<HostRel>(), hw, nblocks, &mut c, &mut eb) };
    if st3 != SiftStatus::Ok {
        return Err(err_from_buf(st3, &eb));
    }
    let tc = TailCoarse {
        reusable: c.reusable,
        quarantine: c.quarantine,
        meta_free: c.meta_free,
        struct_pending: c.struct_pending,
        beyond_hw: c.beyond_hw,
        total: c.total,
    };
    Ok(tc.eligible(hw, relocated))
}

unsafe fn preview_horizon(standby: u64) -> u64 {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let (conflicts, next_xid) = unsafe { (sift_f2_pg_standby_conflicts(), sift_f2_pg_next_fxid()) };
    fsm_preview_horizon(conflicts, standby, next_xid)
}

/// FFI entrypoint for `sift_fsm_suffix_blocks`.
///
/// # Safety
/// `rel`, `matured`, `out_blocks` must be valid; `err` valid or null.
pub unsafe extern "C" fn sift_rs_fsm_suffix_blocks(
    rel: *mut c_void,
    nblocks: u32,
    matured: *mut u64,
    out_blocks: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut standby = INVALID_FULL_XID;
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        if unsafe { sift_f2_pg_standby_streams() } {
            crate::guard::host_try(|eb| {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_f2_pg_standby_safe_horizon_try(rel, &mut standby, eb) }
            })?;
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let ph = unsafe { preview_horizon(standby) };
        let (cut, mat) = tail_cut(rel, false, true, ph, true)?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *matured = mat;
            *out_blocks = if cut < nblocks {
                u64::from(nblocks - cut)
            } else {
                0
            };
        }
        Ok(())
    })
}

unsafe fn tail_shrink_pass(
    rel: *mut c_void,
    relocated: bool,
) -> Result<CSiftTailShrinkResult, SiftError> {
    let mut eb = SiftErrBuf::default();
    sweep_if_due(rel)?;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    if !unsafe { may_shrink(rel, relocated)? } {
        return Ok(CSiftTailShrinkResult::default());
    }
    drain_meta_pool(rel)?;
    let mut standby = INVALID_FULL_XID;
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    if unsafe { sift_f2_pg_standby_streams() } {
        crate::guard::host_try(|eb| {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_f2_pg_standby_safe_horizon_try(rel, &mut standby, eb) }
        })?;
    }
    let _ = tail_cut(rel, relocated, false, standby, false)?;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    if unsafe { standby_feedback_pinned(rel)? } {
        return Ok(CSiftTailShrinkResult::default());
    }
    let cut_relocated =
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        relocated && (standby == INVALID_FULL_XID || standby < unsafe { sift_f2_pg_next_fxid() });
    let cut_horizon = if cut_relocated {
        INVALID_FULL_XID
    } else {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { preview_horizon(standby) }
    };
    let lock_horizon = if cut_relocated {
        INVALID_FULL_XID
    } else {
        standby
    };
    let nblocks = rel_nblocks(rel)?;
    let (prev_cut, prev_mat) = tail_cut(rel, relocated, true, cut_horizon, true)?;
    let hw = high_water_locked(rel)?;
    let worth = (prev_cut < nblocks
        && (nblocks > hw || tail_enough(u64::from(nblocks - prev_cut), nblocks, relocated)))
        || tail_enough(prev_mat, nblocks, relocated);
    if !worth {
        return Ok(CSiftTailShrinkResult::default());
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let fg = unsafe { sift_f2_pg_is_foreground() };
    let tries = if fg {
        SIFT_TAIL_SHRINK_FOREGROUND_TRIES
    } else {
        SIFT_TAIL_SHRINK_BACKGROUND_TRIES
    };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let mut res = unsafe { try_lock_truncate_inner(rel, fg, tries)? };
    if res.standby_skipped || res.lock_skipped {
        return Ok(res);
    }
    struct AccessExclGuard(*mut c_void);
    impl Drop for AccessExclGuard {
        fn drop(&mut self) {
            unsafe { sift_r3_fsm_unlock_access_excl(self.0) };
        }
    }
    let _lock = AccessExclGuard(rel);
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    if unsafe { sift_f2_pg_standby_blocks_tail() } {
        res.standby_skipped = true;
        return Ok(res);
    }
    drain_meta_pool(rel)?;
    let (new_hw, _) = tail_cut(rel, relocated, true, lock_horizon, false)?;
    let cur_nblocks = rel_nblocks(rel)?;
    if cur_nblocks > new_hw {
        let mut trunc_ok = false;
        let st11 = unsafe { sift_r3_fsm_truncate_main_try(rel, new_hw, &mut trunc_ok, &mut eb) };
        if st11 != SiftStatus::Ok {
            return Err(err_from_buf(st11, &eb));
        }
        res.standby_skipped = !trunc_ok;
        if trunc_ok {
            res.blocks_truncated = u64::from(cur_nblocks - new_hw);
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_fsm_maint_step_note_cut() };
        }
    }
    Ok(res)
}

/// FFI entrypoint for `sift_fsm_tail_shrink`.
///
/// # Safety
/// `rel` and `out` must be valid; `err` valid or null.
pub unsafe extern "C" fn sift_rs_fsm_tail_shrink(
    rel: *mut c_void,
    relocated: bool,
    out: *mut CSiftTailShrinkResult,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_fsm_gate_tail_shrink_try(eb) }
        })?;
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        if unsafe { sift_f2_pg_standby_blocks_tail() } {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            if unsafe { may_shrink(rel, relocated)? } {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_r3_fsm_note_tail_deferred() };
            }
            note_shrink_rel(rel, SIFT_SHRINK_STANDBY as u16, false)?;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                *out = CSiftTailShrinkResult {
                    blocks_truncated: 0,
                    lock_skipped: false,
                    standby_skipped: true,
                };
            }
            return Ok(());
        }
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        if unsafe { sift_f2_pg_xid_unassignable() } {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out = CSiftTailShrinkResult::default() };
            return Ok(());
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let res = unsafe { tail_shrink_pass(rel, relocated)? };
        if res.standby_skipped {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                sift_r3_fsm_note_tail_deferred();
                *out = res;
            }
            return Ok(());
        }
        let blocked = if res.lock_skipped {
            SIFT_SHRINK_LOCK
        } else {
            SIFT_SHRINK_OPEN
        };
        note_shrink_rel(rel, blocked as u16, res.blocks_truncated > 0)?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = res };
        Ok(())
    })
}
