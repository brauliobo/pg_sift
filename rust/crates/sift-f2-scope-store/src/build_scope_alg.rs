//! Safe build, parallel-budget, and scope-open configuration algorithms migrated
//! from `src/col/f2/scope/build.c`, `src/col/f2/scope/build_par.c`, and `src/col/f2/scope/scope.c`.

#![forbid(unsafe_code)]

use sift_f2_cube::SiftMeasMask as MeasMask;

/// Candidate leaf summary for `detect_dual_excl_leaf`.
#[derive(Copy, Clone, Debug, Default)]
pub struct DualExclCand {
    pub leaf: i16,
    pub is_ts: bool,
    pub nrows: u64,
    pub nnull: u64,
}

/// Picks the sparsest >= 90%-NULL exclusion column candidate (`detect_dual_excl_leaf`).
pub fn select_dual_excl_leaf(cands: &[DualExclCand]) -> i16 {
    let mut best: i16 = -1;
    let mut best_nonnull = u64::MAX;
    for c in cands {
        if c.nrows == 0 || c.nnull == 0 {
            continue;
        }
        let nonnull = c.nrows.saturating_sub(c.nnull);
        if !c.is_ts && nonnull == 0 {
            continue;
        }
        if u128::from(nonnull) * 100 <= u128::from(c.nrows) * 10
            && (best < 0 || nonnull < best_nonnull)
        {
            best_nonnull = nonnull;
            best = c.leaf;
        }
    }
    best
}

/// Counts distinct values in `vals` (copying/sorting locally so caller slice is untouched).
pub fn count_distinct_i64(vals: &[i64]) -> u32 {
    if vals.is_empty() {
        return 0;
    }
    let mut v = vals.to_vec();
    v.sort_unstable();
    v.dedup();
    v.len() as u32
}

/// One slot's `(part_gen, phys_first, ng)` run descriptor for `sift_f2s_parts_rows`.
#[derive(Copy, Clone, Debug, Default)]
pub struct PartRunSlot {
    pub slot_idx: u32,
    pub part_gen: u64,
    pub phys_first: u32,
    pub ng: u32,
}

/// Plans deduplicated granule row-summing across part runs (`sift_f2s_parts_rows`).
///
/// Calls `part_shape(first_slot_idx) -> (ngranules, total_rows)` once per unique `part_gen`,
/// and `gran_rows(slot_idx, g) -> nrows` only for granules of partially-covered parts.
pub fn sum_part_runs_rows(
    slots: &[PartRunSlot],
    mut part_shape: impl FnMut(u32) -> (u32, u64),
    mut gran_rows: impl FnMut(u32, u32) -> u64,
) -> u64 {
    let mut ord: Vec<usize> = (0..slots.len()).collect();
    sift_host::sort::sort_unstable_by_key(&mut ord[..], |&i| {
        (slots[i].part_gen, slots[i].phys_first)
    });
    let mut total = 0u64;
    let mut i = 0usize;
    while i < ord.len() {
        let pgen = slots[ord[i]].part_gen;
        let mut j = i + 1;
        while j < ord.len() && slots[ord[j]].part_gen == pgen {
            j += 1;
        }
        let (ngranules, whole_rows) = part_shape(slots[ord[i]].slot_idx);
        let mut end = 0u32;
        let mut whole = true;
        for &idx in &ord[i..j] {
            let s = slots[idx];
            whole &= s.phys_first <= end;
            end = end.max(s.phys_first.saturating_add(s.ng));
        }
        if whole && end >= ngranules {
            total += whole_rows;
        } else {
            let mut covered_end = 0u32;
            for &idx in &ord[i..j] {
                let s = slots[idx];
                let start = s.phys_first.max(covered_end);
                let stop = s.phys_first.saturating_add(s.ng);
                for g in start..stop {
                    total += gran_rows(s.slot_idx, g);
                }
                covered_end = covered_end.max(stop);
            }
        }
        i = j;
    }
    total
}

