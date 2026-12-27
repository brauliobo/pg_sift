//! Complete safe Rust state machine for `src/col/f2/vacuum/maint.c`:
//! `sift_f2_maint_step`, `flush_slabs`, `compact_part_step`, `sift_f2_rescan_rel`,
//! `sift_f2_maint_note_flushes`, `sift_f2_maint_queue_rewrites`, and `chain_after_compaction`.

use sift_host::SiftError;

use crate::vac::orch::CompactWalkCtx;
use crate::vac::orch::CompactWalkHost;
use crate::vac::orch::SIFT_COL_DELTA_FOLD_MAX_PAGES;
use crate::vac::orch::SIFT_MK_COMPACT_L2;
use crate::vac::orch::SIFT_MK_COMPACT_PART;
use crate::vac::orch::SIFT_MK_L0_SETTLE;
use crate::vac::orch::SIFT_MK_MERGE_PART;
use crate::vac::orch::SIFT_MK_PEND_DEL_FOLD;
use crate::vac::orch::SIFT_MK_SCOPE_REFRESH;
use crate::vac::orch::SIFT_MK_SLAB_FLUSH;
use crate::vac::orch::SIFT_MK_TAIL_SHRINK;
use crate::vac::orch::SIFT_MK_TRACK_PROBE;
use crate::vac::orch::SIFT_MK_TRACK_SEAL;
use crate::vac::orch::SIFT_MSTEP_BUSY;
use crate::vac::orch::SIFT_MSTEP_DEFERRED;
use crate::vac::orch::SIFT_MSTEP_DONE;
use crate::vac::orch::SIFT_MSTEP_MORE;
use crate::vac::orch::SIFT_SKIP_BUDGET_EXHAUSTED;
use crate::vac::orch::SIFT_SKIP_SNAPSHOT_HELD;
use crate::vac::orch::SIFT_SKIP_STANDBY_STREAM;
use crate::vac::orch::SIFT_SKIP_STORAGE_BACKPRESSURE;
use crate::vac::orch::SIFT_SLAB_DUE;
use crate::vac::orch::SIFT_SLAB_WAITING;
use crate::vac::orch::SIFT_TIER_P0;
use crate::vac::orch::SIFT_TIER_P2;
use crate::vac::orch::VacMaintCursor;
use crate::vac::orch::VacPartInfo;
use crate::vac::orch::eval_flush_note;
use crate::vac::orch::maint_job_of;
use crate::vac::orch::run_compact_walk;

pub(crate) const SIFT_PHASE_SCAN: i32 = 1;
pub(crate) const SIFT_PHASE_TRACK_SEAL: i32 = 12;

/// Inputs describing the active claim and relation state for `run_maint_step`.
#[derive(Copy, Clone, Debug)]
pub struct MaintStepCtx {
    pub kind: i32,
    pub tier: i32,
    pub db: u32,
    pub part_id: u64,
    pub enqueued_at: i64,
    pub cursor: VacMaintCursor,
    pub is_index: bool,
    pub indisvalid: bool,
    pub keep_dead: bool,
    pub vacuum_truncate: bool,
    pub worker_paced: bool,
    pub l0_threshold: u32,
    pub budget: u64,
    pub started_bytes: u64,
}

/// Outcome of `run_maint_step` (used to update metapage/standby stats).
#[derive(Copy, Clone, Debug, Default)]
pub struct MaintStepOut {
    pub step: i32,
    pub job_kind: i32,
    pub standby_skipped: bool,
    pub note_ok: bool,
}

