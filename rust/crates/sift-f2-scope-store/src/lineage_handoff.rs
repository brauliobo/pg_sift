//! Safe metadata-only compaction handoff and granule relocation algorithms
//! replacing stateful C logic in `src/col/f2/scope/lineage_handoff.c`.

use std::collections::{HashMap, HashSet};

use crate::lineage::{
    SIFT_LINEAGE_F_FOLDED_DEL, SIFT_LINEAGE_F_FOLDED_DELTA, SIFT_LINEAGE_F_GRANULE_MAP,
    SIFT_LINEAGE_F_OVERFLOW, SIFT_LINEAGE_F_PARTIAL_MAP, SIFT_LINEAGE_F_PURE,
};

/// One tracked granule relocation span mapping original granule range `orig..orig+ng`
/// to its current location `cur..cur+ng`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) struct RelocSpan {
    pub orig: u32,
    pub cur: u32,
    pub ng: u32,
}

/// Safe granule-relocation table tracking chained compactions from original
/// `0..orig_total_g` granule indices to their final relocated positions.
#[derive(Clone, Debug, Default)]
pub struct GranuleRelocTracker {
    orig_total_g: u64,
    remap: Option<Vec<u32>>,
    spans: Vec<RelocSpan>,
}

impl GranuleRelocTracker {
    pub fn new(orig_total_g: u64) -> Self {
        Self {
            orig_total_g,
            remap: None,
            spans: Vec::new(),
        }
    }

    /// Relocates `[ob, ob + ng)` to `[nb, nb + ng)`, updating both the flat
    /// `remap` table and active `RelocSpan` intervals for chained relocations.
    pub fn apply(&mut self, ob: u32, ng: u32, nb: u32) {
        let remap = self
            .remap
            .get_or_insert_with(|| (0..self.orig_total_g as usize).map(|g| g as u32).collect());
        if u64::from(ob) < self.orig_total_g {
            let lim = u64::from(ng).min(self.orig_total_g - u64::from(ob)) as u32;
            for d in 0..lim {
                remap[(ob + d) as usize] = nb + d;
            }
            self.spans.push(RelocSpan {
                orig: ob,
                cur: nb,
                ng: lim,
            });
            return;
        }
        let n_existing = self.spans.len();
        let mut extra = Vec::new();
        for s in 0..n_existing {
            let sp = &mut self.spans[s];
            let lo = sp.cur.max(ob);
            let hi = (sp.cur + sp.ng).min(ob + ng);
            if lo >= hi {
                continue;
            }
            for cur_g in lo..hi {
                remap[(sp.orig + (cur_g - sp.cur)) as usize] = nb + (cur_g - ob);
            }
            if lo == sp.cur && hi == sp.cur + sp.ng {
                sp.cur = nb + (lo - ob);
            } else {
                let orig_orig = sp.orig;
                let orig_cur = sp.cur;
                let orig_ng = sp.ng;
                sp.orig = orig_orig + (lo - orig_cur);
                sp.cur = nb + (lo - ob);
                sp.ng = hi - lo;
                if lo > orig_cur {
                    extra.push(RelocSpan {
                        orig: orig_orig,
                        cur: orig_cur,
                        ng: lo - orig_cur,
                    });
                }
                if hi < orig_cur + orig_ng {
                    extra.push(RelocSpan {
                        orig: orig_orig + (hi - orig_cur),
                        cur: hi,
                        ng: (orig_cur + orig_ng) - hi,
                    });
                }
            }
        }
        self.spans.extend(extra);
    }

    pub fn into_remap(self) -> Option<Vec<u32>> {
        self.remap
    }
}

/// Returns whether a lineage compaction event preserves scope cube values
/// (either strictly pure or folded-delta on columns outside `read_bloom`).
#[inline]
pub const fn event_pure_for_scope(
    flags: u32,
    has_folded_bloom: bool,
    folded_att_bloom: u64,
    read_bloom: u64,
) -> bool {
    if (flags & SIFT_LINEAGE_F_PURE) != 0 {
        return (flags & SIFT_LINEAGE_F_GRANULE_MAP) != 0;
    }
    (flags & SIFT_LINEAGE_F_FOLDED_DELTA) != 0
        && (flags & (SIFT_LINEAGE_F_FOLDED_DEL | SIFT_LINEAGE_F_OVERFLOW)) == 0
        && (flags & (SIFT_LINEAGE_F_GRANULE_MAP | SIFT_LINEAGE_F_PARTIAL_MAP)) != 0
        && has_folded_bloom
        && read_bloom != 0
        && (folded_att_bloom & read_bloom) == 0
}

