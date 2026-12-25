//! Fenwick-tree stray host matching for post-VACUUM rewrite compaction
//! matching `src/col/f2/compact/strays.h`.

use std::collections::HashSet;

use sift_f2_manifest::{SIFT_PART_EXT_REMOTE, SiftPartDesc};
use sift_f2_part::packed::is_part_consolidated;
use sift_f2_wire::tags::SIFT_PART_FLAG_UNFROZEN;
use sift_host::SiftError;

use crate::plan::{
    CompactGroup, CompactMode, CompactPartView, add_group_ex, fit_budget, fit_smallest,
    fit_smallest_generic, parts_overlap,
};
use crate::tiered::{
    DEFAULT_DEAD_REWRITE_PCT, SIFT_COMPACT_L2_BG_SHARE, SIFT_COMPACT_L2_DEAD_BYTES,
    SIFT_COMPACT_L2_SHARE, SIFT_COMPACT_STRAY_BYTES, SIFT_MAX_PART_LEVEL, l0_due, l1_due,
    part_plannable,
};

/// Diagnostic phase checkpoints visited during compaction planning.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum PlanPhase {
    PlanGroups,
    EpochOrdered,
    EpochEnd,
    StraysOf,
    MatchHosts,
    PlanStrays,
    AddGroupEx,
    PlanOverlap,
    AttachL2,
}

/// Optional host callbacks plugged into [`crate::plan::plan_compact_with_hooks`]
/// and [`crate::plan::plan_compact_all_with_hooks`].
pub trait PlanHooks {
    fn has_ranges(&self) -> bool {
        false
    }

    fn ranges_overlap(&mut self, _a: usize, _b: usize, _pruning: bool) -> Result<bool, SiftError> {
        Ok(true)
    }

    fn group_joinable(&mut self, _idxs: &[usize]) -> Result<bool, SiftError> {
        Ok(true)
    }

    fn l0_due(&self, count: u32, bytes: u64, settled: u64, crowded: bool, threshold: u32) -> bool {
        l0_due(count, bytes, settled, crowded, threshold)
    }

    fn l1_due(&self, count: u32) -> bool {
        l1_due(count)
    }

    fn allow_overlap_reorder(&self) -> bool {
        true
    }

    fn dead_rewrite_pct(&self) -> u64 {
        DEFAULT_DEAD_REWRITE_PCT
    }

    fn on_phase(&mut self, _phase: PlanPhase) {}
}

/// Default no-op [`PlanHooks`] used by pure-Rust compaction planner entrypoints.
#[derive(Copy, Clone, Debug, Default)]
pub struct NoopPlanHooks;

impl PlanHooks for NoopPlanHooks {}

#[derive(Copy, Clone, Debug, Default)]
pub struct PartEpoch {
    pub pure: bool,
    pub straddles: bool,
    pub ep: i64,
}

#[derive(Copy, Clone, Debug)]
pub struct EpochItem {
    pub ep: i64,
    pub index: usize,
    pub level: u8,
    pub cold: bool,
    pub pure: bool,
}

pub(crate) struct EpochFilter<'a> {
    pub pe: &'a [PartEpoch],
    pub items: &'a [EpochItem],
    pub l2: &'a [EpochItem],
    pub closed: bool,
}

pub(crate) struct Strays {
    pub budget: u64,
    pub hosted_by: Vec<Vec<usize>>,
}

#[derive(Copy, Clone, Debug)]
pub struct Endpoint {
    pub part_idx: usize,
    pub epoch: i64,
    pub rank: usize,
    pub is_host: bool,
}

fn smaller_host_generic<P: CompactPartView>(
    parts: &[P],
    a: Option<usize>,
    b: Option<usize>,
) -> Option<usize> {
    match (a, b) {
        (None, x) | (x, None) => x,
        (Some(ai), Some(bi)) => {
            if parts[ai].nbytes() == parts[bi].nbytes() {
                Some(ai.min(bi))
            } else if parts[ai].nbytes() < parts[bi].nbytes() {
                Some(ai)
            } else {
                Some(bi)
            }
        }
    }
}

