//! Safe scheduling and idle-tail relocation planning replacing algorithmic C logic
//! in `src/col/f2/derived/schedule.c` and `src/col/f2/derived/idle_tail.c`.

use std::collections::HashSet;

use sift_f2_wire::caps::SiftDerivedState;

use crate::record::INVALID_BLOCK_NUMBER;

pub use sift_abi::format::SIFT_GRANULE_ROWS;
pub use sift_abi::format::SIFT_PART_FLAG_UNFROZEN;

pub const SIFT_PT_DATA: u16 = 4;
pub const SIFT_PT_PARTHDR: u16 = 34;
pub const SIFT_PT_EXTLIST: u16 = 35;
pub const SIFT_PT_PACKED_PART: u16 = 43;
pub const SIFT_PT_FSM_SLABS: u16 = 48;
pub const SIFT_PT_DERIVED_LINK: u16 = 50;

// ---------------------------------------------------------------------------
// 1. Derived Schedule (`src/col/f2/derived/schedule.c`)
// ---------------------------------------------------------------------------

/// Comparator for `(src_gen, granule)` ordering of `SiftDerivedRecord`s (`record_order`).
#[inline]
pub fn record_order_cmp(ak: u64, gran_a: u32, bk: u64, gran_b: u32) -> i32 {
    match ak.cmp(&bk).then_with(|| gran_a.cmp(&gran_b)) {
        core::cmp::Ordering::Less => -1,
        core::cmp::Ordering::Equal => 0,
        core::cmp::Ordering::Greater => 1,
    }
}

/// Disposition returned by [`schedule_visit_part`] for one source part descriptor.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ScheduleVisitAction {
    /// Skip this level-0 unfrozen/small part.
    Skip = 0,
    /// Step byte limit reached before visiting this part; stop manifest walk.
    StopLimit = 1,
    /// Pass 1: counted as splittable (no DV).
    CountSplit = 2,
    /// Pass 1: whole part (has DV or `ng == 0`); put into `whole` bsort using `sort_key`.
    CountWhole = 3,
    /// Pass 2 (dispatch): splittable part ready to enqueue via `assign_split`.
    DispatchSplit = 4,
    /// Pass 2 (dispatch): non-splittable part (already dispatched via `whole`).
    DispatchSkip = 5,
}

/// Running state of `visit_parts` in `schedule.c`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ScheduleVisitState {
    pub limit: u64,
    pub consumed: u64,
    pub split: u64,
    pub rows: u64,
    pub last: u64,
    pub visits: u64,
    pub total: u64,
    pub nparts: i32,
    pub unordered: bool,
    pub dispatch: bool,
}

/// Outcome of visiting one source part in `visit_parts`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ScheduleVisitResult {
    pub action: ScheduleVisitAction,
    pub sort_key: u64,
}

/// Evaluates whether a level-0 descriptor is skipped before opening its header.
#[inline]
pub const fn schedule_skip_level0(level: u8, nrows: u64, flags: u32) -> bool {
    level == 0 && !(nrows >= SIFT_GRANULE_ROWS as u64 && (flags & SIFT_PART_FLAG_UNFROZEN) == 0)
}

/// Advances [`ScheduleVisitState`] for one non-skipped source part (`visit_parts`).
#[allow(clippy::too_many_arguments)]
pub fn schedule_visit_part(
    st: &mut ScheduleVisitState,
    part_gen: u64,
    nrows: u64,
    nbytes: u64,
    ngranules: u32,
    dv_blk: u32,
) -> ScheduleVisitResult {
    if st.consumed >= st.limit {
        return ScheduleVisitResult {
            action: ScheduleVisitAction::StopLimit,
            sort_key: 0,
        };
    }
    let split = ngranules > 0 && dv_blk == INVALID_BLOCK_NUMBER;
    st.consumed = st.consumed.saturating_add(nbytes);
    st.visits = st.visits.saturating_add(1);
    if !st.dispatch {
        st.nparts += 1;
        st.rows = st.rows.saturating_add(nrows);
        st.total = st.total.saturating_add(u64::from(ngranules.max(1)));
        st.unordered |= part_gen <= st.last;
        st.last = part_gen;
        if split {
            st.split = st.split.saturating_add(u64::from(ngranules));
            ScheduleVisitResult {
                action: ScheduleVisitAction::CountSplit,
                sort_key: 0,
            }
        } else {
            let sort_key = (u64::from(u32::MAX - ngranules) << 32) | u64::from(st.nparts as u32);
            ScheduleVisitResult {
                action: ScheduleVisitAction::CountWhole,
                sort_key,
            }
        }
    } else if split {
        ScheduleVisitResult {
            action: ScheduleVisitAction::DispatchSplit,
            sort_key: 0,
        }
    } else {
        ScheduleVisitResult {
            action: ScheduleVisitAction::DispatchSkip,
            sort_key: 0,
        }
    }
}

