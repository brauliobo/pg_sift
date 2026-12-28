//! Safe Rust orchestration state machines for background maintenance (`maint.c`)
//! and foreground/autovacuum runs (`run.c`).

pub(crate) use crate::compact_exec::SIFT_COMPACT_PURGE_DEAD;
use sift_host::SiftError;

use crate::tiered::{SIFT_COMPACT_L0_FANOUT, SIFT_COMPACT_L0_MAX};
use crate::vacuum::{SIFT_COMPACT_FOLD_DELTA, SIFT_COMPACT_REWRITE_DEAD, SIFT_COMPACT_SETTLE_L0};
use crate::visit::CompactVisit;

pub const SIFT_MSTEP_DONE: i32 = 0;
pub const SIFT_MSTEP_MORE: i32 = 1;
pub const SIFT_MSTEP_BUSY: i32 = 2;
pub const SIFT_MSTEP_DEFERRED: i32 = 3;

pub(crate) const SIFT_TIER_P0: i32 = 0;
pub(crate) const SIFT_TIER_P1: i32 = 1;
pub(crate) const SIFT_TIER_P2: i32 = 2;
pub(crate) const SIFT_MAINT_TIER_DEFAULT: i32 = -1;

pub const SIFT_MK_SLAB_FLUSH: i32 = 1;
pub const SIFT_MK_PEND_DEL_FOLD: i32 = 2;
pub const SIFT_MK_COMPACT_PART: i32 = 3;
pub const SIFT_MK_SCOPE_REFRESH: i32 = 4;
pub const SIFT_MK_MERGE_PART: i32 = 7;
pub const SIFT_MK_TAIL_SHRINK: i32 = 8;
pub(crate) const SIFT_MK_TRACK_SEAL: i32 = 9;
pub const SIFT_MK_COMPACT_L2: i32 = 11;
pub(crate) const SIFT_MK_TRACK_PROBE: i32 = 12;
pub const SIFT_MK_L0_SETTLE: i32 = 13;

pub(crate) const SIFT_JOB_PROMOTE: i32 = 1;
pub use sift_abi::engine::JOB_MERGE as SIFT_JOB_MERGE;
pub(crate) const SIFT_JOB_VACUUM: i32 = 4;
pub(crate) const SIFT_JOB_TRACK: i32 = 5;
pub(crate) const SIFT_JOB_ROLLUP: i32 = 6;

pub(crate) const SIFT_SKIP_NONE: i32 = 0;
pub(crate) const SIFT_SKIP_LOCK_BUSY: i32 = 1;
pub(crate) const SIFT_SKIP_PACER_OLTP: i32 = 2;
pub(crate) const SIFT_SKIP_UNSETTLED_DV: i32 = 3;
pub(crate) const SIFT_SKIP_STANDBY_STREAM: i32 = 8;
pub(crate) const SIFT_SKIP_STORAGE_BACKPRESSURE: i32 = 10;
pub(crate) const SIFT_SKIP_SNAPSHOT_HELD: i32 = 12;
pub(crate) const SIFT_SKIP_BUDGET_EXHAUSTED: i32 = 17;

pub(crate) const SIFT_COMPACT_TRY_JOIN: i32 = 0;
pub(crate) const SIFT_COMPACT_JOIN_ONLY: i32 = 1;

pub(crate) const SIFT_COMPACT_FAIL_UNSETTLED_DV: i32 = 2;

pub(crate) const SIFT_COMPACT_FOREGROUND: i32 = 0;
pub(crate) const SIFT_COMPACT_AUTOVACUUM: i32 = 1;

pub const SIFT_F2_VACUUM_MAINTAIN: i32 = 1;
pub const SIFT_F2_VACUUM_FULL: i32 = 2;
pub(crate) const SIFT_F2_VACUUM_MERGE_ALL: i32 = 3;

pub const SIFT_SLAB_ABSENT: i32 = 0;
pub const SIFT_SLAB_WAITING: i32 = 1;
pub const SIFT_SLAB_DUE: i32 = 2;

pub const SIFT_COL_DELTA_FOLD_MAX_PAGES: u32 = 16;
pub(crate) const SIFT_COL_DELTA_HIGH_FOLD_PAGES: u32 = 64;
pub(crate) const SIFT_FSM_PIN_MIN_BLOCKS: u64 = 32;
pub(crate) const SIFT_TAIL_RELOCATE_PCT: u64 = 10;
pub use sift_abi::pg::BLCKSZ;