/// Returns whether a part generation surviving in the planned map is stale
/// (either retired or produced by an event whose output is not in `added_set`).
#[inline]
pub(crate) fn handoff_gen_stale(
    retired_set: &HashSet<u64>,
    produced_set: &HashSet<u64>,
    added_set: &HashSet<u64>,
    gen_val: u64,
) -> bool {
    gen_val != 0
        && (retired_set.contains(&gen_val)
            || (produced_set.contains(&gen_val) && !added_set.contains(&gen_val)))
}

/// Partitions `added_gens` into produced parts (`nprod`) and indices of extra
/// added parts. Returns `None` if `nprod == 0` or an unproduced part appears
/// when `!allow_extra`.
pub(crate) fn split_handoff_added(
    added_gens: &[u64],
    produced_set: &HashSet<u64>,
    allow_extra: bool,
) -> Option<(u32, Vec<usize>)> {
    let mut nprod = 0u32;
    let mut extra_idx = Vec::new();
    for (i, &g) in added_gens.iter().enumerate() {
        if produced_set.contains(&g) {
            nprod += 1;
        } else if !allow_extra {
            return None;
        } else {
            extra_idx.push(i);
        }
    }
    if nprod == 0 {
        return None;
    }
    Some((nprod, extra_idx))
}

/// Pure Rust mirror of one `SiftScopePartMapEntry`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct HandoffPartSlot {
    pub part_gen: u64,
    pub base_granule_idx: u32,
    pub ngranules: u32,
}

/// One granule-map record of a lineage event.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct HandoffGranMap {
    pub old_gen: u64,
    pub old_granule: u32,
    pub ngranules: u32,
    pub new_granule: u32,
}

/// Flattened read-only view of one lineage event for `plan_handoff_map_core`.
#[derive(Clone, Debug)]
pub struct HandoffEventInput {
    pub part_id: u64,
    pub flags: u32,
    pub has_folded_bloom: bool,
    pub folded_att_bloom: u64,
    pub nnew: u16,
    pub new_gen: u64,
    pub new_ngranules: u32,
    pub old_gens: Vec<u64>,
    pub gran_maps: Vec<HandoffGranMap>,
    pub maps_hold: bool,
}

/// Output of planning a legacy (non-V3) partmap handoff.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HandoffMapPlanOutput {
    pub parts: Vec<HandoffPartSlot>,
    pub owners: Option<Vec<u64>>,
    pub remap: Option<Vec<u32>>,
    pub gen_swaps: Vec<(u64, u64)>,
    pub extra_indices: Vec<usize>,
    pub nprod: u32,
    pub new_total_g: u64,
    pub new_max_gen: u64,
    pub any_remapped: bool,
}

#[inline]
fn event_handoff_valid(ev: &HandoffEventInput, read_bloom: u64) -> bool {
    event_pure_for_scope(
        ev.flags,
        ev.has_folded_bloom,
        ev.folded_att_bloom,
        read_bloom,
    ) && ev.nnew == 1
        && ev.gran_maps.len() == ev.old_gens.len()
        && ev.maps_hold
}