/// Computes the page progress increment for granule `g` of `ng` (`sift_f2s_granule_done`).
#[inline]
pub const fn apportion_granule_pages(pages: u64, g: u32, ng: u32) -> u64 {
    if ng == 0 {
        return 0;
    }
    let ng64 = ng as u64;
    let g64 = g as u64;
    let first = (pages * g64).div_ceil(ng64);
    let next = (pages * (g64 + 1)).div_ceil(ng64);
    next - first
}

/// Output of parallel-build worker/budget solver (`sift_f2s_par_begin`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ParBudgetSolution {
    pub nworkers: i32,
    pub handoff_bytes: u64,
    pub merge_handoff_bytes: u64,
    pub share: usize,
    pub merge_share: usize,
}

#[inline]
const fn maxalign8(x: usize) -> usize {
    (x + 7) & !7
}

#[derive(Debug)]
pub struct SolveParBuildBudgetArgs {
    pub max_np: u32,
    pub budget: usize,
    pub held: usize,
    pub slice_min: usize,
    pub sort_bytes: usize,
    pub obj_limit: u64,
    pub nkeys: u32,
    pub key_bytes_per_key: u64,
    pub spill_blk: u64,
    pub base_layout_bytes: usize,
    pub handoff_len_size: usize,
    pub builder_part: u64,
}
/// Solves worker count and shared/handoff memory split for `sift_f2s_par_begin`.
pub fn solve_par_build_budget(
    SolveParBuildBudgetArgs {
        max_np,
        budget,
        held,
        slice_min,
        sort_bytes,
        obj_limit,
        nkeys,
        key_bytes_per_key,
        spill_blk,
        base_layout_bytes,
        handoff_len_size,
        builder_part,
    }: SolveParBuildBudgetArgs,
) -> Option<ParBudgetSolution> {
    if max_np < 2 {
        return None;
    }
    let shared_cap = budget / 12;
    let fold = budget.saturating_sub(budget / 8);
    for np in (2..=max_np).rev() {
        let np_u = np as usize;
        if budget / np_u < slice_min {
            continue;
        }
        let shard_keys = nkeys.div_ceil(np);
        let kb = builder_part
            .saturating_mul(u64::from(shard_keys))
            .saturating_mul(key_bytes_per_key);
        let key_min = (2 * spill_blk).max(kb) as usize;
        let mut shared = base_layout_bytes.saturating_add(maxalign8(np_u * handoff_len_size));
        if shared > shared_cap || held.saturating_add(key_min.max(sort_bytes)) > budget / np_u {
            continue;
        }
        let handoff_bytes = obj_limit.min((shared_cap - shared) as u64);
        shared = shared.saturating_add(handoff_bytes as usize);
        let share = (fold / np_u).min(
            (budget.saturating_sub(shared).saturating_sub(held) / np_u)
                .min((budget / np_u).saturating_sub(held)),
        );
        if share < key_min {
            continue;
        }
        let need = shared
            .saturating_add(held)
            .saturating_add(key_min.saturating_mul(np_u));
        let avail = budget.saturating_sub(need);
        let merge_handoff_bytes = obj_limit.min((budget / 8).min(avail) as u64);
        let merge_share = (fold / np_u).min(
            (budget
                .saturating_sub(shared.saturating_add(merge_handoff_bytes as usize))
                .saturating_sub(held)
                / np_u)
                .min((budget / np_u).saturating_sub(held)),
        );
        return Some(ParBudgetSolution {
            nworkers: (np - 1) as i32,
            handoff_bytes,
            merge_handoff_bytes,
            share,
            merge_share,
        });
    }
    None
}