/// Planned execution parameters for `sift_derived_schedule` + `run_schedule`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ScheduleRunPlan {
    pub scheduled: bool,
    pub derived_state: u8,
    pub workers: i32,
    pub use_sort: bool,
}

/// Computes whether the schedule runs, its target `derived_state`, parallel worker count,
/// and whether output uses block-sort (`sift_derived_schedule` & `run_schedule`).
#[allow(clippy::too_many_arguments)]
pub fn plan_schedule_run(
    nparts: i32,
    split: u64,
    planned: i32,
    more: bool,
    locked: bool,
    in_parallel: bool,
    unordered: bool,
    has_whole: bool,
) -> ScheduleRunPlan {
    let parallel_range = nparts == 1 && split > 1 && planned > 0;
    let scheduled = more || (nparts > 0 && !parallel_range);
    let derived_state = if more {
        SiftDerivedState::Building as u8
    } else {
        SiftDerivedState::Ready as u8
    };
    let split_clamped = split.min(i32::MAX as u64) as i32;
    let useful = (nparts - 1).max(split_clamped - 1);
    let workers = if locked || in_parallel {
        0
    } else {
        planned.min(useful).max(0)
    };
    ScheduleRunPlan {
        scheduled,
        derived_state,
        workers,
        use_sort: unordered || has_whole,
    }
}

/// Enqueues claim slot `slot_idx` onto `owner`'s singly-linked list in `heads`/`tails`/`nexts`
/// (`assign` in `schedule.c`). Returns `true` when the claim window reaches `cap` and must flush.
pub fn enqueue_claim_slot(
    heads: &mut [i32],
    tails: &mut [i32],
    nexts: &mut [i32],
    owner: usize,
    slot_idx: usize,
    cap: usize,
) -> bool {
    nexts[slot_idx] = -1;
    if heads[owner] < 0 {
        heads[owner] = slot_idx as i32;
    } else {
        let prev_tail = tails[owner] as usize;
        nexts[prev_tail] = slot_idx as i32;
    }
    tails[owner] = slot_idx as i32;
    slot_idx + 1 >= cap
}

/// Clamped refresh telemetry fields (`sift_derived_report_telemetry`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ClampedTelemetry {
    pub candidate_granules: u32,
    pub decoded_granules: u32,
    pub defer_reasons: u16,
}

#[inline]
pub const fn clamp_refresh_telemetry(
    candidate_granules: u64,
    decoded_granules: u64,
    plan_defer_reasons: u16,
    extra_defer_reasons: u16,
) -> ClampedTelemetry {
    let cg = if candidate_granules > u32::MAX as u64 {
        u32::MAX
    } else {
        candidate_granules as u32
    };
    let dg = if decoded_granules > u32::MAX as u64 {
        u32::MAX
    } else {
        decoded_granules as u32
    };
    ClampedTelemetry {
        candidate_granules: cg,
        decoded_granules: dg,
        defer_reasons: plan_defer_reasons | extra_defer_reasons,
    }
}

// ---------------------------------------------------------------------------
// 2. Idle Tail Relocation (`src/col/f2/derived/idle_tail.c`)
// ---------------------------------------------------------------------------

/// Checks whether a part touches blocks at or above `cut`
/// (`sift_derived_part_touches_tail` in `idle_tail.c`).
#[inline]
pub fn part_touches_tail(
    header_blk: u32,
    stream_tail_blocks: u64,
    extlist_pages: &[u32],
    cut: u32,
) -> bool {
    header_blk >= cut || stream_tail_blocks > 0 || extlist_pages.iter().any(|&p| p >= cut)
}

/// Filters candidate tail parts touching `cut`, returning kept indices and
/// `(want_data, want_meta)` totals (`filter_tail_parts` in `idle_tail.c`).
pub fn filter_tail_parts_plan(
    touches: &[bool],
    want_blocks: &[u64],
    extlist_counts: &[u32],
    dir_meta: u32,
) -> (Vec<usize>, u64, u32) {
    let n = touches
        .len()
        .min(want_blocks.len())
        .min(extlist_counts.len());
    let mut kept = Vec::with_capacity(n);
    let mut want_data = 0u64;
    let mut want_meta = dir_meta;
    for i in 0..n {
        if !touches[i] {
            continue;
        }
        kept.push(i);
        want_data = want_data.saturating_add(want_blocks[i]);
        want_meta = want_meta.saturating_add(1u32.saturating_add(extlist_counts[i]));
    }
    (kept, want_data, want_meta)
}

