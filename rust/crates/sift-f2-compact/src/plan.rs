//! LSM compaction planner (`plan.c` + `strays.h`): L0→L1→L2 level selection,
//! hot/cold & N-epoch bucket splitting, overlapping-range clustering, L1→L2
//! overlap attachment, zero-decode join planning, L2 tiered selection, and
//! Fenwick-tree stray host matching.

use std::collections::HashSet;

use sift_f2_manifest::{SIFT_PART_EXT_REMOTE, SiftPartDesc};
use sift_f2_part::packed::{SIFT_COMPACT_FLOOR_BYTES, is_part_consolidated, is_part_small};
use sift_f2_wire::page::payload_pages;
use sift_f2_wire::tags::SIFT_PART_FLAG_UNFROZEN;
use sift_host::SiftError;

use crate::epoch::{CompactCut, bounds_hold, epoch_of_part, part_aged};
use crate::strays::{
    EpochFilter, EpochItem, NoopPlanHooks, PartEpoch, PlanHooks, PlanPhase, Strays,
    attach_l2_overlaps, l2_dead_bytes_due, plan_overlap, strays_of,
};
use crate::tiered::{
    SIFT_COMPACT_SMALL_MIN, SIFT_HYBRID_PART_MAX_BYTES, SIFT_L2_TARGET_PARTS, SIFT_MAX_PART_LEVEL,
    dead_due, part_is_cold, part_plannable, pick_tiered,
};

const BLCKSZ_U64: u64 = 8192;

/// Compaction execution mode (`SiftCompactMode`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub enum CompactMode {
    #[default]
    Foreground,
    Autovacuum,
    Light,
    Background,
}

/// Compaction policy thresholds (`SiftCompactPolicy`).
#[derive(Copy, Clone, Debug, Default)]
pub struct CompactPolicy {
    /// The reloption: -1 unset, 0 rewrites by `dead_rewrite_pct` instead of `dead_scale`.
    pub l0_threshold: i32,
    pub dead_scale: f64,
    pub dead_rewrite_pct: u64,
}

/// Partition-level chain/context hints fed into [`plan_compact_chained`] (`SiftCompactChain`).
#[derive(Clone, Debug, Default)]
pub struct CompactChain {
    pub policy: CompactPolicy,
    pub fold_gens: Vec<u64>,
    pub dirty_time: u16,
    pub l0_crowded: bool,
    pub defer_l2_tiered: bool,
    pub rewrite_dead: bool,
    pub keep_dead: bool,
    pub mode: CompactMode,
    /// Allow L2 overlap reordering (`temp_file_limit < 0` in C).
    pub allow_overlap_reorder: bool,
}

/// One planned compaction group (`SiftCompactGroup`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CompactGroup {
    pub gens: Vec<u64>,
    pub output_bytes: u64,
    pub join: bool,
    pub drain_l1: bool,
    pub keep_level: bool,
}

/// Read-only view of part metadata shared between `sift-f2-compact` and FFI callers.
pub trait CompactPartView {
    fn nbytes(&self) -> u64;
    fn level(&self) -> u8;
    fn ext_flags(&self) -> u8;
    fn key_lo(&self) -> &[u8; 40];
    fn key_hi(&self) -> &[u8; 40];
    fn ndead(&self) -> u64;
    fn output_bytes(&self) -> u64;
    fn is_cold(&self) -> bool;
    fn l2_dead_due(&self) -> bool;
}

impl CompactPartView for SiftPartDesc {
    #[inline]
    fn nbytes(&self) -> u64 {
        self.nbytes
    }
    #[inline]
    fn level(&self) -> u8 {
        self.level
    }
    #[inline]
    fn ext_flags(&self) -> u8 {
        self.ext_flags
    }
    #[inline]
    fn key_lo(&self) -> &[u8; 40] {
        &self.key_lo
    }
    #[inline]
    fn key_hi(&self) -> &[u8; 40] {
        &self.key_hi
    }
    #[inline]
    fn ndead(&self) -> u64 {
        self.ndead
    }
    #[inline]
    fn output_bytes(&self) -> u64 {
        part_output_bytes(self)
    }
    #[inline]
    fn is_cold(&self) -> bool {
        part_is_cold(self)
    }
    #[inline]
    fn l2_dead_due(&self) -> bool {
        l2_dead_bytes_due(self)
    }
}