#[derive(Debug)]
pub struct PlanHandoffMapCoreArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub old_parts: &'a0 [HandoffPartSlot],
    pub old_owners: Option<&'a1 [u64]>,
    pub orig_total_g: u64,
    pub orig_max_gen: u64,
    pub retired: &'a2 [u64],
    pub added_gens: &'a3 [u64],
    pub events: &'a4 [HandoffEventInput],
    pub read_bloom: u64,
    pub allow_extra: bool,
}
/// Plans a metadata-only partmap handoff over `old_parts` and `events`.
///
/// Mirrors `plan_handoff_map` in `src/col/f2/scope/lineage_handoff.c`.
pub fn plan_handoff_map_core(
    PlanHandoffMapCoreArgs {
        old_parts,
        old_owners,
        orig_total_g,
        orig_max_gen,
        retired,
        added_gens,
        events,
        read_bloom,
        allow_extra,
    }: PlanHandoffMapCoreArgs<'_, '_, '_, '_, '_>,
) -> Option<HandoffMapPlanOutput> {
    let mut parts = old_parts.to_vec();
    let mut owners = old_owners.map(|o| o.to_vec());
    let mut total_g = orig_total_g;
    let mut max_gen = orig_max_gen;
    let mut reloc = GranuleRelocTracker::new(orig_total_g);
    let mut gen_swaps: Vec<(u64, u64)> = Vec::new();
    let mut remapped = false;

    let mut by_gen: HashMap<u64, usize> = HashMap::with_capacity(parts.len() + events.len());
    for (idx, p) in parts.iter().enumerate() {
        if p.part_gen != 0 {
            by_gen.insert(p.part_gen, idx);
        }
    }
    let retired_set: HashSet<u64> = retired.iter().copied().collect();
    let added_set: HashSet<u64> = added_gens.iter().copied().collect();
    let mut produced_set: HashSet<u64> = HashSet::with_capacity(added_gens.len());

    for ev in events {
        let mut old_idx = Vec::with_capacity(ev.old_gens.len());
        let mut any_named = false;
        let mut all_named = true;
        for &g in &ev.old_gens {
            if let Some(&at) = by_gen.get(&g)
                && parts[at].part_gen == g
            {
                old_idx.push(Some(at));
                any_named = true;
            } else {
                old_idx.push(None);
                all_named = false;
            }
        }
        if !any_named {
            continue;
        }
        if !all_named || !event_handoff_valid(ev, read_bloom) {
            return None;
        }
        let resolved: Vec<usize> = old_idx.into_iter().map(|o| o.unwrap_or(0)).collect();
        for (i, &oi) in resolved.iter().enumerate() {
            let gm = &ev.gran_maps[i];
            if gm.old_gen != ev.old_gens[i]
                || gm.old_granule != 0
                || parts[oi].ngranules != gm.ngranules
                || owners.as_ref().is_some_and(|ow| ow[oi] != ev.part_id)
            {
                return None;
            }
        }

        let base0 = parts[resolved[0]].base_granule_idx;
        let contiguous = resolved
            .iter()
            .enumerate()
            .all(|(i, &oi)| parts[oi].base_granule_idx == base0 + ev.gran_maps[i].new_granule);

        let dest_slot = if contiguous {
            for &oi in &resolved {
                parts[oi].part_gen = 0;
            }
            parts[resolved[0]] = HandoffPartSlot {
                part_gen: ev.new_gen,
                base_granule_idx: base0,
                ngranules: ev.new_ngranules,
            };
            resolved[0]
        } else {
            let new_base = total_g;
            if new_base + u64::from(ev.new_ngranules) > u64::from(u32::MAX) {
                return None;
            }
            for (i, &oi) in resolved.iter().enumerate() {
                let ob = parts[oi].base_granule_idx;
                let ng = ev.gran_maps[i].ngranules;
                let nb = (new_base as u32) + ev.gran_maps[i].new_granule;
                reloc.apply(ob, ng, nb);
                parts[oi].part_gen = 0;
            }
            if let Some(ow) = owners.as_mut() {
                ow.push(ev.part_id);
            }
            parts.push(HandoffPartSlot {
                part_gen: ev.new_gen,
                base_granule_idx: new_base as u32,
                ngranules: ev.new_ngranules,
            });
            total_g += u64::from(ev.new_ngranules);
            remapped = true;
            parts.len() - 1
        };

        by_gen.insert(ev.new_gen, dest_slot);
        max_gen = max_gen.max(ev.new_gen);
        produced_set.insert(ev.new_gen);
        for &og in &ev.old_gens {
            gen_swaps.push((og, ev.new_gen));
        }
    }

    let (nprod, extra_indices) = split_handoff_added(added_gens, &produced_set, allow_extra)?;
    for p in &parts {
        if handoff_gen_stale(&retired_set, &produced_set, &added_set, p.part_gen) {
            return None;
        }
    }

    Some(HandoffMapPlanOutput {
        parts,
        owners,
        remap: reloc.into_remap(),
        gen_swaps,
        extra_indices,
        nprod,
        new_total_g: total_g,
        new_max_gen: max_gen,
        any_remapped: remapped,
    })
}