/// Fenwick-tree sweep matching non-host stray parts against smallest enclosing host parts.
pub fn match_hosts_sweep<P: CompactPartView>(
    parts: &[P],
    v: &mut [Endpoint],
    best: &mut [Option<usize>],
) {
    v.sort_by(|x, y| {
        parts[x.part_idx]
            .is_cold()
            .cmp(&parts[y.part_idx].is_cold())
            .then_with(|| x.epoch.cmp(&y.epoch))
            .then_with(|| parts[y.part_idx].key_hi().cmp(parts[x.part_idx].key_hi()))
            .then_with(|| y.is_host.cmp(&x.is_host))
    });
    let mut start = 0usize;
    while start < v.len() {
        let mut end = start;
        let ep0 = v[start].epoch;
        let cold0 = parts[v[start].part_idx].is_cold();
        while end < v.len() && v[end].epoch == ep0 && parts[v[end].part_idx].is_cold() == cold0 {
            v[end].rank = end - start + 1;
            end += 1;
        }
        let span = end - start;
        let mut tree: Vec<Option<usize>> = vec![None; span];
        v[start..end].sort_by(|x, y| {
            parts[x.part_idx]
                .key_lo()
                .cmp(parts[y.part_idx].key_lo())
                .then_with(|| y.is_host.cmp(&x.is_host))
        });
        for item in &v[start..end] {
            let idx = item.part_idx;
            if item.is_host {
                let mut j = item.rank;
                while j <= span {
                    tree[j - 1] = smaller_host_generic(parts, tree[j - 1], Some(idx));
                    j += j & j.wrapping_neg();
                }
            } else {
                let mut j = item.rank;
                while j > 0 {
                    best[idx] = smaller_host_generic(parts, best[idx], tree[j - 1]);
                    j -= j & j.wrapping_neg();
                }
            }
        }
        start = end;
    }
}

/// Classifies an L1+L2 overlapping component, returning `true` when L2s must be deferred.
pub fn component_defers_l2<P: CompactPartView>(
    parts: &[P],
    comp: &[usize],
    cold: bool,
    foreground: bool,
    light: bool,
    budget: u64,
    share: u64,
) -> bool {
    let mut l1_bytes = 0u64;
    let mut l2_bytes = 0u64;
    let mut protected = false;
    let mut nl2 = 0usize;
    for &k in comp {
        if parts[k].level() == 1 {
            l1_bytes = l1_bytes.saturating_add(parts[k].nbytes());
        } else {
            nl2 += 1;
            l2_bytes = l2_bytes.saturating_add(parts[k].nbytes());
            if cold && !foreground && !parts[k].l2_dead_due() {
                protected = true;
            }
        }
    }
    nl2 > 0
        && (protected
            || light
            || l1_bytes.saturating_add(l2_bytes) > budget
            || l2_bytes > l1_bytes.saturating_mul(share))
}

/// Selects kept L1 parts for fallback compaction (`Some((indices, is_multi))`).
pub fn resolve_kept_l1<P: CompactPartView>(
    parts: &[P],
    kept: &mut [usize],
    taken: &mut [bool],
    budget: u64,
    rewrite_kept: bool,
    rewrite: Option<usize>,
) -> Option<(Vec<usize>, bool)> {
    if kept.is_empty() {
        return None;
    }
    let fit = fit_smallest_generic(parts, kept, budget, 1);
    if fit >= 2 {
        for &k in &kept[fit..] {
            taken[k] = false;
        }
        Some((kept[..fit].to_vec(), true))
    } else {
        for &k in kept.iter() {
            taken[k] = false;
        }
        if rewrite_kept && let Some(rw) = rewrite {
            taken[rw] = true;
            Some((vec![rw], false))
        } else {
            None
        }
    }
}

fn match_hosts(parts: &[SiftPartDesc], v: &mut [Endpoint], best: &mut [Option<usize>]) {
    match_hosts_sweep(parts, v, best);
}