/// Fits smallest-first parts in `at` under `budget`, returning how many fit (`>= minimum`).
pub fn fit_smallest_generic<P: CompactPartView>(
    parts: &[P],
    at: &mut [usize],
    budget: u64,
    minimum: usize,
) -> usize {
    at.sort_by_key(|&i| parts[i].nbytes());
    let mut bytes = 0u64;
    let mut taken = 0usize;
    while taken < at.len()
        && (taken < minimum || bytes.saturating_add(parts[at[taken]].nbytes()) <= budget)
    {
        bytes = bytes.saturating_add(parts[at[taken]].nbytes());
        taken += 1;
    }
    taken
}

/// Greedy contiguous join-run length starting at `at[start]` within `(target, budget)`.
pub fn select_join_run<P: CompactPartView>(
    parts: &[P],
    at: &[usize],
    start: usize,
    target: u64,
    budget: u64,
) -> usize {
    let mut fit = 1usize;
    let mut input = parts[at[start]].nbytes();
    let mut output = parts[at[start]].output_bytes();
    while start + fit < at.len() && input < target {
        let next = &parts[at[start + fit]];
        let next_out = next.output_bytes();
        if input.saturating_add(next.nbytes()) > budget
            || output.saturating_add(next_out) > budget
            || parts[at[start + fit - 1]].key_hi() >= next.key_lo()
        {
            break;
        }
        input = input.saturating_add(next.nbytes());
        output = output.saturating_add(next_out);
        fit += 1;
    }
    fit
}

/// Orders part indices into epoch-sorted [`EpochItem`] slices.
pub fn order_epoch_items<P: CompactPartView>(parts: &[P], pe: &[PartEpoch]) -> Vec<EpochItem> {
    let mut items: Vec<EpochItem> = parts
        .iter()
        .enumerate()
        .map(|(i, p)| EpochItem {
            ep: if pe[i].pure { pe[i].ep } else { 0 },
            index: i,
            level: p.level(),
            cold: p.is_cold(),
            pure: pe[i].pure,
        })
        .collect();
    items.sort_by(|x, y| {
        x.cold
            .cmp(&y.cold)
            .then_with(|| y.pure.cmp(&x.pure))
            .then_with(|| x.ep.cmp(&y.ep))
            .then_with(|| x.level.cmp(&y.level))
            .then_with(|| x.index.cmp(&y.index))
    });
    items
}

/// One level-grouped bucket slice inside an epoch-ordered item list.
#[derive(Copy, Clone, Debug)]
pub struct EpochBucketSlice {
    pub first: usize,
    pub last: usize,
    pub l2_start: usize,
    pub l2_end: usize,
    pub level: u8,
    pub cold: bool,
    pub pure: bool,
    pub closed: bool,
}

/// Partitions epoch-ordered `items` into per-(epoch, level>0) [`EpochBucketSlice`]s.
pub fn build_epoch_buckets(
    items: &[EpochItem],
    mut on_epoch_end: impl FnMut(&[EpochItem], usize) -> usize,
) -> Vec<EpochBucketSlice> {
    let max_ep = items.iter().filter(|it| it.pure).map(|it| it.ep).max();
    let mut buckets = Vec::new();
    let mut start = 0usize;
    while start < items.len() {
        let end = on_epoch_end(items, start);
        let mut l2 = end;
        while l2 > start && items[l2 - 1].level == SIFT_MAX_PART_LEVEL {
            l2 -= 1;
        }
        let mut first = start;
        while first < end {
            let mut last = first + 1;
            while last < end && items[last].level == items[first].level {
                last += 1;
            }
            if items[first].level > 0 {
                let closed = max_ep.is_some_and(|m| items[first].pure && items[first].ep < m);
                buckets.push(EpochBucketSlice {
                    first,
                    last,
                    l2_start: l2,
                    l2_end: end,
                    level: items[first].level,
                    cold: items[first].cold,
                    pure: items[first].pure,
                    closed,
                });
            }
            first = last;
        }
        start = end;
    }
    buckets
}

