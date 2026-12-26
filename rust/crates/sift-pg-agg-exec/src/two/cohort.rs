//! Thin C-ABI exports for two-level cohort execution (`src/agg/two/exec_int.h`),
//! backed by `#![forbid(unsafe_code)]` `sift_agg_two::cohort_exec`.

use core::ffi::c_int;

use sift_agg_two::cohort_exec::{
    cohort_effective_dead_dim, cohort_non_stream_fold_action, cohort_plan_stream,
    cohort_star_route_shareable,
};

use crate::guard::{opt_slice, opt_slice_mut};

/// Checks whether two cohort arms have compatible star + route metadata.
pub extern "C" fn sift_rs_two_cohort_star_route_ok(
    lead_has_star: bool,
    cand_has_star: bool,
    lead_ndims: c_int,
    cand_ndims: c_int,
    lead_has_route: bool,
    lead_route_has_keys: bool,
    lead_route_dim: c_int,
    cand_has_route: bool,
    cand_route_has_keys: bool,
    cand_route_dim: c_int,
) -> bool {
    cohort_star_route_shareable(
        lead_has_star,
        cand_has_star,
        lead_ndims,
        cand_ndims,
        lead_has_route,
        lead_route_has_keys,
        lead_route_dim,
        cand_has_route,
        cand_route_has_keys,
        cand_route_dim,
    )
}

/// Computes effective `dead_left_dim` for `sift_two_arm_star_open`.
pub extern "C" fn sift_rs_two_effective_dead_dim(
    dead_left_dim: c_int,
    guard_blocks: bool,
    lookup_relid_valid: bool,
    lookup_skip_unsafe: bool,
) -> c_int {
    cohort_effective_dead_dim(
        dead_left_dim,
        guard_blocks,
        lookup_relid_valid,
        lookup_skip_unsafe,
    )
}

/// Computes streaming positions for cohort arms (`stream_pos[..max_pos]`).
///
/// # Safety
/// `handled` and `needs_stream` must cover `ncohort`; `stream_pos` must cover `max_pos`.
pub unsafe extern "C" fn sift_rs_two_cohort_plan_stream(
    ok_multi: bool,
    cohort_stream_ok: bool,
    ncohort: c_int,
    handled: *const bool,
    needs_stream: *const bool,
    stream_pos: *mut c_int,
    max_pos: c_int,
    nstream_out: *mut c_int,
) -> bool {
    // SAFETY: caller guarantees valid slices for `ncohort` and `max_pos`.
    let (h, ns, sp) = unsafe {
        (
            opt_slice(handled, ncohort.max(0) as usize),
            opt_slice(needs_stream, ncohort.max(0) as usize),
            opt_slice_mut(stream_pos, max_pos.max(0) as usize),
        )
    };
    let (any, nstream) = cohort_plan_stream(ok_multi, cohort_stream_ok, h, ns, sp);
    if !nstream_out.is_null() {
        // SAFETY: `nstream_out` is writable.
        unsafe { *nstream_out = nstream as c_int };
    }
    any
}

/// Returns the non-streaming cohort `TwoFold` finalization action (`0=Keep, 1=Drop, 2=CommitAndClear`).
pub extern "C" fn sift_rs_two_cohort_fold_action(
    fold_was_null: bool,
    fold_non_null: bool,
    any_non_disj_ok: bool,
    n_handled: c_int,
    all_handled_disj: bool,
    any_bailed: bool,
) -> u8 {
    cohort_non_stream_fold_action(
        fold_was_null,
        fold_non_null,
        any_non_disj_ok,
        n_handled,
        all_handled_disj,
        any_bailed,
    ) as u8
}
