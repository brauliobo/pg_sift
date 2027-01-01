//! Cuts the unused end of the file off.

use super::check::sift_rs_fsm_tail_coarse;
use super::rt_release::meta_pool_drain;
use super::tree::{high_water_locked, note_shrink_rel, pending_meta, sweep_if_due, tail_cut};
use crate::f2::manifest::core_f2_wrap::sift_f2_pg_feedback_horizon;
use crate::f2::manifest::fsm::core::tail_coarse;
use crate::f2::manifest::pg_io::{
    rel_nblocks, sift_f2_pg_is_foreground, sift_f2_pg_standby_conflicts, sift_f2_pg_standby_safe_horizon,
    sift_f2_pg_xid_unassignable, wait_standby_tail_clear,
};
use crate::manifest::fm::{
    AccessExclusive, TailBusy, lock_tail, sift_r3_fsm_gate_tail_shrink_try, sift_r3_fsm_note_tail_deferred,
    truncate_main,
};
use crate::manifest::fsm_quarantine::{SHRINK_LOCK_BUSY, SHRINK_ON_STANDBY, SHRINK_STILL_OPEN, quarantine_peek};
use core::ffi::{c_char, c_int};
use sift_abi::HostRel;
use sift_f2_fsm::quarantine::{effective_standby_horizon, preview_horizon as fsm_preview_horizon, tail_enough};
use sift_f2_fsm::slab_reclaim::pending_meta_reclaimable_blocks;
use sift_f2_fsm::wire::INVALID_FULL_XID;
use sift_host::SiftError;
use sift_pg_base::pg::xact;
pub use sift_pg_table::types::CSiftTailShrinkResult;
const SIFT_TAIL_SHRINK_FOREGROUND_TRIES: c_int = 250;
const SIFT_TAIL_SHRINK_BACKGROUND_TRIES: c_int = 10;

pub extern "C" fn sift_fsm_tail_policy() -> *const c_char {
    if !(crate::host::bindings().f1.sift_maint_standby_streams)() {
        return c"allowed".as_ptr();
    }
    if (crate::host::bindings().maint.sift_maint_standby_blocks_tail)() {
        c"standby_deferred".as_ptr()
    } else {
        c"standby_horizon".as_ptr()
    }
}

fn busy(why: TailBusy) -> CSiftTailShrinkResult {
    CSiftTailShrinkResult {
        lock_skipped: why == TailBusy::Lock,
        standby_skipped: why == TailBusy::Standby,
        ..CSiftTailShrinkResult::default()
    }
}

/// Takes the lock to cut the file. A background worker tries only once unless `retry_worker`.
pub(crate) fn tail_lock(
    rel: &HostRel,
    retry_worker: bool,
) -> Result<Result<AccessExclusive<'_>, CSiftTailShrinkResult>, SiftError> {
    let foreground = sift_f2_pg_is_foreground();
    let attempts = match (foreground, retry_worker) {
        (true, _) => SIFT_TAIL_SHRINK_FOREGROUND_TRIES,
        (false, true) => SIFT_TAIL_SHRINK_BACKGROUND_TRIES,
        (false, false) => 1,
    };
    Ok(lock_tail(rel, foreground, attempts)?.map_err(busy))
}

pub(crate) fn tail_pending_meta_blocks(rel: &HostRel, end: u32) -> Result<u64, SiftError> {
    let peek = quarantine_peek(rel)?;
    let blocked = peek.struct_reader_blocked || peek.struct_replay_blocked;
    let queued = if blocked { 0 } else { peek.struct_pending_blocks };
    let p = pending_meta(rel, end)?;
    Ok(pending_meta_reclaimable_blocks(
        queued + p.pool_blocks,
        p.slab_ends_there,
        p.slab_blocks,
        p.slab_used,
        p.meta_free,
        p.slabs,
    ))
}

fn may_shrink(rel: &HostRel, relocated: bool) -> Result<bool, SiftError> {
    let high_water = high_water_locked(rel)?;
    let coarse = sift_rs_fsm_tail_coarse(rel, high_water, rel_nblocks(rel)?)?;
    Ok(tail_coarse(&coarse).eligible(high_water, relocated))
}

fn preview_horizon(standby: u64) -> u64 {
    fsm_preview_horizon(sift_f2_pg_standby_conflicts(), standby, xact::next_full_xid())
}