/// Zero-copy trait for `ScopeGenerationRunV3` coalescing.
pub trait V3GenRunLike: Copy {
    fn local_base(&self) -> u64;
    fn part_gen(&self) -> u64;
    fn physical_first(&self) -> u32;
    fn granule_count(&self) -> u32;
    fn add_granule_count(&mut self, delta: u32);
}

/// Pure Rust representation of one `ScopeGenerationRunV3`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct V3GenRun {
    pub local_base: u64,
    pub part_gen: u64,
    pub physical_first: u32,
    pub granule_count: u32,
}

impl V3GenRunLike for V3GenRun {
    #[inline]
    fn local_base(&self) -> u64 {
        self.local_base
    }
    #[inline]
    fn part_gen(&self) -> u64 {
        self.part_gen
    }
    #[inline]
    fn physical_first(&self) -> u32 {
        self.physical_first
    }
    #[inline]
    fn granule_count(&self) -> u32 {
        self.granule_count
    }
    #[inline]
    fn add_granule_count(&mut self, delta: u32) {
        self.granule_count += delta;
    }
}

/// Coalesces adjacent contiguous runs in `runs[r0..r0 + rcnt]` into `runs[*out_r..]`,
/// accumulating live granule counts into `*live_g`.
pub fn coalesce_v3_part_runs<R: V3GenRunLike>(
    runs: &mut [R],
    r0: usize,
    rcnt: usize,
    out_r: &mut usize,
    live_g: &mut u64,
) {
    let dst0 = *out_r;
    for r in 0..rcnt {
        let cur = runs[r0 + r];
        let mergeable = *out_r > dst0 && {
            let prev = &runs[*out_r - 1];
            prev.part_gen() == cur.part_gen()
                && prev.local_base() + u64::from(prev.granule_count()) == cur.local_base()
                && (cur.part_gen() == 0
                    || prev.physical_first() + prev.granule_count() == cur.physical_first())
        };
        if mergeable {
            runs[*out_r - 1].add_granule_count(cur.granule_count());
        } else {
            runs[*out_r] = cur;
            *out_r += 1;
        }
        if cur.part_gen() != 0 {
            *live_g += u64::from(cur.granule_count());
        }
    }
}

/// Updates V3 partition directory `(generation_runs_off, generation_runs_count)`
/// entries after coalescing affected partitions, returning net `run_delta`.
pub fn adjust_v3_pdir_offsets(
    run_offs: &mut [u64],
    run_counts: &mut [u64],
    aff_pidx_old_new: &[(u64, u32, u32)],
    run_entry_size: i64,
) -> i64 {
    let mut run_delta = 0i64;
    let mut ai = 0usize;
    for p in 0..run_offs.len() {
        run_offs[p] = ((run_offs[p] as i64) + run_delta * run_entry_size) as u64;
        if ai < aff_pidx_old_new.len() && aff_pidx_old_new[ai].0 == p as u64 {
            let (_, old_cnt, new_cnt) = aff_pidx_old_new[ai];
            run_counts[p] = u64::from(new_cnt);
            run_delta += i64::from(new_cnt) - i64::from(old_cnt);
            ai += 1;
        }
    }
    run_delta
}

/// Output of pure V3 run-rewriting handoff (`plan_handoff_v3_runs`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct V3HandoffRunsOutput {
    pub gen_swaps: Vec<(u64, u64)>,
    pub extra_indices: Vec<usize>,
    pub nprod: u32,
    pub new_max_gen: u64,
    pub old_aff_live: u64,
}