/// Precheck gate in `sift_derived_tail_cut` (`idle_tail.c`).
#[allow(clippy::too_many_arguments)]
#[inline]
pub const fn tail_cut_precheck(
    available: u64,
    eff_hw: u32,
    nblocks: u32,
    has_top: bool,
    min_blocks: u64,
    shrink_free_pct: u64,
    pieces_pct: u64,
) -> bool {
    if eff_hw == 0 || eff_hw > nblocks || available < min_blocks {
        return false;
    }
    let pct = if has_top { shrink_free_pct } else { pieces_pct };
    available.saturating_mul(100) >= (eff_hw as u64).saturating_mul(pct)
}

/// Computes `span_cut` in `sift_derived_move_idle_tail`.
#[inline]
pub const fn compute_span_cut(hw: u32, reusable: u64, min_blocks: u64, move_blocks: u64) -> u32 {
    if reusable < min_blocks {
        return hw;
    }
    let cap = if reusable < move_blocks {
        reusable
    } else {
        move_blocks
    };
    let take = if cap < hw as u64 { cap } else { hw as u64 };
    hw - (take as u32)
}

/// Evaluates whether `blocks` meets the minimum block count and percentage threshold
/// (`derived_reclaim_at_pct` in `idle_tail.c`).
#[inline]
pub const fn reclaim_pct_due(blocks: u64, nblocks: u32, min_blocks: u64, pct: u64) -> bool {
    blocks >= min_blocks && blocks.saturating_mul(100) >= (nblocks as u64).saturating_mul(pct)
}

/// Per-part metadata collected for idle-tail candidate classification.
#[derive(Copy, Clone, Debug, Default)]
pub struct IdleTailPartMeta {
    pub part_gen: u64,
    pub hi_block: u32,
    pub is_immovable: bool,
    pub is_live_part: bool,
}

/// Outcome of classifying candidate parts touching `[cut, hw)` (`sift_derived_move_idle_tail`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct IdleTailCandidatePlan {
    pub cut: u32,
    pub kept_indices: Vec<usize>,
}

/// Applies immovable-part cut raising and single-live-part fast-path selection
/// (`sift_derived_move_idle_tail` lines 286–339). Returns `None` if an immovable
/// part leaves fewer than `min_blocks` reclaimable blocks.
pub fn plan_idle_tail_candidates(
    parts: &[IdleTailPartMeta],
    live_part_tail_blocks: u64,
    initial_cut: u32,
    hw: u32,
    min_blocks: u32,
) -> Option<IdleTailCandidatePlan> {
    let mut immovable_hi = 0u32;
    let mut other_hi = 0u32;
    let mut kept = Vec::with_capacity(parts.len());
    let mut live_idx: Option<usize> = None;

    for (i, p) in parts.iter().enumerate() {
        if p.is_immovable {
            immovable_hi = immovable_hi.max(p.hi_block);
            continue;
        }
        if p.is_live_part {
            live_idx = Some(i);
        } else {
            other_hi = other_hi.max(p.hi_block);
        }
        kept.push(i);
    }

    let mut cut = initial_cut;
    if immovable_hi > cut {
        if immovable_hi >= hw || hw - immovable_hi < min_blocks {
            return None;
        }
        cut = immovable_hi;
    }

    if let Some(li) = live_idx
        && live_part_tail_blocks > 0
        && other_hi < hw
        && hw - other_hi >= min_blocks
    {
        kept.clear();
        kept.push(li);
    }

    Some(IdleTailCandidatePlan {
        cut,
        kept_indices: kept,
    })
}

/// Budget admissibility check for one relocation attempt (`sift_derived_move_idle_tail`).
#[allow(clippy::too_many_arguments)]
#[inline]
pub const fn tail_attempt_budget_ok(
    want_meta: u32,
    meta_slab: u32,
    hw: u32,
    cut: u32,
    min_blocks: u32,
    want_data: u64,
    reusable: u64,
) -> bool {
    want_meta <= meta_slab
        && hw >= cut
        && (hw - cut) >= min_blocks
        && want_data <= reusable
        && want_data <= (hw - cut) as u64
}

