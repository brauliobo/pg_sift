//! Pure cohort execution decision & outcome state machine for two-level
//! aggregates (`src/agg/two/exec_int.h`), `#![forbid(unsafe_code)]`.

/// Action on the main shared `TwoFold` after a non-streaming cohort run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum CohortFoldAction {
    Keep = 0,
    Drop = 1,
    CommitAndClear = 2,
}

/// Checks whether two cohort arms can share one star-dimension table based on
/// their presence, route-key-free flags, route dimension, and `xdims` match.
#[inline]
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn cohort_star_route_shareable(
    lead_has_star: bool,
    cand_has_star: bool,
    lead_ndims: i32,
    cand_ndims: i32,
    lead_has_route: bool,
    lead_route_has_keys: bool,
    lead_route_dim: i32,
    cand_has_route: bool,
    cand_route_has_keys: bool,
    cand_route_dim: i32,
) -> bool {
    if !lead_has_star || !cand_has_star || lead_ndims != cand_ndims {
        return false;
    }
    let lead_nokeys = lead_has_route && !lead_route_has_keys;
    let cand_nokeys = cand_has_route && !cand_route_has_keys;
    if lead_nokeys || cand_nokeys {
        return lead_nokeys && cand_nokeys && lead_route_dim == cand_route_dim;
    }
    true
}

/// Computes the minimum cohort size worth executing (`narms > 1 ? 2 : 1`).
#[inline]
#[must_use]
pub const fn cohort_min_size(narms: i32) -> i32 {
    if narms > 1 { 2 } else { 1 }
}

/// Resolves the deferred `dead_left_dim` argument for `sift_agg_star_open_deferred`.
#[inline]
#[must_use]
pub const fn cohort_effective_dead_dim(
    dead_left_dim: i32,
    guard_blocks: bool,
    lookup_relid_valid: bool,
    lookup_skip_unsafe: bool,
) -> i32 {
    let d = if guard_blocks { -1 } else { dead_left_dim };
    if d >= 0 && !lookup_relid_valid && lookup_skip_unsafe {
        -1
    } else {
        d
    }
}

/// Plans streaming positions (`stream_pos[..ncohort.min(32)]`) and returns
/// `(any_needs_stream, nstream)`.
#[must_use]
pub fn cohort_plan_stream(
    ok_multi: bool,
    cohort_stream_ok: bool,
    handled: &[bool],
    needs_stream: &[bool],
    stream_pos: &mut [i32],
) -> (bool, usize) {
    let any = ok_multi
        && cohort_stream_ok
        && handled
            .iter()
            .zip(needs_stream.iter())
            .any(|(&h, &ns)| h && ns);
    if !any {
        return (false, 0);
    }
    let mut nstream = 0usize;
    for (i, (&h, &ns)) in handled.iter().zip(needs_stream.iter()).enumerate() {
        if i < stream_pos.len() {
            stream_pos[i] = -1;
        }
        if h && ns && i < stream_pos.len() {
            stream_pos[i] = nstream as i32;
            nstream += 1;
        }
    }
    (true, nstream)
}

/// Computes the final action on the shared `TwoFold` after a non-streaming cohort
/// execution finishes processing all arms.
#[inline]
#[must_use]
pub const fn cohort_non_stream_fold_action(
    fold_was_null: bool,
    fold_non_null: bool,
    any_non_disj_ok: bool,
    n_handled: i32,
    all_handled_disj: bool,
    any_bailed: bool,
) -> CohortFoldAction {
    if !fold_was_null || !fold_non_null {
        return CohortFoldAction::Keep;
    }
    if !any_non_disj_ok {
        return CohortFoldAction::Drop;
    }
    if n_handled > 0 && all_handled_disj && any_bailed {
        CohortFoldAction::CommitAndClear
    } else {
        CohortFoldAction::Keep
    }
}
