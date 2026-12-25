//! `GROUPING SETS` / `ROLLUP` / `CUBE` single-set fold selection and rollup planner.
//!
//! Mirrors `src/agg/group/sets.c`: when one grouping set is a superset of all
//! others (as in `ROLLUP` and `CUBE`) and every aggregate combines associatively
//! without order sensitivity, input rows fold into that finest set alone and all
//! coarser sets are rolled up from the smallest already-computed superset.

use sift_vec::VecTag;

use crate::spec::{AggCallSpec, AggKind, GroupSpec};

/// Returns `true` if `agg` can be rolled up cleanly from a finer grouping set
/// (`fold_agg` in `src/agg/group/sets.c`).
pub const fn is_rollable_agg(agg: &AggCallSpec) -> bool {
    match agg.kind {
        AggKind::CountStar
        | AggKind::Count
        | AggKind::CountRows
        | AggKind::Grouping
        | AggKind::BoolAnd
        | AggKind::BoolOr => true,
        AggKind::Sum | AggKind::Avg => matches!(
            agg.arg_type,
            VecTag::Bool
                | VecTag::I32
                | VecTag::I64
                | VecTag::Num64
                | VecTag::Num128
                | VecTag::Num256
        ),
        AggKind::Min | AggKind::Max => matches!(
            agg.arg_type,
            VecTag::Bool
                | VecTag::I32
                | VecTag::I64
                | VecTag::F64
                | VecTag::Num64
                | VecTag::Num128
                | VecTag::Str
                | VecTag::Dict32
        ),
        _ => false,
    }
}

/// Chooses the single finest grouping set index from which all other sets can be
/// rolled up (`sift_agg_spec_fold_set` in `src/agg/group/sets.c`).
///
/// Returns `None` if there is only one set, if any aggregate is non-rollable
/// (e.g. `DISTINCT`, `OSA`, `STRING_AGG`, exact float sums), or if no single set
/// contains all keys of every other set.
pub fn choose_fold_set(spec: &GroupSpec) -> Option<usize> {
    let sets = spec.effective_sets();
    if sets.len() < 2 || spec.topk.is_some() {
        return None;
    }
    if !spec.aggs.iter().all(is_rollable_agg) {
        return None;
    }
    for (s, &smask) in sets.iter().enumerate() {
        if sets.iter().all(|&cmask| (cmask & !smask) == 0) {
            return Some(s);
        }
    }
    None
}

/// Builds `ROLLUP(0, 1, ..., n-1)` bitmasks: `[all, all-1, ..., 0]`.
pub fn rollup_masks(nkeys: usize) -> Vec<u64> {
    let mut out = Vec::with_capacity(nkeys + 1);
    for k in (0..=nkeys).rev() {
        let mask = if k == 0 { 0 } else { (1u64 << k) - 1 };
        out.push(mask);
    }
    out
}

/// Builds `CUBE(0, 1, ..., n-1)` bitmasks (all `2^n` subsets, finest first).
pub fn cube_masks(nkeys: usize) -> Vec<u64> {
    let total = 1usize << nkeys.min(12);
    let mut masks: Vec<u64> = (0..total as u64).collect();
    masks.sort_by(|a, b| b.count_ones().cmp(&a.count_ones()).then_with(|| b.cmp(a)));
    masks
}

/// Computes an ordered rollup schedule `(parent_set_idx, target_set_idx)` starting
/// from `fold_set`, processing targets in descending key-count order and selecting
/// the already-populated superset with the fewest groups (`parent_of` in `sets.c`).
pub fn plan_rollup_schedule(
    set_masks: &[u64],
    fold_set: usize,
    set_group_counts: &[usize],
) -> Vec<(usize, usize)> {
    let mut done = vec![false; set_masks.len()];
    done[fold_set] = true;
    let max_nk = set_masks[fold_set].count_ones();
    let mut schedule = Vec::with_capacity(set_masks.len().saturating_sub(1));

    for nk in (0..=max_nk).rev() {
        for t in 0..set_masks.len() {
            if done[t] || set_masks[t].count_ones() != nk {
                continue;
            }
            let tmask = set_masks[t];
            let mut best: Option<usize> = None;
            for p in 0..set_masks.len() {
                if done[p] && (tmask & !set_masks[p]) == 0 {
                    let better = match best {
                        None => true,
                        Some(b) => set_group_counts[p] < set_group_counts[b],
                    };
                    if better {
                        best = Some(p);
                    }
                }
            }
            if let Some(parent) = best {
                schedule.push((parent, t));
                done[t] = true;
            }
        }
    }
    schedule
}