/// Picks local part indices to compact for one epoch slice in `plan_compact_all`.
pub fn pick_all_epoch_group<P: CompactPartView>(
    parts: &[P],
    slice: &[EpochItem],
    pure: bool,
    budget: u64,
) -> Option<Vec<usize>> {
    let mut at: Vec<usize> = slice
        .iter()
        .map(|it| it.index)
        .filter(|&i| (parts[i].ext_flags() & SIFT_PART_EXT_REMOTE) == 0)
        .collect();
    let taken = fit_smallest_generic(parts, &mut at, budget, if pure { 2 } else { 1 });
    if taken > 1 || (taken == 1 && (!pure || parts[at[0]].ndead() > 0)) {
        at.truncate(taken);
        Some(at)
    } else {
        None
    }
}

/// Returns `true` when key ranges of `a` and `b` overlap (`sift_compact_parts_overlap`).
#[inline]
pub fn parts_overlap(a: &SiftPartDesc, b: &SiftPartDesc) -> bool {
    a.key_lo <= b.key_hi && b.key_lo <= a.key_hi
}

/// Returns `true` when `b` strictly follows `a` in key order, or both are unkeyed
/// (`sift_compact_part_follows`).
#[inline]
pub fn part_follows(a: &SiftPartDesc, b: &SiftPartDesc) -> bool {
    const UNKEYED: u16 = sift_f2_wire::tags::SIFT_PART_FLAG_UNKEYED as u16;
    (a.flags & b.flags & UNKEYED) != 0 || a.key_hi < b.key_lo
}

/// Returns generations of parts whose dead-row ratio meets `dead_rewrite_pct`
/// (`sift_compact_candidates`).
pub fn compact_candidates(parts: &[SiftPartDesc], dead_rewrite_pct: u64) -> Vec<u64> {
    parts
        .iter()
        .filter(|p| {
            p.nrows > 0
                && u128::from(p.ndead) * 100 >= u128::from(p.nrows) * u128::from(dead_rewrite_pct)
        })
        .map(|p| p.part_gen)
        .collect()
}

#[inline]
fn part_output_bytes(part: &SiftPartDesc) -> u64 {
    (1u64 + u64::from(part.dv_nblocks) + payload_pages(part.nbytes)) * BLCKSZ_U64
}

#[inline]
fn part_is_joinable(d: &SiftPartDesc, rewrites: bool) -> bool {
    d.level == SIFT_MAX_PART_LEVEL
        && (d.flags & (SIFT_PART_FLAG_UNFROZEN as u16)) == 0
        && d.nbytes < SIFT_COMPACT_FLOOR_BYTES
        && (rewrites || is_part_consolidated(u16::from(d.level), u32::from(d.flags)))
}

#[inline]
fn part_is_unsettled_small(d: &SiftPartDesc) -> bool {
    (d.flags & (SIFT_PART_FLAG_UNFROZEN as u16)) != 0
        && is_part_small(u16::from(d.level), u32::from(d.flags), d.nbytes)
}

pub(crate) fn fit_budget(
    parts: &[SiftPartDesc],
    idxs: &[usize],
    budget: u64,
    minimum: usize,
) -> usize {
    let mut bytes = 0u64;
    let mut taken = 0usize;
    while taken < idxs.len()
        && (taken < minimum || bytes.saturating_add(parts[idxs[taken]].nbytes) <= budget)
    {
        bytes = bytes.saturating_add(parts[idxs[taken]].nbytes);
        taken += 1;
    }
    taken
}

pub(crate) fn fit_smallest(
    parts: &[SiftPartDesc],
    idxs: &mut [usize],
    budget: u64,
    minimum: usize,
) -> usize {
    idxs.sort_by_key(|&i| parts[i].nbytes);
    fit_budget(parts, idxs, budget, minimum)
}