pub(crate) fn strays_of(
    parts: &[SiftPartDesc],
    before_gens: &HashSet<u64>,
    pe: Option<&[PartEpoch]>,
    budget: u64,
    taken: &mut [bool],
    hooks: &mut impl PlanHooks,
) -> Strays {
    hooks.on_phase(PlanPhase::StraysOf);
    let n = parts.len();
    let mut best: Vec<Option<usize>> = vec![None; n];
    let passes = if pe.is_some() { 3usize } else { 1usize };

    for pass in 0..passes {
        let mut v = Vec::new();
        for (i, d) in parts.iter().enumerate() {
            let is_host = d.nbytes >= SIFT_COMPACT_STRAY_BYTES;
            let pure = pe.is_none_or(|p| p[i].pure);
            let include = match pass {
                0 => pure,
                1 => {
                    if is_host {
                        !pure
                    } else {
                        pure
                    }
                }
                _ => is_host || !pure,
            };
            if !include {
                continue;
            }
            if is_host {
                if d.level != SIFT_MAX_PART_LEVEL || (d.ext_flags & SIFT_PART_EXT_REMOTE) != 0 {
                    continue;
                }
            } else if d.level == 0
                || is_part_consolidated(u16::from(d.level), u32::from(d.flags))
                || (d.flags & (SIFT_PART_FLAG_UNFROZEN as u16)) != 0
                || (d.ext_flags & SIFT_PART_EXT_REMOTE) != 0
                || !before_gens.contains(&d.part_gen)
            {
                continue;
            }
            let ep = if pass == 0 {
                pe.map_or(0, |p| p[i].ep)
            } else {
                0
            };
            v.push(Endpoint {
                part_idx: i,
                epoch: ep,
                rank: 0,
                is_host,
            });
        }
        hooks.on_phase(PlanPhase::MatchHosts);
        match_hosts(parts, &mut v, &mut best);
    }

    let mut hosted_by = vec![Vec::new(); n];
    for i in (0..n).rev() {
        if let Some(host) = best[i]
            && parts[host].nbytes.saturating_add(parts[i].nbytes) <= budget
        {
            taken[i] = true;
            hosted_by[host].push(i);
        }
    }
    Strays { budget, hosted_by }
}

// ---------------------------------------------------------------------------
// Overlapping-range clustering & L1->L2 interval-tree overlap attachment
// ---------------------------------------------------------------------------

#[inline]
fn part_keyed(p: &SiftPartDesc) -> bool {
    const UNKEYED: u16 = sift_f2_wire::tags::SIFT_PART_FLAG_UNKEYED as u16;
    const UNFROZEN: u16 = SIFT_PART_FLAG_UNFROZEN as u16;
    (p.flags & UNKEYED) == 0 && (p.flags & UNFROZEN) == 0
}

#[inline]
fn has_key_range(d: &SiftPartDesc) -> bool {
    d.level == SIFT_MAX_PART_LEVEL && d.key_lo[0] != 0
}

#[inline]
pub(crate) fn l2_dead_bytes_due(part: &SiftPartDesc) -> bool {
    part.ndead > 0
        && (part.nbytes as f64) * (part.ndead as f64)
            >= (SIFT_COMPACT_L2_DEAD_BYTES as f64) * (part.nrows as f64)
}

fn component_end(parts: &[SiftPartDesc], idxs: &[usize], start: usize) -> usize {
    let mut hi = &parts[idxs[start]].key_hi;
    let mut end = start + 1;
    while end < idxs.len() && &parts[idxs[end]].key_lo <= hi {
        if &parts[idxs[end]].key_hi > hi {
            hi = &parts[idxs[end]].key_hi;
        }
        end += 1;
    }
    end
}

fn should_reorder_sorted(parts: &[SiftPartDesc], starts: &[usize]) -> bool {
    let mut ends: Vec<usize> = starts.to_vec();
    ends.sort_by(|&a, &b| parts[a].key_hi.cmp(&parts[b].key_hi));
    let mut expired = 0usize;
    let mut depth = 0u64;
    for (i, &si) in starts.iter().enumerate() {
        while expired < i && parts[ends[expired]].key_hi < parts[si].key_lo {
            expired += 1;
        }
        depth += (i + 1 - expired) as u64;
    }
    depth >= (starts.len() as u64) * 4
}