/// Combines two maintenance step outcomes keeping the higher-priority retry (`later_of`).
#[inline]
pub const fn maint_later_of(a: i32, b: i32) -> i32 {
    if a == SIFT_MSTEP_MORE || b == SIFT_MSTEP_MORE {
        return SIFT_MSTEP_MORE;
    }
    if a == SIFT_MSTEP_BUSY || b == SIFT_MSTEP_BUSY {
        return SIFT_MSTEP_BUSY;
    }
    if a == SIFT_MSTEP_DEFERRED { a } else { b }
}

/// Maps `SiftMaintKind` to its metapage `SiftJob` (`job_of` in `maint.c`).
#[inline]
pub const fn maint_job_of(kind: i32) -> i32 {
    match kind {
        SIFT_MK_SLAB_FLUSH => SIFT_JOB_PROMOTE,
        SIFT_MK_SCOPE_REFRESH => SIFT_JOB_ROLLUP,
        SIFT_MK_TRACK_SEAL | SIFT_MK_TRACK_PROBE => SIFT_JOB_TRACK,
        SIFT_MK_PEND_DEL_FOLD | SIFT_MK_TAIL_SHRINK => SIFT_JOB_VACUUM,
        _ => SIFT_JOB_MERGE,
    }
}

/// Resolves `dead_scale` and `l0_threshold` for a relation (`sift_f2_compact_policy`).
#[inline]
pub fn resolve_compact_policy(
    raw_l0_threshold: i32,
    raw_dead_scale: f64,
    store_dead_rewrite_pct: i32,
    guc_dead_rewrite_pct: i32,
) -> (i32, f64) {
    let pct = if store_dead_rewrite_pct > 0 {
        store_dead_rewrite_pct
    } else {
        guc_dead_rewrite_pct
    };
    let dead_scale = if raw_dead_scale < 0.0 {
        f64::from(pct) / 100.0
    } else {
        raw_dead_scale
    };
    (raw_l0_threshold, dead_scale)
}

/// Summary of a partition entry for maintenance walk / flush / vacuum orchestration.
#[derive(Copy, Clone, Debug)]
pub struct VacPartInfo {
    pub part_id: u64,
    pub key_lo: [u8; 40],
    pub key_hi: [u8; 40],
    pub nparts: u32,
    pub l0_count: u32,
    pub total_rows: u64,
    pub total_dead: u64,
    pub flags: u16,
    pub l0_slab_blk: u32,
    pub pend_del_blk: u32,
}

impl Default for VacPartInfo {
    fn default() -> Self {
        Self {
            part_id: 0,
            key_lo: [0; 40],
            key_hi: [0; 40],
            nparts: 0,
            l0_count: 0,
            total_rows: 0,
            total_dead: 0,
            flags: 0,
            l0_slab_blk: 0,
            pend_del_blk: 0,
        }
    }
}

/// Mirror of `SiftMaintCursor` state for `compact_walk`.
#[derive(Copy, Clone, Debug)]
pub struct VacMaintCursor {
    pub key_lo: [u8; 40],
    pub retry: i32,
    pub active: bool,
    pub rewind: bool,
    pub compact: u8,
    pub compact_part: u64,
}

impl Default for VacMaintCursor {
    fn default() -> Self {
        Self {
            key_lo: [0; 40],
            retry: 0,
            active: false,
            rewind: false,
            compact: 0,
            compact_part: 0,
        }
    }
}

/// Inputs for `run_compact_walk`.
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct CompactWalkCtx {
    pub claim_part_id: u64,
    pub claim_kind: i32,
    pub claim_tier: i32,
    pub is_index: bool,
    pub backpressure: bool,
    pub keep_dead: bool,
    pub worker_paced: bool,
    pub l0_threshold: u32,
}