fn standby_horizon(rel: &HostRel) -> Result<u64, SiftError> {
    if (crate::host::bindings().f1.sift_maint_standby_streams)() {
        sift_f2_pg_standby_safe_horizon(rel)
    } else {
        Ok(INVALID_FULL_XID)
    }
}

/// The blocks that a cut could give back now, and those whose quarantine is over.
pub(crate) fn suffix_blocks(rel: &HostRel, nblocks: u32) -> Result<(u64, u64), SiftError> {
    let horizon = preview_horizon(standby_horizon(rel)?);
    let (cut, matured) = tail_cut(rel, false, true, horizon, true)?;
    Ok((u64::from(nblocks.saturating_sub(cut)), matured))
}

fn tail_shrink_pass(rel: &HostRel, relocated: bool) -> Result<CSiftTailShrinkResult, SiftError> {
    sweep_if_due(rel)?;
    if !may_shrink(rel, relocated)? {
        return Ok(CSiftTailShrinkResult::default());
    }
    meta_pool_drain(rel)?;
    let (streams, conflicts) =
        ((crate::host::bindings().f1.sift_maint_standby_streams)(), sift_f2_pg_standby_conflicts());
    let standby = standby_horizon(rel)?;
    let feedback = if streams && conflicts { sift_f2_pg_feedback_horizon() } else { INVALID_FULL_XID };
    let standby = effective_standby_horizon(conflicts, streams, standby, feedback);
    tail_cut(rel, relocated, false, standby, false)?;
    let cut_relocated =
        relocated && feedback == INVALID_FULL_XID && (standby == INVALID_FULL_XID || standby < xact::next_full_xid());
    let (cut_horizon, lock_horizon) =
        if cut_relocated { (INVALID_FULL_XID, INVALID_FULL_XID) } else { (preview_horizon(standby), standby) };
    let nblocks = rel_nblocks(rel)?;
    let (cut, matured) = tail_cut(rel, relocated, true, cut_horizon, true)?;
    let high_water = high_water_locked(rel)?;
    let worth = (cut < nblocks && (nblocks > high_water || tail_enough(u64::from(nblocks - cut), nblocks, relocated)))
        || tail_enough(matured, nblocks, relocated);
    if !worth {
        return Ok(CSiftTailShrinkResult::default());
    }
    let locked = match tail_lock(rel, true)? {
        Ok(locked) => locked,
        Err(skipped) => return Ok(skipped),
    };
    if (crate::host::bindings().maint.sift_maint_standby_blocks_tail)() {
        return Ok(busy(TailBusy::Standby));
    }
    meta_pool_drain(rel)?;
    let (new_high_water, _) = tail_cut(rel, relocated, true, lock_horizon, false)?;
    let nblocks = rel_nblocks(rel)?;
    if nblocks <= new_high_water {
        return Ok(CSiftTailShrinkResult::default());
    }
    if !truncate_main(&locked, new_high_water)? {
        return Ok(busy(TailBusy::Standby));
    }
    (crate::host::bindings().maint.sift_maint_step_note_cut)();
    Ok(CSiftTailShrinkResult { pages_freed: u64::from(nblocks - new_high_water), ..CSiftTailShrinkResult::default() })
}

pub fn tail_shrink(rel: &HostRel, relocated: bool) -> Result<CSiftTailShrinkResult, SiftError> {
    sift_r3_fsm_gate_tail_shrink_try()?;
    if (crate::host::bindings().maint.sift_maint_standby_blocks_tail)() && sift_f2_pg_is_foreground() {
        wait_standby_tail_clear()?;
    }
    if (crate::host::bindings().maint.sift_maint_standby_blocks_tail)() {
        if may_shrink(rel, relocated)? {
            sift_r3_fsm_note_tail_deferred();
        }
        note_shrink_rel(rel, SHRINK_ON_STANDBY as u16, false)?;
        return Ok(busy(TailBusy::Standby));
    }
    if sift_f2_pg_xid_unassignable() {
        return Ok(CSiftTailShrinkResult::default());
    }
    let result = tail_shrink_pass(rel, relocated)?;
    if result.standby_skipped {
        sift_r3_fsm_note_tail_deferred();
        return Ok(result);
    }
    let blocked = if result.lock_skipped { SHRINK_LOCK_BUSY } else { SHRINK_STILL_OPEN };
    note_shrink_rel(rel, blocked as u16, result.pages_freed > 0)?;
    Ok(result)
}