fn index_ends<'a>(
    parts: &'a [SiftPartDesc],
    idxs: &[usize],
    ends: &mut [&'a [u8; 40]],
    lo: usize,
    hi: usize,
) -> &'a [u8; 40] {
    let mid = lo + (hi - lo) / 2;
    let mut end = &parts[idxs[mid]].key_hi;
    if lo < mid {
        let left = index_ends(parts, idxs, ends, lo, mid);
        if left > end {
            end = left;
        }
    }
    if mid + 1 < hi {
        let right = index_ends(parts, idxs, ends, mid + 1, hi);
        if right > end {
            end = right;
        }
    }
    ends[mid] = end;
    end
}

#[allow(clippy::too_many_arguments)]
fn overlaps_group(
    parts: &[SiftPartDesc],
    cand_idx: usize,
    idxs: &[usize],
    ends: &[&[u8; 40]],
    lo: usize,
    hi: usize,
    hooks: &mut impl PlanHooks,
) -> Result<bool, SiftError> {
    if lo == hi {
        return Ok(false);
    }
    let cand = &parts[cand_idx];
    let mid = lo + (hi - lo) / 2;
    if parts[idxs[lo]].key_lo > cand.key_hi || ends[mid] < &cand.key_lo {
        return Ok(false);
    }
    if parts_overlap(cand, &parts[idxs[mid]])
        && (!hooks.has_ranges() || hooks.ranges_overlap(cand_idx, idxs[mid], false)?)
    {
        return Ok(true);
    }
    if overlaps_group(parts, cand_idx, idxs, ends, lo, mid, hooks)? {
        return Ok(true);
    }
    overlaps_group(parts, cand_idx, idxs, ends, mid + 1, hi, hooks)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn plan_overlap(
    out: &mut Vec<CompactGroup>,
    parts: &[SiftPartDesc],
    cold: bool,
    budget: u64,
    ef: Option<&EpochFilter<'_>>,
    taken: Option<&[bool]>,
    allow_reorder: bool,
    mode: CompactMode,
    hooks: &mut impl PlanHooks,
) -> Result<bool, SiftError> {
    hooks.on_phase(PlanPhase::PlanOverlap);
    if !allow_reorder || !hooks.allow_overlap_reorder() {
        return Ok(false);
    }
    let mut idxs = Vec::new();
    let count = ef.map_or(parts.len(), |f| f.items.len());
    for j in 0..count {
        let i = ef.map_or(j, |f| f.items[j].index);
        if taken.is_none_or(|t| !t[i])
            && has_key_range(&parts[i])
            && part_plannable(&parts[i], SIFT_MAX_PART_LEVEL, cold)
        {
            idxs.push(i);
        }
    }
    if idxs.len() < 16 {
        return Ok(false);
    }
    idxs.sort_by(|&a, &b| parts[a].key_lo.cmp(&parts[b].key_lo));
    let mut i = 0usize;
    while i < idxs.len() {
        let end = component_end(parts, &idxs, i);
        if end - i >= 16 && should_reorder_sorted(parts, &idxs[i..end]) {
            for j in i..end - 1 {
                if !parts_overlap(&parts[idxs[j]], &parts[idxs[j + 1]])
                    || fit_budget(parts, &idxs[j..j + 2], budget, 1) < 2
                {
                    continue;
                }
                let limit = if j == i {
                    end
                } else {
                    component_end(parts, &idxs[..end], j)
                };
                let mut cnt = fit_budget(parts, &idxs[j..limit], budget, 1);
                if cold && mode != CompactMode::Foreground && hooks.has_ranges() {
                    let mut k = 1usize;
                    while k < cnt && hooks.ranges_overlap(idxs[j + k - 1], idxs[j + k], true)? {
                        k += 1;
                    }
                    if k < 16 || !should_reorder_sorted(parts, &idxs[j..j + k]) {
                        continue;
                    }
                    cnt = k;
                }
                add_group_ex(out, parts, &idxs[j..j + cnt], false, false, None, hooks);
                return Ok(true);
            }
        }
        i = end;
    }
    Ok(false)
}

#[allow(clippy::too_many_arguments)]
fn emit_fitted_group(
    out: &mut Vec<CompactGroup>,
    parts: &[SiftPartDesc],
    taken: &mut [bool],
    slice: &mut [usize],
    budget: u64,
    keep_level: bool,
    all: bool,
    strays: Option<&mut Strays>,
    hooks: &mut impl PlanHooks,
) {
    let fit = fit_smallest(parts, slice, budget, 1);
    for &k in &slice[fit..] {
        taken[k] = false;
    }
    if fit > 0 {
        let gi = add_group_ex(out, parts, &slice[..fit], false, keep_level, strays, hooks);
        out[gi].drain_l1 = all && fit >= 2;
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn attach_l2_overlaps(
    out: &mut Vec<CompactGroup>,
    parts: &[SiftPartDesc],
    cold: bool,
    taken: &mut [bool],
    at: &mut Vec<usize>,
    budget: u64,
    ef: Option<&EpochFilter<'_>>,
    rewrite: Option<usize>,
    mode: CompactMode,
    all: bool,
    mut strays: Option<&mut Strays>,
    hooks: &mut impl PlanHooks,
) -> Result<(), SiftError> {
    hooks.on_phase(PlanPhase::AttachL2);
    if at.is_empty() {
        return Ok(());
    }
    let n = at.len();
    let mut keyed = true;
    let mut have_trange = false;
    let mut tmin = i64::MAX;
    let mut tmax = i64::MIN;
    let share = if mode == CompactMode::Foreground {
        SIFT_COMPACT_L2_SHARE
    } else {
        SIFT_COMPACT_L2_BG_SHARE
    };
    for &i in at.iter() {
        keyed &= part_keyed(&parts[i]);
        if sift_f2_manifest::part_has_time(&parts[i], 0) {
            have_trange = true;
            tmin = tmin.min(parts[i].time_min[0]);
            tmax = tmax.max(parts[i].time_max[0]);
        }
    }
    at.sort_by(|&a, &b| parts[a].key_lo.cmp(&parts[b].key_lo));
    let zero_ref = &[0u8; 40];
    let mut ends = vec![zero_ref; n];
    index_ends(parts, at, &mut ends, 0, n);

    let l2_indexed = ef.filter(|f| f.items.first().is_some_and(|x| x.pure));
    let l2_count = l2_indexed.map_or(parts.len(), |f| f.l2.len());
    let mut overlaps = Vec::new();
    if keyed {
        for j in 0..l2_count {
            let i = l2_indexed.map_or(j, |f| f.l2[j].index);
            let cand = &parts[i];
            let epoch_ok = l2_indexed.is_some()
                || !have_trange
                || !sift_f2_manifest::part_has_time(cand, 0)
                || (cand.time_max[0] >= tmin && cand.time_min[0] <= tmax);
            if !taken[i]
                && part_plannable(cand, SIFT_MAX_PART_LEVEL, cold)
                && part_keyed(cand)
                && epoch_ok
                && overlaps_group(parts, i, at, &ends, 0, n, hooks)?
            {
                overlaps.push(i);
            }
        }
    }

    if overlaps.is_empty() {
        emit_fitted_group(out, parts, taken, at, budget, false, all, strays, hooks);
        return Ok(());
    }

    at.extend(overlaps);
    at.sort_by(|&a, &b| parts[a].key_lo.cmp(&parts[b].key_lo));
    let mut kept = Vec::new();
    let mut rewrite_kept = false;
    let mut i = 0usize;
    while i < at.len() {
        let end = component_end(parts, at, i);
        if component_defers_l2(
            parts,
            &at[i..end],
            cold,
            mode == CompactMode::Foreground,
            mode == CompactMode::Light,
            budget,
            share,
        ) {
            for &k in &at[i..end] {
                if parts[k].level == 1 {
                    kept.push(k);
                    if rewrite == Some(k) {
                        rewrite_kept = true;
                    }
                }
            }
        } else {
            let slice = &mut at[i..end];
            for &k in slice.iter() {
                taken[k] = true;
            }
            emit_fitted_group(
                out,
                parts,
                taken,
                slice,
                budget,
                false,
                all,
                strays.as_deref_mut(),
                hooks,
            );
        }
        i = end;
    }

    if let Some((grp, is_multi)) =
        resolve_kept_l1(parts, &mut kept, taken, budget, rewrite_kept, rewrite)
    {
        let gi = add_group_ex(out, parts, &grp, false, true, strays, hooks);
        if is_multi {
            out[gi].drain_l1 = all;
        }
    }
    Ok(())
}