/// Host abstraction for `compact_walk` (`maint.c`).
pub trait CompactWalkHost {
    fn visit(&mut self, _visit: CompactVisit) {}
    fn read_batch(&mut self, whole: bool, key_lo: &[u8; 40])
    -> Result<Vec<VacPartInfo>, SiftError>;
    fn find_fresh(
        &mut self,
        part_id: u64,
        key_lo: &[u8; 40],
    ) -> Result<Option<VacPartInfo>, SiftError>;
    fn settle_due(&mut self, e: &VacPartInfo) -> Result<bool, SiftError>;
    fn fold_pages(&mut self, e: &VacPartInfo) -> Result<u32, SiftError>;
    fn partition_dead_due(&mut self, e: &VacPartInfo) -> Result<bool, SiftError>;
    fn single_dead_l0(&mut self, e: &VacPartInfo) -> Result<bool, SiftError>;
    fn l0_crowded(&mut self) -> Result<bool, SiftError>;
    fn pacer_defer_p2(&mut self) -> Result<bool, SiftError>;
    fn maint_stage_scan(&mut self, idx: i32, total: i32);
    fn maint_skip(&mut self, reason: i32);
    fn fold_high_cd(&mut self, e: &VacPartInfo) -> Result<(i32, u64, bool), SiftError>;
    fn compact_partition(
        &mut self,
        e: &VacPartInfo,
        compact_flags: u8,
        written: &mut u64,
    ) -> Result<(i32, bool), SiftError>;
    fn request_tier(&mut self, kind: i32, tier: i32, e: &VacPartInfo) -> Result<bool, SiftError>;
}

/// Executes `compact_walk` over either one claimed partition or leaf-by-leaf across the manifest.
pub(crate) fn run_compact_walk<H: CompactWalkHost>(
    host: &mut H,
    ctx: &CompactWalkCtx,
    written: &mut u64,
    progress: &mut bool,
    target: &mut VacPartInfo,
    cursor: &mut VacMaintCursor,
) -> Result<i32, SiftError> {
    host.visit(CompactVisit::CompactWalk);
    let whole = ctx.claim_part_id == 0;
    let settle = ctx.claim_kind == SIFT_MK_L0_SETTLE;

    loop {
        let entries = host.read_batch(whole, &cursor.key_lo)?;
        let n = entries.len();
        for (i, orig_e) in entries.iter().enumerate() {
            let e = if whole {
                match host.find_fresh(orig_e.part_id, &orig_e.key_lo)? {
                    Some(fresh) => fresh,
                    None => continue,
                }
            } else {
                *orig_e
            };
            if e.nparts == 0 || (settle && !host.settle_due(&e)?) {
                continue;
            }
            host.maint_stage_scan(i as i32, n as i32);
            let before = *written;
            let mut compact = if cursor.compact_part == e.part_id {
                cursor.compact
            } else {
                0
            };
            if settle {
                compact |= SIFT_COMPACT_SETTLE_L0;
            }
            let cdpages = host.fold_pages(&e)?;
            if !ctx.is_index {
                if cdpages > 0 {
                    compact |= SIFT_COMPACT_FOLD_DELTA;
                }
                if !ctx.keep_dead && host.partition_dead_due(&e)? {
                    compact |= SIFT_COMPACT_REWRITE_DEAD;
                }
            }
            let pressed = ctx.backpressure
                && ctx.claim_tier >= SIFT_TIER_P2
                && cdpages >= SIFT_COL_DELTA_FOLD_MAX_PAGES;
            let (mut step, mut here) = if (ctx.claim_kind == SIFT_MK_COMPACT_PART
                && cdpages >= SIFT_COL_DELTA_HIGH_FOLD_PAGES)
                || pressed
            {
                let (st, cd_w, h) = host.fold_high_cd(&e)?;
                if cd_w > 0 || h {
                    (SIFT_MSTEP_MORE, true)
                } else {
                    (st, h)
                }
            } else if ctx.claim_tier == SIFT_TIER_P1
                && ctx.worker_paced
                && e.l0_count < ctx.l0_threshold
                && !(!ctx.keep_dead && host.single_dead_l0(&e)?)
                && !(e.l0_count >= 2 && host.l0_crowded()?)
                && host.pacer_defer_p2()?
            {
                host.maint_skip(SIFT_SKIP_PACER_OLTP);
                (SIFT_MSTEP_DEFERRED, false)
            } else {
                host.compact_partition(&e, compact, written)?
            };

            *progress |= here;
            if *written > before || here {
                *target = e;
            }
            if whole && compact != 0 && (step == SIFT_MSTEP_DEFERRED || step == SIFT_MSTEP_BUSY) {
                if host.request_tier(ctx.claim_kind, ctx.claim_tier, &e)? {
                    step = SIFT_MSTEP_DONE;
                }
                compact = 0;
            }
            if step != SIFT_MSTEP_DONE && compact != 0 {
                cursor.compact = compact;
                cursor.compact_part = e.part_id;
                cursor.key_lo = e.key_lo;
                cursor.active = whole;
                return Ok(step);
            }
            cursor.compact = 0;
            cursor.compact_part = 0;
            if cursor.rewind {
                *cursor = VacMaintCursor::default();
                return Ok(SIFT_MSTEP_MORE);
            }
            if step != SIFT_MSTEP_MORE {
                cursor.retry = maint_later_of(cursor.retry, step);
            }
            if step == SIFT_MSTEP_MORE || (whole && target.part_id != 0 && e.key_hi[0] != 0) {
                if whole {
                    cursor.key_lo = if step == SIFT_MSTEP_MORE {
                        e.key_lo
                    } else {
                        e.key_hi
                    };
                    cursor.active = true;
                }
                return Ok(SIFT_MSTEP_MORE);
            }
            let _ = &mut here;
        }
        if whole && let Some(last) = entries.last() {
            cursor.key_lo = last.key_hi;
        }
        if !whole || cursor.key_lo[0] == 0 {
            break;
        }
    }
    if cursor.rewind {
        *cursor = VacMaintCursor::default();
        return Ok(SIFT_MSTEP_MORE);
    }
    cursor.compact = 0;
    Ok(cursor.retry)
}