/// Estimated page-write cost of one tail relocation attempt.
#[inline]
pub const fn tail_attempt_write_pages(want_data: u64, nparts: i32, dir_meta: u32) -> u64 {
    let np = if nparts > 0 { nparts as u64 } else { 0 };
    want_data
        .saturating_add(np)
        .saturating_add(5)
        .saturating_add(6u64.saturating_mul(dir_meta as u64))
}

/// Classification of the page at `hw - 1` (`live_tail_part` in `idle_tail.c`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum LiveTailPageAction {
    /// Skipped (blocked by `skip_gen_from`) or nothing matches.
    None = 0,
    /// Page belongs to the derived ledger directory (`*tail_dir = true`).
    TailDir = 1,
    /// Page belongs to ledger record at `record_idx`; verify opened part owns `hw - 1`.
    CheckRecord = 2,
    /// Fallback: check `sift_fsm_is_meta_block(index, hw - 1)`.
    CheckMetaBlock = 3,
}

/// Classifies the tail page `(ptype, gen)` at `hw - 1` against `dir_blocks` and
/// `record_derived_gens` (`live_tail_part` in `idle_tail.c`).
pub fn classify_live_tail_page(
    ptype: u16,
    page_gen: u64,
    skip_gen_from: u64,
    hw: u32,
    dir_blocks: &[u32],
    record_derived_gens: &[u64],
) -> (LiveTailPageAction, usize) {
    if skip_gen_from != 0 && (ptype == SIFT_PT_DERIVED_LINK || page_gen >= skip_gen_from) {
        return (LiveTailPageAction::None, 0);
    }
    let last_blk = hw.saturating_sub(1);
    if ptype == SIFT_PT_DERIVED_LINK && dir_blocks.contains(&last_blk) {
        return (LiveTailPageAction::TailDir, 0);
    }
    if (ptype == SIFT_PT_DATA || ptype == SIFT_PT_PARTHDR || ptype == SIFT_PT_EXTLIST)
        && page_gen != 0
        && let Some(idx) = record_derived_gens.iter().position(|&g| g == page_gen)
    {
        return (LiveTailPageAction::CheckRecord, idx);
    }
    if ptype != SIFT_PT_PACKED_PART && ptype != SIFT_PT_FSM_SLABS {
        return (LiveTailPageAction::CheckMetaBlock, 0);
    }
    (LiveTailPageAction::None, 0)
}

/// Checks whether an opened part owns the tail page `(ptype, hw)` (`live_tail_part`).
#[inline]
pub fn live_tail_part_owns_hw(
    ptype: u16,
    hw: u32,
    is_packed: bool,
    is_remote: bool,
    stream_hi: u32,
    header_blk: u32,
    extlist_pages: &[u32],
) -> bool {
    if is_packed || is_remote {
        return false;
    }
    let last_blk = hw.saturating_sub(1);
    if ptype == SIFT_PT_DATA {
        stream_hi == hw
    } else if ptype == SIFT_PT_PARTHDR {
        header_blk == last_blk
    } else {
        extlist_pages.contains(&last_blk)
    }
}

/// Precheck result for `derived_tail_pinned` (`idle_tail.c`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TailPinnedPrecheck {
    pub already_pinned: bool,
    /// Deduplicated record indices whose parts must be opened and checked against `cut`.
    pub check_indices: Vec<usize>,
}

/// Checks `derived_state`, `dir_blocks`, and `record_headers` against `cut`, and
/// deduplicates `record_derived_gens` to minimize part opens (`derived_tail_pinned`).
pub fn precheck_tail_pinned(
    derived_state: u8,
    dir_blocks: &[u32],
    record_derived_gens: &[u64],
    record_headers: &[u32],
    cut: u32,
) -> TailPinnedPrecheck {
    if derived_state != SiftDerivedState::Ready as u8 || dir_blocks.iter().any(|&b| b >= cut) {
        return TailPinnedPrecheck {
            already_pinned: true,
            check_indices: Vec::new(),
        };
    }
    let n = record_derived_gens.len().min(record_headers.len());
    let mut seen = HashSet::with_capacity(n.min(32));
    let mut check = Vec::new();
    for i in 0..n {
        let g = record_derived_gens[i];
        if g == 0 || !seen.insert(g) {
            continue;
        }
        if record_headers[i] >= cut {
            return TailPinnedPrecheck {
                already_pinned: true,
                check_indices: Vec::new(),
            };
        }
        check.push(i);
    }
    TailPinnedPrecheck {
        already_pinned: false,
        check_indices: check,
    }
}