/// Host abstraction for `sift_f2_maint_step` (`maint.c`).
pub trait MaintStepHost: CompactWalkHost {
    fn read_claim_entries(&mut self) -> Result<Vec<VacPartInfo>, SiftError>;
    fn slab_due(&mut self, e: &VacPartInfo) -> Result<(i32, u32, u64), SiftError>;
    fn slab_flush_at(&mut self, e: &VacPartInfo, head: u32) -> Result<bool, SiftError>;
    fn pend_del_ready(&mut self, e: &VacPartInfo, is_p0: bool) -> Result<bool, SiftError>;
    fn del_bulk_fold(&mut self, e: &VacPartInfo) -> Result<(), SiftError>;
    fn step_spent(&mut self, budget: u64) -> Result<bool, SiftError>;
    fn step_bytes(&mut self) -> Result<u64, SiftError>;
    fn step_active_budget_exceeded(&mut self, budget: u64) -> Result<bool, SiftError>;
    fn vacuum_delay_and_pace(&mut self) -> Result<(), SiftError>;
    fn pace_pay(&mut self) -> Result<(), SiftError>;
    fn quarantine_backpressure(&mut self) -> Result<bool, SiftError>;
    fn fsm_reclaim_maint(&mut self) -> Result<(), SiftError>;
    fn note_pend_del_parts(&mut self) -> Result<(), SiftError>;
    fn request_tail_if_due(&mut self) -> Result<(), SiftError>;
    fn merge_neighbours(&mut self) -> Result<(), SiftError>;
    fn pack_tails(&mut self) -> Result<(), SiftError>;
    fn scope_refresh(&mut self) -> Result<i32, SiftError>;
    fn has_pack_owners_compat(&mut self) -> Result<bool, SiftError>;
    fn standby_blocks_tail(&mut self) -> Result<bool, SiftError>;
    fn shrink_tail(&mut self, cursor: &mut VacMaintCursor)
    -> Result<(bool, bool, bool), SiftError>;
    fn pacer_note_lock_yield(&mut self) -> Result<(), SiftError>;
    fn set_cursor(&mut self, cursor: &VacMaintCursor) -> Result<(), SiftError>;
    fn track_seal_step(&mut self, is_probe: bool, enqueued_at: i64) -> Result<i32, SiftError>;
    fn maint_stage(&mut self, phase: i32, done: i32, total: i32);
    fn maint_skip_until(&mut self, reason: i32, xid: u64);
    fn post_compact_target(
        &mut self,
        target: &VacPartInfo,
        backpressure: bool,
    ) -> Result<bool, SiftError>;
    fn chain_after_compact(&mut self, merge_due: bool, backpressure: bool)
    -> Result<(), SiftError>;
    fn check_struct_pending_reclaim(&mut self) -> Result<bool, SiftError>;
    fn with_vac_read_guard<F, T>(&mut self, f: F) -> Result<T, SiftError>
    where
        F: FnOnce(&mut Self) -> Result<T, SiftError>;
}

/// Flushes due slabs for the claimed entries (`flush_slabs` in `maint.c`).
pub(crate) fn run_flush_slabs<H: MaintStepHost>(
    host: &mut H,
    budget: u64,
    progress: &mut bool,
) -> Result<i32, SiftError> {
    let entries = host.read_claim_entries()?;
    let n = entries.len() as i32;
    let mut wait_xid = 0u64;
    let mut r = SIFT_MSTEP_DONE;

    for (i, e) in entries.iter().enumerate() {
        let (state, head, wxid) = host.slab_due(e)?;
        if state == SIFT_SLAB_WAITING && wxid > wait_xid {
            wait_xid = wxid;
        }
        if state != SIFT_SLAB_DUE {
            continue;
        }
        host.maint_stage(SIFT_PHASE_SCAN, i as i32, n);
        if host.step_spent(budget)? {
            r = SIFT_MSTEP_MORE;
            break;
        }
        if host.slab_flush_at(e, head)? {
            *progress = true;
        } else {
            r = SIFT_MSTEP_MORE;
        }
        host.vacuum_delay_and_pace()?;
    }
    if host.step_spent(budget)? {
        return Ok(SIFT_MSTEP_MORE);
    }
    if r == SIFT_MSTEP_MORE && !*progress {
        return Ok(SIFT_MSTEP_BUSY);
    }
    if r == SIFT_MSTEP_DONE && wait_xid != 0 {
        host.maint_skip_until(SIFT_SKIP_SNAPSHOT_HELD, wait_xid);
        return Ok(SIFT_MSTEP_DEFERRED);
    }
    Ok(r)
}