/// Summary of one planned compaction group for `run_vac_compact_partition`.
#[derive(Copy, Clone, Debug, Default)]
pub struct VacGroupSummary {
    pub index: usize,
    pub n: i32,
    pub output_bytes: u64,
    pub is_join: bool,
    pub keep_level: bool,
    pub runs_in_mode: bool,
    pub drains_l0: bool,
    pub is_l0_group: bool,
}

/// Inputs to `run_vac_compact_partition` (`sift_f2_vac_compact_partition` in `run.c`).
#[derive(Copy, Clone, Debug, Default)]
pub struct VacCompactPartCtx {
    pub l0_count: u32,
    pub l0_max: u32,
    pub mode: i32,
    pub compact_flags: u8,
    pub all: bool,
    pub l0_only: bool,
    pub keep_dead: bool,
    pub paced: bool,
    pub paced_tier: i32,
    pub is_autovac: bool,
    pub budget: u64,
    pub spent: u64,
    pub output_budget: u64,
    pub horizon_u64: u64,
}

/// Host abstraction for `run_vac_compact_partition`.
pub trait VacCompactPartHost {
    fn quarantine_bp_for(&mut self, blocks: u64) -> Result<bool, SiftError>;
    fn pacer_should_yield(&mut self, tier: i32) -> Result<bool, SiftError>;
    fn can_rewrite(&mut self, output_bytes: u64, nparts: i32) -> Result<bool, SiftError>;
    fn maint_skip(&mut self, reason: i32);
    fn maint_skip_until(&mut self, reason: i32, xid: u64);
    fn maint_stage_write(&mut self, idx: i32, total: i32);
    fn compact_group(
        &mut self,
        group_idx: usize,
        action: i32,
        keep_level: bool,
        progress: &mut bool,
    ) -> Result<(bool, u64, i32), SiftError>;
    fn post_group_cleanup(&mut self, bytes_out: u64);
    fn check_post_more_and_l2(
        &mut self,
        progress: bool,
        written: u64,
    ) -> Result<(bool, bool), SiftError>;
    fn request_l2(&mut self) -> Result<(), SiftError>;
}

