//! Pure-Rust empty-dimension fact-read analysis, probe-key-first path analysis,
//! and dimension null-skip / none-mask classification (`src/agg/join/empty_reads.c`).

use crate::join_order_plan::{JOIN_KIND_HASH, JOIN_KIND_MERGE, JOIN_KIND_NEST};
use crate::join_shape_plan::{RelSet, SAGG_J_RANGE_RIGHT, SAGG_J_RIGHT_ANTI, SAGG_J_RIGHT_EQUI};
use crate::star_run_plan::star_emptied_by_dim;

pub const SAGG_EMPTY_NONE: u32 = 0;
pub const SAGG_EMPTY_FIRST: u32 = 1;
pub const SAGG_EMPTY_ALL: u32 = 2;
pub const SAGG_EMPTY_NULLS: u32 = 3;
pub const SAGG_EMPTY_UNKNOWN: u32 = 4;
const EMPTY_NEVER: u32 = SAGG_EMPTY_UNKNOWN + 1;

pub const STEP_SCAN: u8 = 0;
pub const STEP_GATHER: u8 = 2;
pub const STEP_JOIN: u8 = 3;

/// One node along a path's linear spine from root down to the fact relation.
#[derive(Clone, Debug, Default)]
pub struct EmptyPathStep {
    pub step_kind: u8,
    pub join_kind: u8,
    pub outer: bool,
    pub outer_first: bool,
    pub keeps_o: bool,
    pub keeps_s: bool,
    pub hash_keeps_outer: bool,
    pub o_rels: RelSet,
    pub o_is_elem: bool,
    pub o_overlaps_elem: bool,
    pub o_param_null: bool,
    pub s_param_null: bool,
    pub o_ppi_may_raise: bool,
    pub merge_sorts_outer: bool,
    pub merge_has_innersort: bool,
    pub merge_has_clauses: bool,
    pub merge_only_merge_quals: bool,
    pub keys_non_null: bool,
    pub s_fact_serial_seq_scan: bool,
    pub non_empty: bool,
    pub any_row: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EmptyReadsState {
    pub reads: u32,
    pub none_rels: RelSet,
    pub merge_preserved: RelSet,
}

impl EmptyReadsState {
    fn unknown() -> Self {
        Self {
            reads: SAGG_EMPTY_UNKNOWN,
            none_rels: RelSet::default(),
            merge_preserved: RelSet::default(),
        }
    }
}

#[inline]
const fn same_reads(a: u32, b: u32) -> u32 {
    if a == EMPTY_NEVER {
        b
    } else if b == EMPTY_NEVER || a == b {
        a
    } else {
        SAGG_EMPTY_UNKNOWN
    }
}

fn same_state(mut a: EmptyReadsState, b: u32) -> EmptyReadsState {
    a.reads = same_reads(a.reads, b);
    if a.reads == SAGG_EMPTY_UNKNOWN {
        EmptyReadsState::unknown()
    } else {
        a
    }
}

fn eval_join_step(
    st: &EmptyPathStep,
    mut in_s: EmptyReadsState,
    for_probe: bool,
    key_raises: bool,
    track_none: bool,
) -> EmptyReadsState {
    let preserved_merge = !st.outer && st.keeps_o && !st.keeps_s && st.join_kind == JOIN_KIND_MERGE;

    if st.join_kind == JOIN_KIND_NEST && st.outer {
        if st.o_is_elem {
            return in_s;
        }
        if for_probe && key_raises && st.o_overlaps_elem {
            return EmptyReadsState::unknown();
        }
    }

    if for_probe {
        if !key_raises {
            return same_state(in_s, SAGG_EMPTY_NONE);
        }
        if st.join_kind == JOIN_KIND_NEST && st.outer {
            let r = if !st.o_param_null && st.o_ppi_may_raise {
                SAGG_EMPTY_ALL
            } else {
                SAGG_EMPTY_NONE
            };
            return same_state(in_s, r);
        }
        if st.join_kind == JOIN_KIND_MERGE {
            let r = if (st.outer && st.merge_sorts_outer)
                || (!st.outer && st.keeps_s && st.merge_has_innersort)
            {
                SAGG_EMPTY_ALL
            } else {
                SAGG_EMPTY_NONE
            };
            return same_state(in_s, r);
        }
        if st.join_kind == JOIN_KIND_HASH && (st.keeps_s || (!st.outer && !st.outer_first)) {
            return same_state(in_s, SAGG_EMPTY_ALL);
        }
        if st.keeps_o && (st.join_kind == JOIN_KIND_HASH || st.s_param_null) {
            let r = if st.keys_non_null {
                SAGG_EMPTY_NONE
            } else {
                SAGG_EMPTY_NULLS
            };
            return same_state(in_s, r);
        }
        return same_state(in_s, SAGG_EMPTY_NONE);
    }

    if st.keeps_o
        && (!in_s.none_rels.is_empty()
            || (in_s.reads != EMPTY_NEVER
                && in_s.reads != SAGG_EMPTY_ALL
                && !(preserved_merge && !in_s.merge_preserved.is_empty())))
    {
        return EmptyReadsState::unknown();
    }
    if st.keeps_s {
        return in_s;
    }

    let reads = if st.outer && st.outer_first {
        if st.join_kind == JOIN_KIND_NEST
            || (st.join_kind == JOIN_KIND_MERGE && st.merge_sorts_outer)
        {
            SAGG_EMPTY_ALL
        } else if st.s_fact_serial_seq_scan {
            SAGG_EMPTY_FIRST
        } else {
            SAGG_EMPTY_UNKNOWN
        }
    } else if st.outer_first || st.outer {
        SAGG_EMPTY_NONE
    } else {
        SAGG_EMPTY_ALL
    };

    if preserved_merge
        && st.o_rels.len() == 1
        && !(st.any_row && st.merge_has_innersort && st.keys_non_null)
    {
        if !st.merge_has_clauses || !st.o_param_null || !st.merge_only_merge_quals {
            return EmptyReadsState::unknown();
        }
        if st.non_empty {
            return in_s;
        }
        if !st.keys_non_null {
            in_s.merge_preserved.union_assign(&st.o_rels);
        }
        return same_state(in_s, SAGG_EMPTY_NONE);
    }

    if st.non_empty {
        return in_s;
    }

    if st.any_row {
        let ok = if st.join_kind == JOIN_KIND_MERGE {
            st.merge_has_innersort && st.keys_non_null
        } else if st.join_kind == JOIN_KIND_HASH && !st.hash_keeps_outer {
            st.keys_non_null
        } else {
            true
        };
        return if ok {
            same_state(in_s, SAGG_EMPTY_ALL)
        } else {
            EmptyReadsState::unknown()
        };
    }

    if st.o_rels.len() != 1 {
        let res = same_state(in_s, reads);
        return if res.reads == SAGG_EMPTY_ALL && res.none_rels.is_empty() {
            res
        } else {
            EmptyReadsState::unknown()
        };
    }

    if !st.outer
        && !st.keeps_o
        && st.outer_first
        && track_none
        && (st.join_kind == JOIN_KIND_NEST || st.join_kind == JOIN_KIND_HASH)
    {
        if st.o_param_null {
            in_s.none_rels.union_assign(&st.o_rels);
            return in_s;
        }
        return EmptyReadsState::unknown();
    }

    same_state(in_s, reads)
}

/// Decodes a packed `(flags, o_rels)` word triple into an [`EmptyPathStep`].
pub fn decode_empty_step(flags: u32, o_rels: RelSet) -> EmptyPathStep {
    EmptyPathStep {
        step_kind: (flags & 3) as u8,
        join_kind: ((flags >> 2) & 3) as u8,
        outer: (flags & (1 << 4)) != 0,
        outer_first: (flags & (1 << 5)) != 0,
        keeps_o: (flags & (1 << 6)) != 0,
        keeps_s: (flags & (1 << 7)) != 0,
        hash_keeps_outer: (flags & (1 << 8)) != 0,
        o_is_elem: (flags & (1 << 9)) != 0,
        o_overlaps_elem: (flags & (1 << 10)) != 0,
        o_param_null: (flags & (1 << 11)) != 0,
        s_param_null: (flags & (1 << 12)) != 0,
        o_ppi_may_raise: (flags & (1 << 13)) != 0,
        merge_sorts_outer: (flags & (1 << 14)) != 0,
        merge_has_innersort: (flags & (1 << 15)) != 0,
        merge_has_clauses: (flags & (1 << 16)) != 0,
        merge_only_merge_quals: (flags & (1 << 17)) != 0,
        keys_non_null: (flags & (1 << 18)) != 0,
        s_fact_serial_seq_scan: (flags & (1 << 19)) != 0,
        non_empty: (flags & (1 << 20)) != 0,
        any_row: (flags & (1 << 21)) != 0,
        o_rels,
    }
}

/// Evaluates one top-down path spine (reversed internally to fold leaf-to-root).
pub fn eval_empty_reads_path(
    steps_top_down: &[EmptyPathStep],
    for_probe: bool,
    key_raises: bool,
    track_none: bool,
) -> EmptyReadsState {
    let mut acc = EmptyReadsState::unknown();
    for st in steps_top_down.iter().rev() {
        match st.step_kind {
            STEP_SCAN => {
                acc = EmptyReadsState {
                    reads: EMPTY_NEVER,
                    none_rels: RelSet::default(),
                    merge_preserved: RelSet::default(),
                };
            }
            STEP_GATHER => {
                if acc.reads == SAGG_EMPTY_FIRST {
                    acc = EmptyReadsState::unknown();
                }
            }
            STEP_JOIN => {
                acc = eval_join_step(st, acc, for_probe, key_raises, track_none);
            }
            _ => {
                acc = EmptyReadsState::unknown();
            }
        }
    }
    acc
}

fn merge_states(a: EmptyReadsState, b: EmptyReadsState) -> EmptyReadsState {
    if a.merge_preserved != b.merge_preserved || a.none_rels != b.none_rels {
        return EmptyReadsState::unknown();
    }
    same_state(a, b.reads)
}

/// Folds regular + partial candidate path spines (`empty_reads_of`).
pub fn eval_empty_reads_all(
    regular_paths: &[&[EmptyPathStep]],
    partial_paths: &[&[EmptyPathStep]],
    for_probe: bool,
    key_raises: bool,
    track_none: bool,
    subquery_may_vary: bool,
) -> EmptyReadsState {
    let mut acc = match regular_paths.first() {
        Some(first) => eval_empty_reads_path(first, for_probe, key_raises, track_none),
        None => EmptyReadsState::unknown(),
    };
    for path in regular_paths.iter().skip(1) {
        acc = merge_states(
            acc,
            eval_empty_reads_path(path, for_probe, key_raises, track_none),
        );
    }
    for path in partial_paths {
        let mut pr = eval_empty_reads_path(path, for_probe, key_raises, track_none);
        if pr.reads == SAGG_EMPTY_FIRST {
            pr = EmptyReadsState::unknown();
        }
        acc = merge_states(acc, pr);
    }
    if acc.reads == SAGG_EMPTY_FIRST && subquery_may_vary {
        return EmptyReadsState::unknown();
    }
    if acc.reads == EMPTY_NEVER {
        acc.reads = SAGG_EMPTY_NONE;
    }
    if acc.reads != SAGG_EMPTY_NONE {
        acc.merge_preserved = RelSet::default();
    }
    if acc.reads == SAGG_EMPTY_UNKNOWN {
        acc.none_rels = RelSet::default();
    }
    acc
}

#[inline]
pub const fn preserves_only_dim(mode: u32) -> bool {
    matches!(
        mode,
        SAGG_J_RIGHT_EQUI | SAGG_J_RANGE_RIGHT | SAGG_J_RIGHT_ANTI
    )
}

/// Computes `sift_agg_join_dim_null_skip_mask`.
pub fn compute_dim_null_skip_mask(
    dim_modes: &[u32],
    dim_rels: &[RelSet],
    preserved: &RelSet,
) -> u32 {
    if preserved.is_empty() {
        return 0;
    }
    let mut mask = 0u32;
    for (d, (&mode, rels)) in dim_modes.iter().zip(dim_rels.iter()).enumerate() {
        if preserves_only_dim(mode) && rels.is_subset(preserved) {
            mask |= 1u32 << (d as u32);
        }
    }
    mask
}

/// Checks `sift_agg_join_dim_null_skip_supported`.
pub fn dim_null_skip_supported(mask: u32, nkeys: &[i32], has_on: &[bool]) -> bool {
    let n = nkeys.len().min(has_on.len());
    for d in 0..n {
        if (mask & (1u32 << (d as u32))) != 0 && (nkeys[d] == 0 || has_on[d]) {
            return false;
        }
    }
    true
}

/// Computes `sift_agg_join_dim_none_mask`.
pub fn compute_dim_none_mask(
    dim_modes: &[u32],
    dim_rels: &[RelSet],
    none_rels: &RelSet,
) -> Option<u32> {
    if none_rels.is_empty() {
        return Some(0);
    }
    let mut covered = RelSet::default();
    let mut mask = 0u32;
    for (d, (&mode, rels)) in dim_modes.iter().zip(dim_rels.iter()).enumerate() {
        if (star_emptied_by_dim(mode) || preserves_only_dim(mode)) && rels.is_subset(none_rels) {
            mask |= 1u32 << (d as u32);
            covered.union_assign(rels);
        }
    }
    if covered == *none_rels {
        Some(mask)
    } else {
        None
    }
}

pub const PKF_REJECT: i32 = 0;
pub const PKF_ACCEPT: i32 = 1;
pub const PKF_RECURSE_OUTER: i32 = 2;
pub const PKF_RECURSE_INNER: i32 = 3;

/// Classifies one `JoinPath` step inside `path_probe_key_first`.
#[allow(clippy::too_many_arguments)]
pub const fn classify_probe_key_first_join(
    join_kind: u8,
    fact_outer: bool,
    fact_inner: bool,
    fside_singleton: bool,
    outer_param_null: bool,
    inner_param_null: bool,
    hash_outer_first: bool,
    merge_sorts_outer: bool,
    merge_has_innersort: bool,
    first_clause_raising_op: bool,
    nest_inner_raising_probe: bool,
    outer_has_fact_and_dim: bool,
    inner_overlaps_dim: bool,
    inner_has_fact_and_dim: bool,
    outer_overlaps_dim: bool,
) -> i32 {
    if fact_outer || fact_inner {
        if !fside_singleton {
            return PKF_REJECT;
        }
        let ok = match join_kind {
            JOIN_KIND_HASH => outer_param_null && inner_param_null && first_clause_raising_op,
            JOIN_KIND_MERGE => {
                outer_param_null
                    && inner_param_null
                    && ((fact_outer && merge_sorts_outer) || (fact_inner && merge_has_innersort))
                    && first_clause_raising_op
            }
            JOIN_KIND_NEST => fact_outer && outer_param_null && nest_inner_raising_probe,
            _ => false,
        };
        return if ok { PKF_ACCEPT } else { PKF_REJECT };
    }
    if !outer_param_null || !inner_param_null {
        return PKF_REJECT;
    }
    if outer_has_fact_and_dim
        && !inner_overlaps_dim
        && (join_kind == JOIN_KIND_NEST
            || (join_kind == JOIN_KIND_HASH && hash_outer_first)
            || (join_kind == JOIN_KIND_MERGE && merge_sorts_outer))
    {
        return PKF_RECURSE_OUTER;
    }
    if inner_has_fact_and_dim
        && !outer_overlaps_dim
        && join_kind == JOIN_KIND_HASH
        && !hash_outer_first
    {
        return PKF_RECURSE_INNER;
    }
    PKF_REJECT
}

/// Checks `sift_agg_join_lateral_arm_post_join_safe` non-AST preconditions.
pub fn lateral_arm_precheck(
    flags: u32,
    derive_kinds: &[u32],
    svd_arith: u32,
    svd_num_expr: u32,
) -> bool {
    if flags != 0 {
        return false;
    }
    !derive_kinds
        .iter()
        .any(|&k| k == svd_arith || k == svd_num_expr)
}

// Keep unused-import lint clean for mode constants used in tests/callers.