/// Checks whether stored base bins match configured base bins (`sift_f2s_base_bins_match`).
pub fn base_bins_match(
    has_meta_bins: bool,
    meta_mask: MeasMask,
    meta_cuts: &[[f64; 2]],
    base_mask: MeasMask,
    base_cuts: &[[f64; 2]],
    nmeas: usize,
) -> bool {
    if !has_meta_bins {
        return !base_mask.any();
    }
    if meta_mask != base_mask {
        return false;
    }
    for m in 0..nmeas {
        if base_mask.test(m as u32)
            && (meta_cuts[m][0].to_bits() != base_cuts[m][0].to_bits()
                || meta_cuts[m][1].to_bits() != base_cuts[m][1].to_bits())
        {
            return false;
        }
    }
    true
}

/// Computes rollup selection mask for `scope_open`.
pub fn select_rollup_mask(live: bool, dim_mask: u32, rollups: &[&[u8]]) -> u16 {
    if !live {
        return u16::MAX;
    }
    if dim_mask == 0 {
        return 0;
    }
    let mut out = 0u16;
    for (r, dims) in rollups.iter().enumerate() {
        let mut rm = 0u32;
        for &d in *dims {
            rm |= 1u32 << d;
        }
        if (dim_mask & !rm) == 0 {
            out |= 1u16 << r;
        }
    }
    out
}

/// Computes measure-mask splits and `base_bins` overlay for `scope_open`.
#[derive(Copy, Clone, Debug, Default)]
pub struct ScopeOpenMasks {
    pub path_meas: MeasMask,
    pub map_meas: MeasMask,
    pub list_meas: MeasMask,
    pub need_meas: MeasMask,
    pub need_map: MeasMask,
    pub cfg_float_meas: MeasMask,
    pub cfg_bin_meas: MeasMask,
    pub applied_base_bins: MeasMask,
    pub valid: bool,
}

#[derive(Debug)]
pub struct ComputeScopeOpenMasksArgs {
    pub live: bool,
    pub nmeas: u32,
    pub base_nmeas: u32,
    pub requested: MeasMask,
    pub cfg_path_meas: MeasMask,
    pub cfg_list_slot_mask: MeasMask,
    pub cfg_float_meas: MeasMask,
    pub cfg_bin_meas: MeasMask,
    pub has_base_bins: bool,
    pub meta_base_bins: MeasMask,
}
pub fn compute_scope_open_masks(
    ComputeScopeOpenMasksArgs {
        live,
        nmeas,
        base_nmeas,
        requested,
        cfg_path_meas,
        cfg_list_slot_mask,
        cfg_float_meas,
        cfg_bin_meas,
        has_base_bins,
        meta_base_bins,
    }: ComputeScopeOpenMasksArgs,
) -> ScopeOpenMasks {
    let valid_mask = MeasMask::low_bits(nmeas);
    let base_mask = MeasMask::low_bits(base_nmeas);
    if requested.andnot(valid_mask).any() {
        return ScopeOpenMasks {
            valid: false,
            ..Default::default()
        };
    }
    let new_float = cfg_float_meas.and(valid_mask);
    let mut new_bin = cfg_bin_meas.and(valid_mask.andnot(base_mask));
    let applied_base_bins = if has_base_bins {
        let bb = meta_base_bins.and(base_mask.and(valid_mask));
        new_bin = new_bin.or(bb);
        bb
    } else {
        MeasMask::ZERO
    };
    let virt_mask = requested.andnot(base_mask);
    let path_meas = requested.and(cfg_path_meas);
    let map_meas = virt_mask.andnot(cfg_list_slot_mask);
    let list_meas = virt_mask.and(cfg_list_slot_mask);
    let need_meas = if live {
        requested.and(base_mask)
    } else {
        MeasMask::ALL
    };
    let need_map = if live {
        map_meas.or(list_meas)
    } else {
        MeasMask::ALL
    };
    ScopeOpenMasks {
        path_meas,
        map_meas,
        list_meas,
        need_meas,
        need_map,
        cfg_float_meas: new_float,
        cfg_bin_meas: new_bin,
        applied_base_bins,
        valid: true,
    }
}