/// Executes the planned groups loop of `sift_f2_vac_compact_partition` (`run.c`).
pub fn run_vac_compact_partition<H: VacCompactPartHost>(
    host: &mut H,
    ctx: &VacCompactPartCtx,
    groups: &[VacGroupSummary],
    written: &mut u64,
    progress: &mut bool,
) -> Result<i32, SiftError> {
    let mut r = SIFT_MSTEP_DONE;
    let rewrite =
        if !ctx.keep_dead && (ctx.all || (ctx.compact_flags & SIFT_COMPACT_REWRITE_DEAD) != 0) {
            SIFT_COMPACT_PURGE_DEAD
        } else {
            SIFT_COMPACT_TRY_JOIN
        };
    let mut saw_unsettled = false;
    let mut saw_lock_busy = false;
    let ngroups = groups.len();

    for (k, g) in groups.iter().enumerate() {
        let action = if g.is_join {
            SIFT_COMPACT_JOIN_ONLY
        } else {
            rewrite
        };
        let allowed = if ctx.l0_only {
            g.drains_l0
        } else {
            g.runs_in_mode
        };
        if !allowed {
            if ctx.l0_only && ctx.paced && r == SIFT_MSTEP_DONE {
                host.maint_skip(SIFT_SKIP_STORAGE_BACKPRESSURE);
                r = SIFT_MSTEP_DEFERRED;
            }
            continue;
        }
        if !ctx.all
            && !ctx.l0_only
            && !ctx.is_autovac
            && ctx.l0_count < ctx.l0_max
            && host.quarantine_bp_for(g.output_bytes.div_ceil(BLCKSZ as u64))?
        {
            if ctx.paced && r == SIFT_MSTEP_DONE {
                host.maint_skip(SIFT_SKIP_STORAGE_BACKPRESSURE);
            }
            if r == SIFT_MSTEP_DONE {
                r = SIFT_MSTEP_DEFERRED;
            }
            continue;
        }
        if *written >= ctx.budget
            || (ctx.paced && *written > 0 && host.pacer_should_yield(ctx.paced_tier)?)
        {
            return Ok(SIFT_MSTEP_MORE);
        }
        if !host.can_rewrite(g.output_bytes, g.n)? {
            return Ok(
                if !ctx.paced
                    || *written > 0
                    || *progress
                    || (ctx.spent > 0 && g.output_bytes <= ctx.output_budget)
                {
                    SIFT_MSTEP_MORE
                } else if r == SIFT_MSTEP_DONE {
                    SIFT_MSTEP_DEFERRED
                } else {
                    r
                },
            );
        }
        host.maint_stage_write(k as i32, ngroups as i32);
        let (mut ok, mut bytes_out, mut fail_reason) =
            host.compact_group(g.index, action, g.keep_level, progress)?;
        if !ok
            && fail_reason == SIFT_COMPACT_FAIL_UNSETTLED_DV
            && action == SIFT_COMPACT_PURGE_DEAD
            && !g.is_join
            && g.n >= SIFT_COMPACT_L0_FANOUT as i32
            && g.is_l0_group
        {
            let res2 =
                host.compact_group(g.index, SIFT_COMPACT_TRY_JOIN, g.keep_level, progress)?;
            ok = res2.0;
            bytes_out = res2.1;
            fail_reason = res2.2;
        }
        if !ok {
            if fail_reason == SIFT_COMPACT_FAIL_UNSETTLED_DV {
                saw_unsettled = true;
            } else {
                saw_lock_busy = true;
            }
        }
        *written = written.saturating_add(bytes_out);
        host.post_group_cleanup(bytes_out);
    }

    if *progress {
        if ctx.paced {
            host.maint_skip(SIFT_SKIP_NONE);
        }
        r = SIFT_MSTEP_DONE;
    } else if saw_lock_busy {
        if ctx.paced {
            host.maint_skip(SIFT_SKIP_LOCK_BUSY);
        }
        r = SIFT_MSTEP_BUSY;
    } else if saw_unsettled {
        if ctx.paced {
            host.maint_skip_until(SIFT_SKIP_UNSETTLED_DV, ctx.horizon_u64);
        }
        r = if ctx.l0_count >= SIFT_COMPACT_L0_FANOUT {
            SIFT_MSTEP_BUSY
        } else {
            SIFT_MSTEP_DEFERRED
        };
    }

    if r == SIFT_MSTEP_DONE && ctx.paced {
        let (has_more, has_l2) = host.check_post_more_and_l2(*progress, *written)?;
        if has_more {
            r = SIFT_MSTEP_MORE;
        } else if has_l2 {
            host.request_l2()?;
        }
    }
    Ok(r)
}

/// Evaluates the clean-index fast path predicate (`clean_maint_fast_path` in `run.c`).
#[derive(Copy, Clone, Debug, Default)]
pub struct CleanStampCheck {
    pub manifest_version: u64,
    pub next_gen: u64,
    pub scope_dir_gen: u64,
    pub tier_dir_gen: u64,
    pub state_flags: u32,
    pub npartitions: u32,
    pub high_water: u32,
    pub total_dead: u64,
    pub jrnl_blk: u32,
    pub failures_consec: u32,
    pub nblocks: u32,
    pub quarantine_blocks: u64,
    pub struct_pending_blocks: u64,
    pub meta_free: u32,
    pub reusable_blocks: u64,
    pub cut_at: i64,
}