/// Runs `compact_part_step` (`maint.c`).
pub(crate) fn run_compact_part_step<H: MaintStepHost>(
    host: &mut H,
    ctx: &MaintStepCtx,
    backpressure: bool,
    written: &mut u64,
    progress: &mut bool,
) -> Result<i32, SiftError> {
    if backpressure && ctx.tier >= SIFT_TIER_P2 {
        let fold_due = host.with_vac_read_guard(|h| {
            let entries = h.read_claim_entries()?;
            for e in &entries {
                if h.fold_pages(e)? >= SIFT_COL_DELTA_FOLD_MAX_PAGES {
                    return Ok(true);
                }
            }
            Ok(false)
        })?;
        if !fold_due {
            host.maint_skip(SIFT_SKIP_STORAGE_BACKPRESSURE);
            return Ok(SIFT_MSTEP_DEFERRED);
        }
    }
    if host.step_active_budget_exceeded(ctx.budget)? {
        host.maint_skip(SIFT_SKIP_BUDGET_EXHAUSTED);
        return Ok(SIFT_MSTEP_DEFERRED);
    }

    let mut target = VacPartInfo::default();
    let mut cursor = ctx.cursor;
    let wctx = CompactWalkCtx {
        claim_part_id: ctx.part_id,
        claim_kind: ctx.kind,
        claim_tier: ctx.tier,
        is_index: ctx.is_index,
        backpressure,
        keep_dead: ctx.keep_dead,
        worker_paced: ctx.worker_paced,
        l0_threshold: ctx.l0_threshold,
    };

    let (r, merge_due) = host.with_vac_read_guard(|h| {
        let step = run_compact_walk(h, &wctx, written, progress, &mut target, &mut cursor)?;
        let md = if target.part_id != 0 {
            h.post_compact_target(&target, backpressure)?
        } else {
            false
        };
        Ok((step, md))
    })?;

    if target.part_id != 0 {
        host.fsm_reclaim_maint()?;
        let bp_now = backpressure && host.quarantine_backpressure()?;
        host.chain_after_compact(merge_due, bp_now)?;
    }
    if cursor.active || cursor.compact != 0 || ctx.cursor.active || ctx.cursor.compact != 0 {
        let save = if r == SIFT_MSTEP_MORE || cursor.compact != 0 {
            cursor
        } else {
            VacMaintCursor::default()
        };
        host.set_cursor(&save)?;
    }
    Ok(r)
}