fn settled_bytes(parts: &[SiftPartDesc], cold: bool) -> u64 {
    parts
        .iter()
        .filter(|p| p.level > 0 && part_plannable(p, p.level, cold))
        .map(|p| p.nbytes)
        .sum()
}

pub(crate) fn add_group_ex(
    out: &mut Vec<CompactGroup>,
    parts: &[SiftPartDesc],
    idxs: &[usize],
    join: bool,
    keep_level: bool,
    strays: Option<&mut Strays>,
    hooks: &mut impl PlanHooks,
) -> usize {
    hooks.on_phase(PlanPhase::AddGroupEx);
    let mut bytes: u64 = idxs.iter().map(|&i| parts[i].nbytes).sum();
    let mut hosted = Vec::new();
    if let Some(sx) = strays {
        for &host in idxs {
            for j in sx.hosted_by[host].drain(..) {
                let rem = sx.budget.saturating_sub(bytes.min(sx.budget));
                if parts[j].nbytes <= rem {
                    bytes = bytes.saturating_add(parts[j].nbytes);
                    hosted.push(j);
                }
            }
        }
    }
    let is_join = join && hosted.is_empty();
    let mut gens = Vec::with_capacity(idxs.len() + hosted.len());
    let mut output_bytes = if is_join { 0 } else { bytes };
    for &i in idxs {
        gens.push(parts[i].part_gen);
        if is_join {
            output_bytes = output_bytes.saturating_add(part_output_bytes(&parts[i]));
        }
    }
    for j in hosted {
        gens.push(parts[j].part_gen);
    }
    out.push(CompactGroup {
        gens,
        output_bytes,
        join: is_join,
        drain_l1: false,
        keep_level,
    });
    out.len() - 1
}

#[allow(clippy::too_many_arguments)]
fn plan_join(
    out: &mut Vec<CompactGroup>,
    parts: &[SiftPartDesc],
    taken: &[bool],
    level: u8,
    cold: bool,
    mut strays: Option<&mut Strays>,
    budget: u64,
    ef: Option<&EpochFilter<'_>>,
    hooks: &mut impl PlanHooks,
) -> Result<bool, SiftError> {
    let rewrites = strays.is_some();
    let target = if rewrites {
        budget
    } else {
        SIFT_COMPACT_FLOOR_BYTES
    };
    let count = ef.map_or(parts.len(), |f| f.items.len());
    let mut idxs = Vec::new();
    for j in 0..count {
        let i = ef.map_or(j, |f| f.items[j].index);
        if !taken[i]
            && part_plannable(&parts[i], level, cold)
            && part_is_joinable(&parts[i], rewrites)
        {
            idxs.push(i);
        }
    }
    idxs.sort_by(|&a, &b| parts[a].key_lo.cmp(&parts[b].key_lo));
    let mut skipped = false;
    let mut i = 0usize;
    while i < idxs.len() {
        let fit = select_join_run(parts, &idxs, i, target, budget);
        if fit > 1 {
            if hooks.group_joinable(&idxs[i..i + fit])? {
                add_group_ex(
                    out,
                    parts,
                    &idxs[i..i + fit],
                    true,
                    false,
                    strays.as_deref_mut(),
                    hooks,
                );
            } else {
                skipped = true;
            }
        }
        i += fit;
    }
    Ok(skipped)
}

fn bucket_part_is_dead(
    part: &SiftPartDesc,
    mode: CompactMode,
    chain: Option<&CompactChain>,
    hooks: &impl PlanHooks,
) -> bool {
    let rewrite_dead = chain.is_some_and(|c| c.rewrite_dead);
    let pct = chain
        .map(|c| c.policy.dead_rewrite_pct)
        .filter(|&p| p > 0)
        .unwrap_or_else(|| hooks.dead_rewrite_pct());
    let due = match chain {
        Some(c) if c.policy.l0_threshold != 0 => {
            dead_due(part.ndead, part.nrows, c.policy.dead_scale)
        }
        _ => {
            part.nrows > 0
                && u128::from(part.ndead) * 100 >= u128::from(part.nrows) * u128::from(pct)
        }
    };
    (if rewrite_dead { part.ndead > 0 } else { due })
        && (mode == CompactMode::Foreground
            || part.level < SIFT_MAX_PART_LEVEL
            || !part_is_cold(part)
            || part.nbytes < SIFT_COMPACT_FLOOR_BYTES
            || l2_dead_bytes_due(part))
}