#[derive(Debug)]
pub struct PlanHandoffV3RunsArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub aff_part_ids: &'a0 [u64],
    pub aff_ranges: &'a1 [(usize, usize)],
    pub runs: &'a2 mut [V3GenRun],
    pub orig_max_gen: u64,
    pub retired: &'a3 [u64],
    pub added_gens: &'a4 [u64],
    pub events: &'a5 [HandoffEventInput],
    pub read_bloom: u64,
    pub allow_extra: bool,
}
/// Replays lineage events directly onto V3 affected-partition generation runs in
/// `#![forbid(unsafe_code)]` Rust.
///
/// Mirrors the pure replay core of `plan_handoff_v3` in `lineage_handoff.c`.
/// Returns `Some(output)` on pure handoff success, or `None` if the caller must
/// fall back to `sift_f2s_lineage_plan_remap` (note `runs` may be mutated in-place
/// only on `Some` — on `None`, caller receives unmodified `runs`!).
pub fn plan_handoff_v3_runs(
    PlanHandoffV3RunsArgs {
        aff_part_ids,
        aff_ranges,
        runs,
        orig_max_gen,
        retired,
        added_gens,
        events,
        read_bloom,
        allow_extra,
    }: PlanHandoffV3RunsArgs<'_, '_, '_, '_, '_, '_>,
) -> Option<V3HandoffRunsOutput> {
    let mut work = runs.to_vec();
    let nruns = work.len();
    let mut part_to_aff: HashMap<u64, usize> = HashMap::with_capacity(aff_part_ids.len());
    for (idx, &pid) in aff_part_ids.iter().enumerate() {
        part_to_aff.insert(pid, idx);
    }

    let mut by_gen: HashMap<u64, usize> = HashMap::with_capacity(nruns + events.len());
    let mut next = vec![usize::MAX; nruns];
    let mut old_aff_live = 0u64;
    for (r, run) in work.iter().enumerate() {
        if run.part_gen == 0 {
            continue;
        }
        old_aff_live += u64::from(run.granule_count);
        if let Some(&prev) = by_gen.get(&run.part_gen) {
            next[r] = prev;
        }
        by_gen.insert(run.part_gen, r);
    }

    let retired_set: HashSet<u64> = retired.iter().copied().collect();
    let added_set: HashSet<u64> = added_gens.iter().copied().collect();
    let mut produced_set: HashSet<u64> = HashSet::with_capacity(added_gens.len());
    let mut consumed_retired: HashSet<u64> = HashSet::with_capacity(retired.len());
    let mut gen_swaps: Vec<(u64, u64)> = Vec::new();
    let mut max_gen = orig_max_gen;

    for ev in events {
        let Some(&aidx) = part_to_aff.get(&ev.part_id) else {
            continue;
        };
        let (r0, rcnt) = aff_ranges[aidx];
        let mut any_named = false;
        let mut all_named = true;
        for &og in &ev.old_gens {
            if let Some(&idx) = by_gen.get(&og) {
                any_named = true;
                if work[idx].part_gen != og {
                    return None;
                }
            } else {
                all_named = false;
            }
        }
        if !any_named {
            continue;
        }
        if !all_named || !event_handoff_valid(ev, read_bloom) {
            return None;
        }

        let mut head = usize::MAX;
        for (i, &og) in ev.old_gens.iter().enumerate() {
            let gm = &ev.gran_maps[i];
            if gm.old_gen != og || gm.old_granule != 0 {
                return None;
            }
            let &first_r = by_gen.get(&og)?;
            let mut r = first_r;
            let mut count = 0u32;
            while r != usize::MAX {
                let following = next[r];
                if r < r0
                    || r >= r0 + rcnt
                    || work[r].part_gen != og
                    || u64::from(work[r].physical_first) + u64::from(work[r].granule_count)
                        > u64::from(gm.ngranules)
                {
                    return None;
                }
                count += work[r].granule_count;
                work[r].part_gen = ev.new_gen;
                work[r].physical_first += gm.new_granule;
                next[r] = head;
                head = r;
                r = following;
            }
            if count != gm.ngranules {
                return None;
            }
            if retired_set.contains(&og) {
                consumed_retired.insert(og);
            }
        }
        by_gen.insert(ev.new_gen, head);
        max_gen = max_gen.max(ev.new_gen);
        produced_set.insert(ev.new_gen);
        for &og in &ev.old_gens {
            gen_swaps.push((og, ev.new_gen));
        }
    }

    let (nprod, extra_indices) = split_handoff_added(added_gens, &produced_set, allow_extra)?;
    for &rg in retired {
        if !consumed_retired.contains(&rg) {
            return None;
        }
    }
    for run in &work {
        if handoff_gen_stale(&retired_set, &produced_set, &added_set, run.part_gen) {
            return None;
        }
    }

    runs.copy_from_slice(&work);
    Some(V3HandoffRunsOutput {
        gen_swaps,
        extra_indices,
        nprod,
        new_max_gen: max_gen,
        old_aff_live,
    })
}