/// Runs the complete `sift_f2_maint_step` state machine (`maint.c`).
pub fn run_maint_step<H: MaintStepHost>(
    host: &mut H,
    ctx: &MaintStepCtx,
) -> Result<MaintStepOut, SiftError> {
    let mut written = 0u64;
    let mut progress = false;
    let mut standby_skipped = false;
    let mut r = SIFT_MSTEP_DONE;

    match ctx.kind {
        SIFT_MK_SLAB_FLUSH => {
            if !ctx.is_index || ctx.indisvalid {
                r = run_flush_slabs(host, ctx.budget, &mut progress)?;
            }
        }
        SIFT_MK_PEND_DEL_FOLD => {
            let entries = host.read_claim_entries()?;
            let n = entries.len() as i32;
            let is_p0 = ctx.tier == SIFT_TIER_P0;
            for (i, e) in entries.iter().enumerate() {
                if host.pend_del_ready(e, is_p0)? {
                    host.maint_stage(SIFT_PHASE_SCAN, i as i32, n);
                    if host.step_spent(ctx.budget)? {
                        r = SIFT_MSTEP_MORE;
                        break;
                    }
                    host.del_bulk_fold(e)?;
                    host.vacuum_delay_and_pace()?;
                }
            }
            if host.step_spent(ctx.budget)? {
                r = SIFT_MSTEP_MORE;
            }
            host.fsm_reclaim_maint()?;
            host.note_pend_del_parts()?;
            host.request_tail_if_due()?;
        }
        SIFT_MK_L0_SETTLE => {
            r = run_flush_slabs(host, ctx.budget, &mut progress)?;
            if r == SIFT_MSTEP_DONE {
                let bp = host.quarantine_backpressure()?;
                r = run_compact_part_step(host, ctx, bp, &mut written, &mut progress)?;
            }
        }
        SIFT_MK_COMPACT_PART | SIFT_MK_COMPACT_L2 => {
            let bp = host.quarantine_backpressure()?;
            r = run_compact_part_step(host, ctx, bp, &mut written, &mut progress)?;
        }
        SIFT_MK_MERGE_PART => {
            if host.quarantine_backpressure()? {
                host.maint_skip(SIFT_SKIP_STORAGE_BACKPRESSURE);
                r = SIFT_MSTEP_DEFERRED;
            } else {
                host.merge_neighbours()?;
                host.pace_pay()?;
                if !host.step_spent(ctx.budget)? {
                    host.pack_tails()?;
                }
                host.fsm_reclaim_maint()?;
                if host.step_spent(ctx.budget)? {
                    r = SIFT_MSTEP_MORE;
                }
            }
        }
        SIFT_MK_SCOPE_REFRESH => {
            if host.quarantine_backpressure()? {
                host.maint_skip(SIFT_SKIP_STORAGE_BACKPRESSURE);
                r = SIFT_MSTEP_DEFERRED;
            } else {
                if host.scope_refresh()? > 0 {
                    host.request_tail_if_due()?;
                }
                if host.step_spent(ctx.budget)? {
                    r = SIFT_MSTEP_MORE;
                }
            }
        }
        SIFT_MK_TAIL_SHRINK => {
            if host.has_pack_owners_compat()? {
                if host.standby_blocks_tail()? {
                    standby_skipped = true;
                } else {
                    if !ctx.cursor.active && !host.quarantine_backpressure()? {
                        host.pack_tails()?;
                    }
                    if ctx.is_index || ctx.vacuum_truncate {
                        let mut cur = ctx.cursor;
                        let (sb_skip, lock_skip, more) = host.shrink_tail(&mut cur)?;
                        if sb_skip {
                            standby_skipped = true;
                        } else {
                            if lock_skip {
                                if ctx.worker_paced {
                                    host.pacer_note_lock_yield()?;
                                }
                                r = SIFT_MSTEP_BUSY;
                            } else if more || host.step_spent(ctx.budget)? {
                                r = SIFT_MSTEP_MORE;
                            }
                            if cur.active || ctx.cursor.active {
                                host.set_cursor(&cur)?;
                            }
                        }
                    }
                }
            }
        }
        SIFT_MK_TRACK_SEAL | SIFT_MK_TRACK_PROBE => {
            host.maint_stage(SIFT_PHASE_TRACK_SEAL, 0, 1);
            r = host.track_seal_step(ctx.kind == SIFT_MK_TRACK_PROBE, ctx.enqueued_at)?;
            host.maint_stage(SIFT_PHASE_TRACK_SEAL, i32::from(r == SIFT_MSTEP_DONE), 1);
        }
        _ => {}
    }

    if r == SIFT_MSTEP_DONE && !standby_skipped && host.check_struct_pending_reclaim()? {
        r = SIFT_MSTEP_DEFERRED;
    }

    let cur_bytes = host.step_bytes()?;
    let note_ok = !standby_skipped
        && (r == SIFT_MSTEP_DONE || r == SIFT_MSTEP_MORE)
        && (written > 0
            || progress
            || (ctx.kind != SIFT_MK_SLAB_FLUSH && cur_bytes > ctx.started_bytes))
        && (!ctx.is_index || ctx.indisvalid);
    if standby_skipped {
        host.maint_skip(SIFT_SKIP_STANDBY_STREAM);
    }
    Ok(MaintStepOut {
        step: r,
        job_kind: maint_job_of(ctx.kind),
        standby_skipped,
        note_ok,
    })
}

/// Evaluates `sift_f2_maint_note_flushes` over all flushed partition entries (`maint.c`).
#[allow(clippy::too_many_arguments)]
pub fn run_note_flushes<FSettle, FLight, FDue, FReqUrg, FReqPlain>(
    entries: &[VacPartInfo],
    l0_threshold: u32,
    settle_min: u32,
    mut req_settle: FSettle,
    mut light_maybe: FLight,
    mut compact_due: FDue,
    mut req_urgent: FReqUrg,
    mut req_plain: FReqPlain,
) -> Result<bool, SiftError>
where
    FSettle: FnMut(usize) -> Result<(), SiftError>,
    FLight: FnMut(usize) -> Result<bool, SiftError>,
    FDue: FnMut(usize) -> Result<Option<(i32, u64)>, SiftError>,
    FReqUrg: FnMut(usize, i32, i32, u32, u64) -> Result<(), SiftError>,
    FReqPlain: FnMut(usize, i32) -> Result<(), SiftError>,
{
    let mut waits = false;
    for (i, e) in entries.iter().enumerate() {
        let d = eval_flush_note(e.l0_count, l0_threshold, settle_min);
        waits |= d.waits;
        if d.request_settle {
            req_settle(i)?;
        }
        if !light_maybe(i)? {
            continue;
        }
        let Some((kind, horizon)) = compact_due(i)? else {
            continue;
        };
        if d.urgent && kind == SIFT_MK_COMPACT_PART {
            req_urgent(i, kind, d.tier, d.urgency, horizon)?;
        } else {
            req_plain(i, kind)?;
        }
    }
    Ok(waits)
}