#[allow(clippy::too_many_arguments)]
fn plan_bucket(
    out: &mut Vec<CompactGroup>,
    parts: &[SiftPartDesc],
    budget: u64,
    cut: Option<&CompactCut>,
    chain: Option<&CompactChain>,
    fold_set: &HashSet<u64>,
    mut strays: Option<&mut Strays>,
    taken: &mut [bool],
    level: u8,
    cold: bool,
    ef: Option<&EpochFilter<'_>>,
    hooks: &mut impl PlanHooks,
) -> Result<(), SiftError> {
    let rewrites = strays.is_some();
    let keep_dead = chain.is_some_and(|c| c.keep_dead);
    let mode = chain.map_or(CompactMode::Foreground, |c| c.mode);
    let dead_only = ((mode == CompactMode::Autovacuum || mode == CompactMode::Light)
        && level == SIFT_MAX_PART_LEVEL)
        || (mode == CompactMode::Background && level == 0);
    let bhold = bounds_hold(cut, chain.map_or(0, |c| c.dirty_time));
    let allow_reorder = chain.is_none_or(|c| c.allow_overlap_reorder);

    if !rewrites
        && !dead_only
        && level == SIFT_MAX_PART_LEVEL
        && plan_overlap(
            out,
            parts,
            cold,
            budget,
            ef,
            Some(taken),
            allow_reorder,
            mode,
            hooks,
        )?
    {
        return Ok(());
    }

    let bucket_len = ef.map_or(parts.len(), |f| f.items.len());
    let mut count = 0u32;
    let mut small = 0usize;
    let mut level_bytes = 0u64;
    for j in 0..bucket_len {
        let i = ef.map_or(j, |f| f.items[j].index);
        if part_plannable(&parts[i], level, cold) {
            if level == 1
                || !is_part_consolidated(u16::from(parts[i].level), u32::from(parts[i].flags))
            {
                count += 1;
            }
            if rewrites {
                if part_is_unsettled_small(&parts[i]) {
                    small += 1;
                }
            } else if is_part_small(
                u16::from(parts[i].level),
                u32::from(parts[i].flags),
                parts[i].nbytes,
            ) {
                small += 1;
            }
            level_bytes = level_bytes.saturating_add(parts[i].nbytes);
        }
    }

    let all = if !dead_only {
        if level == 0 {
            !rewrites
                && hooks.l0_due(
                    count,
                    level_bytes,
                    settled_bytes(parts, cold),
                    chain.is_some_and(|c| c.l0_crowded),
                    chain.map_or(0, |c| c.policy.l0_threshold.max(0) as u32),
                )
        } else {
            level == 1 && (hooks.l1_due(count) || ef.is_some_and(|f| f.closed))
        }
    } else {
        false
    };
    if dead_only || level == 0 {
        small = 0;
    }

    let mut at = Vec::new();
    let mut rewrite: Option<usize> = None;
    for j in 0..bucket_len {
        let i = ef.map_or(j, |f| f.items[j].index);
        let p = &parts[i];
        if taken[i] || !part_plannable(p, level, cold) {
            continue;
        }
        let aged = cut.is_some_and(|c| part_aged(p, c, bhold));
        let needs_rewrite = (!rewrites
            && ((!keep_dead && bucket_part_is_dead(p, mode, chain, hooks))
                || (!dead_only && aged)
                || fold_set.contains(&p.part_gen)))
            || (!dead_only && ef.is_some_and(|f| f.pe[i].straddles));
        if needs_rewrite && rewrite.is_none_or(|rw| p.nbytes < parts[rw].nbytes) {
            rewrite = Some(i);
        }
        let take_small = small >= SIFT_COMPACT_SMALL_MIN
            && if rewrites {
                part_is_unsettled_small(p)
            } else {
                is_part_small(u16::from(p.level), u32::from(p.flags), p.nbytes)
            };
        if needs_rewrite
            || (all
                && (level == 1 || !is_part_consolidated(u16::from(p.level), u32::from(p.flags))))
            || take_small
        {
            taken[i] = true;
            at.push(i);
        }
    }

    if !at.is_empty() {
        if !rewrites && level == 1 {
            attach_l2_overlaps(
                out,
                parts,
                cold,
                taken,
                &mut at,
                budget,
                ef,
                rewrite,
                mode,
                all,
                strays.as_deref_mut(),
                hooks,
            )?;
        } else {
            let fit = fit_smallest(parts, &mut at, budget, 1);
            if fit > 0 {
                add_group_ex(
                    out,
                    parts,
                    &at[..fit],
                    false,
                    false,
                    strays.as_deref_mut(),
                    hooks,
                );
            }
        }
    }

    if !dead_only {
        let before_join = out.len();
        let join_skipped = plan_join(out, parts, taken, level, cold, strays, budget, ef, hooks)?;
        if !rewrites && level == SIFT_MAX_PART_LEVEL && out.len() == before_join && !join_skipped {
            // Small L2 consolidation when past target part count.
            let mut l2_small = Vec::new();
            let (mut bytes, mut output) = (0u64, 0u64);
            for j in 0..bucket_len {
                let i = ef.map_or(j, |f| f.items[j].index);
                let p = &parts[i];
                if !taken[i]
                    && part_plannable(p, SIFT_MAX_PART_LEVEL, cold)
                    && (p.flags & (SIFT_PART_FLAG_UNFROZEN as u16)) == 0
                {
                    l2_small.push(i);
                    bytes = bytes.saturating_add(p.nbytes);
                    output = output.saturating_add(part_output_bytes(p));
                }
            }
            if l2_small.len() > SIFT_L2_TARGET_PARTS
                && bytes < SIFT_COMPACT_FLOOR_BYTES
                && bytes <= budget
            {
                let gi = add_group_ex(out, parts, &l2_small, false, false, None, hooks);
                out[gi].output_bytes = output;
            }
        }
        if !rewrites
            && level == SIFT_MAX_PART_LEVEL
            && out.len() == before_join
            && chain.is_none_or(|c| !c.defer_l2_tiered)
        {
            let cands: Vec<usize> = (0..bucket_len)
                .map(|j| ef.map_or(j, |f| f.items[j].index))
                .filter(|&i| {
                    !taken[i]
                        && part_plannable(&parts[i], SIFT_MAX_PART_LEVEL, cold)
                        && (parts[i].flags & (SIFT_PART_FLAG_UNFROZEN as u16)) == 0
                        && parts[i].nbytes < SIFT_HYBRID_PART_MAX_BYTES
                })
                .collect();
            let picked = pick_tiered(parts, &cands, budget, taken);
            if picked.len() >= 2 {
                add_group_ex(out, parts, &picked, false, false, None, hooks);
            }
        }
    }
    Ok(())
}