#[derive(Debug)]
pub struct CleanStampMatchesArgs<'a0> {
    pub live: &'a0 CleanStampCheck,
    pub clean_manifest_version: u64,
    pub clean_next_gen: u64,
    pub clean_scope_dir_gen: u64,
    pub clean_tier_dir_gen: u64,
    pub clean_state_flags: u32,
    pub clean_npartitions: u32,
    pub clean_high_water: u32,
    pub clean_meta_free: u32,
    pub clean_reusable_blocks: u64,
    pub clean_hot_cut: i64,
    pub clean_has_hot_parts: bool,
    pub invalid_blk: u32,
}
/// Compares live metapage + FSM state against a cached clean stamp.
pub fn clean_stamp_matches(
    CleanStampMatchesArgs {
        live,
        clean_manifest_version,
        clean_next_gen,
        clean_scope_dir_gen,
        clean_tier_dir_gen,
        clean_state_flags,
        clean_npartitions,
        clean_high_water,
        clean_meta_free,
        clean_reusable_blocks,
        clean_hot_cut,
        clean_has_hot_parts,
        invalid_blk,
    }: CleanStampMatchesArgs<'_>,
) -> bool {
    live.manifest_version == clean_manifest_version
        && live.next_gen == clean_next_gen
        && live.scope_dir_gen == clean_scope_dir_gen
        && live.tier_dir_gen == clean_tier_dir_gen
        && live.state_flags == clean_state_flags
        && live.npartitions == clean_npartitions
        && live.high_water == clean_high_water
        && live.total_dead == 0
        && live.jrnl_blk == invalid_blk
        && live.failures_consec == 0
        && !(clean_has_hot_parts && live.cut_at != clean_hot_cut)
        && live.nblocks <= live.high_water
        && live.quarantine_blocks == 0
        && live.struct_pending_blocks == 0
        && live.meta_free == clean_meta_free
        && live.reusable_blocks == clean_reusable_blocks
}

#[derive(Debug)]
pub struct VacTailRelocDecisionArgs {
    pub mode: i32,
    pub quarantine_released: bool,
    pub reclaimed_before: u64,
    pub reusable: u64,
    pub high_water: u32,
    pub tuples_removed: f64,
    pub meta_before_dead: u64,
    pub cd_written: u64,
    pub written: u64,
    pub has_l0_count_flag: bool,
    pub total_l0: u64,
}
/// Evaluates whether tail relocation should run in `sift_f2_vacuum_run_step` (`run.c`).
pub fn vac_tail_reloc_decision(
    VacTailRelocDecisionArgs {
        mode,
        quarantine_released,
        reclaimed_before,
        reusable,
        high_water,
        tuples_removed,
        meta_before_dead,
        cd_written,
        written,
        has_l0_count_flag,
        total_l0,
    }: VacTailRelocDecisionArgs,
) -> (bool, bool) {
    let bloated = quarantine_released
        || (reusable >= SIFT_FSM_PIN_MIN_BLOCKS
            && reusable.saturating_mul(100)
                >= u64::from(high_water).saturating_mul(SIFT_TAIL_RELOCATE_PCT));
    let append_work = mode == SIFT_F2_VACUUM_MAINTAIN
        && tuples_removed == 0.0
        && meta_before_dead == 0
        && !bloated
        && cd_written == 0
        && (written > 0 || (has_l0_count_flag && total_l0 > 0));
    let skip_cur = mode == SIFT_F2_VACUUM_MAINTAIN
        && !quarantine_released
        && cd_written == 0
        && !(reclaimed_before > 0
            && reusable >= SIFT_FSM_PIN_MIN_BLOCKS
            && reusable.saturating_mul(5) >= u64::from(high_water));
    (!append_work, skip_cur)
}

/// Evaluates `sift_f2_maint_note_flushes` per-partition decision (`maint.c`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct FlushNoteDecision {
    pub request_settle: bool,
    pub waits: bool,
    pub urgent: bool,
    pub tier: i32,
    pub urgency: u32,
}

pub const fn eval_flush_note(
    l0_count: u32,
    l0_threshold: u32,
    settle_min: u32,
) -> FlushNoteDecision {
    let urgent = l0_count > l0_threshold;
    let tier = if l0_count >= SIFT_COMPACT_L0_MAX {
        SIFT_TIER_P0
    } else {
        SIFT_MAINT_TIER_DEFAULT
    };
    FlushNoteDecision {
        request_settle: l0_count >= settle_min,
        waits: !urgent && l0_count > 0,
        urgent,
        tier,
        urgency: 1000 + l0_count,
    }
}
