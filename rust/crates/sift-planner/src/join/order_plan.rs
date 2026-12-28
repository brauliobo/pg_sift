//! Pure-Rust join ordering, EXISTS test-dimension topological scheduling, and
//! raise-order path classification (`src/agg/join/{td_order,raise_order}.c`).

pub const JOIN_KIND_NEST: u8 = 0;
pub const JOIN_KIND_HASH: u8 = 1;
pub const JOIN_KIND_MERGE: u8 = 2;

pub const PG_JOIN_LEFT: i32 = 1;
pub const PG_JOIN_FULL: i32 = 2;
pub const PG_JOIN_RIGHT: i32 = 3;
pub const PG_JOIN_SEMI: i32 = 4;
pub const PG_JOIN_ANTI: i32 = 5;
pub(crate) const PG_JOIN_RIGHT_ANTI: i32 = 7;

/// Mirrors `TdEmptyKind` in `src/agg/join/td_order.c`.
#[repr(u8)]
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum TdEmptyKind {
    Safe = 0,
    All = 1,
    None = 2,
    Unsafe = 3,
}

#[derive(Debug)]
pub struct TdClassifyAboveJoinArgs {
    pub join_kind: u8,
    pub keeps_td_side: bool,
    pub keeps_other_side: bool,
    pub td_outer: bool,
    pub provably_non_empty: bool,
    pub hash_outer_first: bool,
    pub has_single_dim: bool,
    pub strict_clauses_cover: bool,
    pub other_dim_non_empty: bool,
    pub merge_sorts_outer: bool,
    pub merge_has_innersort_and_clauses: bool,
}
/// Classifies empty-input behavior of a join node above a raising test_dim EXISTS probe
/// (`agg/join/td_order.c::above_join_empty`).
pub fn td_classify_above_join(
    TdClassifyAboveJoinArgs {
        join_kind,
        keeps_td_side,
        keeps_other_side,
        td_outer,
        provably_non_empty,
        hash_outer_first,
        has_single_dim,
        strict_clauses_cover,
        other_dim_non_empty,
        merge_sorts_outer,
        merge_has_innersort_and_clauses,
    }: TdClassifyAboveJoinArgs,
) -> (TdEmptyKind, bool) {
    if keeps_td_side {
        return (TdEmptyKind::Safe, false);
    }
    match join_kind {
        JOIN_KIND_NEST => {
            if td_outer {
                (TdEmptyKind::All, false)
            } else if provably_non_empty {
                (TdEmptyKind::Safe, true)
            } else {
                (TdEmptyKind::None, true)
            }
        }
        JOIN_KIND_HASH => {
            if td_outer {
                if provably_non_empty {
                    return (TdEmptyKind::Safe, false);
                }
                if hash_outer_first || !has_single_dim || !strict_clauses_cover {
                    return (TdEmptyKind::Unsafe, false);
                }
                (TdEmptyKind::None, keeps_other_side)
            } else if !hash_outer_first || other_dim_non_empty {
                (TdEmptyKind::All, false)
            } else {
                (TdEmptyKind::None, true)
            }
        }
        JOIN_KIND_MERGE => {
            if td_outer {
                let kind = if merge_sorts_outer {
                    TdEmptyKind::All
                } else {
                    TdEmptyKind::Unsafe
                };
                return (kind, false);
            }
            if !merge_has_innersort_and_clauses {
                return (TdEmptyKind::Unsafe, false);
            }
            if provably_non_empty {
                return (TdEmptyKind::Safe, false);
            }
            if !has_single_dim || !strict_clauses_cover {
                return (TdEmptyKind::Unsafe, false);
            }
            (TdEmptyKind::None, false)
        }
        _ => (TdEmptyKind::Unsafe, false),
    }
}

/// Deterministic Kahn topological sort of `nmain` main dimensions (`topo_sort_main_dims`).
///
/// Edge `a -> b` is bit `b` set in `after[a]`. Writes permutation into `order` and inverse
/// positions into `pos`. Returns `false` if a cycle exists.
pub fn topo_sort_main_dims(
    nmain: usize,
    after: &[u32],
    order: &mut [i32],
    pos: &mut [i32],
) -> bool {
    let mut indeg = [0i32; 32];
    let mut used = [false; 32];
    for &edges in after.iter().take(nmain) {
        for (b, deg) in indeg.iter_mut().enumerate().take(nmain) {
            if ((edges >> b) & 1) != 0 {
                *deg += 1;
            }
        }
    }
    let mut n = 0usize;
    while n < nmain {
        let Some(pick) = (0..nmain).find(|&d| !used[d] && indeg[d] == 0) else {
            return false;
        };
        used[pick] = true;
        pos[pick] = n as i32;
        order[n] = pick as i32;
        n += 1;
        for (b, deg) in indeg.iter_mut().enumerate().take(nmain) {
            if ((after[pick] >> b) & 1) != 0 {
                *deg -= 1;
            }
        }
    }
    true
}

/// Adds test-dim pre/post ordering constraints onto `base_after`, runs topological sort,
/// and computes per-test-dim stages and `min_stage`.
pub fn td_schedule_dims(
    nmain: usize,
    base_after: &[u32],
    pre_masks: &[u32],
    has_post_drop: &[bool],
    order_out: &mut [i32],
    pos_out: &mut [i32],
    stages_out: &mut [i32],
) -> Option<i32> {
    let mut after = [0u32; 32];
    after[..nmain].copy_from_slice(&base_after[..nmain]);
    let nt = pre_masks
        .len()
        .min(has_post_drop.len())
        .min(stages_out.len());
    for t in 0..nt {
        if !has_post_drop[t] {
            continue;
        }
        let pm = pre_masks[t];
        for (a, edges) in after.iter_mut().enumerate().take(nmain) {
            if ((pm >> a) & 1) != 0 {
                for b in 0..nmain {
                    if ((pm >> b) & 1) == 0 {
                        *edges |= 1u32 << b;
                    }
                }
            }
        }
    }
    if !topo_sort_main_dims(nmain, &after, order_out, pos_out) {
        return None;
    }
    let mut min_stage = nmain as i32;
    for t in 0..nt {
        if !has_post_drop[t] {
            stages_out[t] = nmain as i32;
            continue;
        }
        let mut stage = 0i32;
        for (d, &p) in pos_out.iter().enumerate().take(nmain) {
            if ((pre_masks[t] >> d) & 1) != 0 {
                stage = stage.max(p + 1);
            }
        }
        stages_out[t] = stage;
        min_stage = min_stage.min(stage);
    }
    Some(min_stage)
}

/// Returns true when a PostgreSQL join path reads all rows of its `outer` (or inner) side
/// (`agg/join/raise_order.c::join_side_whole`).
#[inline]
pub const fn join_side_whole(
    join_kind: u8,
    join_type: i32,
    outer: bool,
    merge_sorts_outer: bool,
    merge_has_innersort: bool,
    inner_unique: bool,
) -> bool {
    if outer {
        return join_kind != JOIN_KIND_MERGE
            || merge_sorts_outer
            || join_type == PG_JOIN_LEFT
            || join_type == PG_JOIN_FULL
            || join_type == PG_JOIN_ANTI;
    }
    if join_kind == JOIN_KIND_HASH {
        true
    } else if join_kind == JOIN_KIND_MERGE {
        merge_has_innersort
            || join_type == PG_JOIN_RIGHT
            || join_type == PG_JOIN_FULL
            || join_type == PG_JOIN_RIGHT_ANTI
    } else {
        !inner_unique && join_type != PG_JOIN_SEMI && join_type != PG_JOIN_ANTI
    }
}