fn epoch_ordered(parts: &[SiftPartDesc], pe: &[PartEpoch]) -> Vec<EpochItem> {
    order_epoch_items(parts, pe)
}

fn epoch_end(items: &[EpochItem], start: usize) -> usize {
    let mut end = start + 1;
    while end < items.len()
        && items[end].cold == items[start].cold
        && items[end].pure == items[start].pure
        && items[end].ep == items[start].ep
    {
        end += 1;
    }
    end
}

fn plan_groups(
    parts: &[SiftPartDesc],
    budget: u64,
    cut: Option<&CompactCut>,
    chain: Option<&CompactChain>,
    before_gens: Option<&HashSet<u64>>,
    hooks: &mut impl PlanHooks,
) -> Result<Vec<CompactGroup>, SiftError> {
    hooks.on_phase(PlanPhase::PlanGroups);
    let nparts = parts.len();
    if nparts == 0 {
        return Ok(Vec::new());
    }
    let mut maxlevel = parts.iter().map(|p| p.level).max().unwrap_or(0);
    let epoch_mode = cut.is_some_and(CompactCut::has_epochs);
    let bhold = bounds_hold(cut, chain.map_or(0, |c| c.dirty_time));
    let fold_set: HashSet<u64> = chain
        .map(|c| c.fold_gens.iter().copied().collect())
        .unwrap_or_default();

    let pe: Option<Vec<PartEpoch>> = cut.filter(|c| c.has_epochs()).map(|c| {
        let has_flag = if c.slot == 0 {
            sift_f2_manifest::SIFT_PART_FLAG_HAS_TIME0 as u16
        } else {
            sift_f2_manifest::SIFT_PART_FLAG_HAS_TIME1 as u16
        };
        parts
            .iter()
            .map(|p| {
                let ep = epoch_of_part(p, c, bhold);
                PartEpoch {
                    pure: ep.is_some(),
                    straddles: p.level > 0 && bhold && (p.flags & has_flag) != 0 && ep.is_none(),
                    ep: ep.unwrap_or(0),
                }
            })
            .collect()
    });

    if chain.is_some_and(|c| c.mode == CompactMode::Light) {
        maxlevel = maxlevel.min(1);
    }

    let items = if let Some(p) = pe.as_deref() {
        hooks.on_phase(PlanPhase::EpochOrdered);
        epoch_ordered(parts, p)
    } else {
        Vec::new()
    };
    let mut taken = vec![false; nparts];
    let mut strays =
        before_gens.map(|bg| strays_of(parts, bg, pe.as_deref(), budget, &mut taken, hooks));
    let mut out = Vec::new();

    let buckets = if epoch_mode {
        build_epoch_buckets(&items, |its, st| {
            hooks.on_phase(PlanPhase::EpochEnd);
            epoch_end(its, st)
        })
    } else {
        Vec::new()
    };

    let mut l1_end = 0usize;
    let is_light = chain.is_some_and(|c| c.mode == CompactMode::Light);
    for tier in 0..2 * (usize::from(maxlevel) + 1) {
        let level = if is_light {
            maxlevel - (tier / 2) as u8
        } else {
            (tier / 2) as u8
        };
        let cold = (tier % 2) == 1;
        if !epoch_mode || level == 0 {
            plan_bucket(
                &mut out,
                parts,
                budget,
                cut,
                chain,
                &fold_set,
                strays.as_mut(),
                &mut taken,
                level,
                cold,
                None,
                hooks,
            )?;
        } else if let Some(pe_slice) = pe.as_deref() {
            for b in &buckets {
                if b.level == level && b.cold == cold {
                    let ef = EpochFilter {
                        pe: pe_slice,
                        items: &items[b.first..b.last],
                        l2: &items[b.l2_start..b.l2_end],
                        closed: b.closed,
                    };
                    plan_bucket(
                        &mut out,
                        parts,
                        budget,
                        cut,
                        chain,
                        &fold_set,
                        strays.as_mut(),
                        &mut taken,
                        level,
                        cold,
                        Some(&ef),
                        hooks,
                    )?;
                }
            }
        }
        if level == 1 {
            l1_end = out.len();
        }
    }

    if is_light && out.len() == l1_end {
        for g in &mut out[..l1_end] {
            g.drain_l1 = false;
        }
    }

    if let Some(ref mut sx) = strays {
        hooks.on_phase(PlanPhase::PlanStrays);
        for host in 0..nparts {
            if !sx.hosted_by[host].is_empty() {
                add_group_ex(&mut out, parts, &[host], false, false, Some(sx), hooks);
            }
        }
    }
    Ok(out)
}

