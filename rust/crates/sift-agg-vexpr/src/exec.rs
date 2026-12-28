//! Safe executor state-machine planning, fused cohort ranking & partitioning,
//! budget sharing, Top-N bound selection, and telemetry stat delta folding
//! moved out of `src/agg/exec.c`.
//!
//! 100% `#![forbid(unsafe_code)]`.

/// Minimum per-arm hash budget in a fused cohort (`32 KB`).
pub const MIN_ARM_BUDGET: u64 = 32 * 1024;

/// Checks whether a node's scan source can participate in cohort fusion (`fusable_source`).
#[inline]
pub const fn fusable_source_ok(
    has_ext: bool,
    unnest: bool,
    nparts: i32,
    is_table: bool,
    has_unnest_arms: bool,
    has_star: bool,
) -> bool {
    if has_ext && unnest {
        return nparts == 0 && !is_table && has_unnest_arms;
    }
    (!has_ext || nparts == 0) && (!has_ext || has_star)
}

#[derive(Debug)]
pub struct AggFusableOkArgs {
    pub is_par_worker: bool,
    pub nsources: i32,
    pub part_finish: bool,
    pub tid_range: bool,
    pub has_scope_weights: bool,
    pub fuse_arm_ok: bool,
    pub fusable_src: bool,
    pub has_text_index: bool,
    pub rows: bool,
    pub topk: u32,
}
/// Checks whether an aggregate executor node can join a fused cohort (`agg_fusable`).
#[inline]
pub const fn agg_fusable_ok(
    AggFusableOkArgs {
        is_par_worker,
        nsources,
        part_finish,
        tid_range,
        has_scope_weights,
        fuse_arm_ok,
        fusable_src,
        has_text_index,
        rows,
        topk,
    }: AggFusableOkArgs,
) -> bool {
    !is_par_worker
        && nsources > 0
        && !part_finish
        && !tid_range
        && !has_scope_weights
        && fuse_arm_ok
        && fusable_src
        && !has_text_index
        && !rows
        && topk == 0
}

/// Computes each arm's share of the hash budget inside a fused cohort.
#[inline]
pub fn arm_budget_share(total_budget: u64, narms: i32) -> u64 {
    let denom = u64::from(narms.max(1) as u32);
    (total_budget / denom).max(MIN_ARM_BUDGET)
}

/// Computes the exact stable descending insertion-sort order of cohort arms by
/// star payload count (`star_open_rank` in `src/agg/exec.c`), so superset arms
/// publish shared dimensions before subset arms.
pub fn rank_star_arms(ranks: &[i32]) -> Vec<usize> {
    let n = ranks.len();
    let mut order = vec![0usize; n];
    for i in 0..n {
        let r = ranks[i];
        let mut j = i;
        while j > 0 && ranks[order[j - 1]] < r {
            order[j] = order[j - 1];
            j -= 1;
        }
        order[j] = i;
    }
    order
}

/// Applies the `BMS_MULTIPLE` cohort-fusion rule (`>= 2` kept arms) and returns
/// `(final_kept, alone_indices, multi_kept)`.
pub fn partition_fused_arms(kept_raw: &[bool], detached: &[bool]) -> (Vec<bool>, Vec<usize>, bool) {
    let n = kept_raw.len().min(detached.len());
    let kept_cnt = kept_raw[..n].iter().filter(|&&k| k).count();
    let multi = kept_cnt >= 2;
    let final_kept: Vec<bool> = if multi {
        kept_raw[..n].to_vec()
    } else {
        vec![false; n]
    };
    let mut alone = Vec::new();
    for i in 0..n {
        if !final_kept[i] && !detached[i] {
            alone.push(i);
        }
    }
    (final_kept, alone, multi)
}

/// Computes the effective group Top-K bound (`bind_group_bound`).
#[inline]
pub const fn effective_group_topk(par_strategy: i32, given_k: u32, max_k: u32) -> u32 {
    if par_strategy != 0 && given_k > max_k {
        0
    } else {
        given_k
    }
}

/// Computes `spec->skip_rows` for row Top-N (`agg_run_rows`).
#[inline]
pub const fn rows_skip_for_spec(nparts: i32, skip: i64) -> u64 {
    if nparts == 0 { skip as u64 } else { 0 }
}

/// Inputs to `compute_stat_deltas` (`agg_fold_stats`).
#[derive(Copy, Clone, Debug, Default)]
pub struct FoldStatsInput {
    pub ran: bool,
    pub par_ran: bool,
    pub spills: u64,
    pub par_workers: u64,
    pub grans: u64,
    pub par_grans_scanned: u64,
    pub grans_preagg: u64,
    pub par_grans_preagg: u64,
    pub grans_pruned_zone: u64,
    pub par_grans_pruned_zone: u64,
    pub grans_pruned_skip: u64,
    pub grans_pruned_bloom: u64,
    pub par_grans_pruned_skip: u64,
    pub par_grans_pruned_bloom: u64,
    pub grans_pruned_search: u64,
    pub rows: u64,
    pub par_rows_scanned: u64,
    pub heap_vet_rows: u64,
    pub par_heap_vet_rows: u64,
    pub dirty_rows: u64,
    pub par_dirty_rows: u64,
    pub dim_hits: u32,
    pub dim_built: u32,
}

/// The 13 stat increments added to `sift.stats()` at node end (`agg_fold_stats`).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct FoldStatDeltas {
    pub group_spills: i64,
    pub scans: i64,
    pub workers: i64,
    pub units: i64,
    pub units_preagg: i64,
    pub units_pruned_zone: i64,
    pub units_pruned_set: i64,
    pub units_pruned_search: i64,
    pub rows_decoded: i64,
    pub rows_vetted: i64,
    pub rows_dirty: i64,
    pub lookup_hits: i64,
    pub lookup_misses: i64,
}

/// Computes `sift.stats()` increments for an aggregate scan (`agg_fold_stats`).
/// Returns `None` if neither the serial nor parallel node ran.
pub fn compute_stat_deltas(inp: &FoldStatsInput) -> Option<FoldStatDeltas> {
    if !inp.ran && !inp.par_ran {
        return None;
    }
    Some(FoldStatDeltas {
        group_spills: i64::from(inp.spills > 0),
        scans: 1,
        workers: inp.par_workers as i64,
        units: (inp.grans + inp.par_grans_scanned) as i64,
        units_preagg: (inp.grans_preagg + inp.par_grans_preagg) as i64,
        units_pruned_zone: (inp.grans_pruned_zone + inp.par_grans_pruned_zone) as i64,
        units_pruned_set: (inp.grans_pruned_skip
            + inp.grans_pruned_bloom
            + inp.par_grans_pruned_skip
            + inp.par_grans_pruned_bloom) as i64,
        units_pruned_search: inp.grans_pruned_search as i64,
        rows_decoded: (inp.rows + inp.par_rows_scanned) as i64,
        rows_vetted: (inp.heap_vet_rows + inp.par_heap_vet_rows) as i64,
        rows_dirty: (inp.dirty_rows + inp.par_dirty_rows) as i64,
        lookup_hits: i64::from(inp.dim_hits),
        lookup_misses: i64::from(inp.dim_built),
    })
}

/// Computes the number of sources an executor node opens (`agg_begin`).
#[inline]
pub const fn exec_source_count(parts_none: bool, nparts: i32) -> i32 {
    if parts_none {
        0
    } else if nparts > 1 {
        nparts
    } else {
        1
    }
}