/// Plans LSM compaction groups using caller-supplied [`PlanHooks`].
pub fn plan_compact_with_hooks(
    parts: &[SiftPartDesc],
    before: Option<&[SiftPartDesc]>,
    budget: u64,
    cut: Option<&CompactCut>,
    chain: Option<&CompactChain>,
    hooks: &mut impl PlanHooks,
) -> Result<Vec<CompactGroup>, SiftError> {
    let before_gens: Option<HashSet<u64>> =
        before.map(|bf| bf.iter().map(|p| p.part_gen).collect());
    plan_groups(parts, budget, cut, chain, before_gens.as_ref(), hooks)
}

/// Plans forced full-merge groups across all local parts using [`PlanHooks`].
pub fn plan_compact_all_with_hooks(
    parts: &[SiftPartDesc],
    budget: u64,
    cut: Option<&CompactCut>,
    hooks: &mut impl PlanHooks,
) -> Result<Vec<CompactGroup>, SiftError> {
    let nparts = parts.len();
    if nparts == 0 {
        return Ok(Vec::new());
    }
    let epoch_cut = cut.filter(|c| c.has_epochs());
    let pe: Vec<PartEpoch> = parts
        .iter()
        .map(|p| match epoch_cut {
            None => PartEpoch {
                pure: true,
                straddles: false,
                ep: 0,
            },
            Some(c) => {
                let ep = epoch_of_part(p, c, true);
                PartEpoch {
                    pure: ep.is_some(),
                    straddles: false,
                    ep: ep.unwrap_or(0),
                }
            }
        })
        .collect();
    hooks.on_phase(PlanPhase::EpochOrdered);
    let items = epoch_ordered(parts, &pe);
    let mut out = Vec::new();
    let mut start = 0usize;
    while start < items.len() {
        hooks.on_phase(PlanPhase::EpochEnd);
        let end = epoch_end(&items, start);
        let pure = items[start].pure;
        let ef = EpochFilter {
            pe: &pe,
            items: &items[start..end],
            l2: &[],
            closed: false,
        };
        if pure
            && plan_overlap(
                &mut out,
                parts,
                items[start].cold,
                budget,
                Some(&ef),
                None,
                true,
                CompactMode::Foreground,
                hooks,
            )?
        {
            start = end;
            continue;
        }
        if let Some(picked) = pick_all_epoch_group(parts, &items[start..end], pure, budget) {
            add_group_ex(&mut out, parts, &picked, false, false, None, hooks);
        }
        start = end;
    }
    Ok(out)
}

/// Plans standard LSM compaction groups with a binary hot/cold cut (`sift_compact_plan`).
pub fn plan_compact(parts: &[SiftPartDesc], budget: u64, hot_cut: i64) -> Vec<CompactGroup> {
    let cut = CompactCut::hot_cut(hot_cut);
    plan_groups(parts, budget, Some(&cut), None, None, &mut NoopPlanHooks).unwrap_or_default()
}

/// Plans LSM compaction groups with an explicit [`CompactCut`] (`sift_compact_plan_cut`).
pub fn plan_compact_cut(
    parts: &[SiftPartDesc],
    budget: u64,
    cut: Option<&CompactCut>,
) -> Vec<CompactGroup> {
    plan_groups(parts, budget, cut, None, None, &mut NoopPlanHooks).unwrap_or_default()
}

/// Plans LSM compaction groups with chain hints (`sift_compact_plan_chained_cut`).
pub fn plan_compact_chained(
    parts: &[SiftPartDesc],
    budget: u64,
    cut: Option<&CompactCut>,
    chain: &CompactChain,
) -> Vec<CompactGroup> {
    plan_groups(parts, budget, cut, Some(chain), None, &mut NoopPlanHooks).unwrap_or_default()
}

/// Plans post-VACUUM rewrites + stray adoption (`sift_compact_plan_rewrites_cut`).
pub fn plan_compact_rewrites(
    parts: &[SiftPartDesc],
    before: &[SiftPartDesc],
    budget: u64,
    cut: Option<&CompactCut>,
) -> Vec<CompactGroup> {
    let before_gens: HashSet<u64> = before.iter().map(|p| p.part_gen).collect();
    plan_groups(
        parts,
        budget,
        cut,
        None,
        Some(&before_gens),
        &mut NoopPlanHooks,
    )
    .unwrap_or_default()
}

/// Plans forced full-merge groups across all local parts per tier/epoch (`sift_compact_plan_all_cut`).
pub fn plan_compact_all(
    parts: &[SiftPartDesc],
    budget: u64,
    cut: Option<&CompactCut>,
) -> Vec<CompactGroup> {
    plan_compact_all_with_hooks(parts, budget, cut, &mut NoopPlanHooks).unwrap_or_default()
}
