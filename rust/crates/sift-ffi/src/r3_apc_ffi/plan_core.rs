//! Live Rust planner costing & rule exports (`r3_apc_ffi::plan_core`),
//! backing `agg/part_prune`, `agg/plan/{ast,invert,rewrite_topk,distinct_key,topn_rows,adaptive_keys,cte_policy,lineage}`.

use core::ffi::c_int;

use sift_cost::r3_plan_cost::part_prune_start_share;
use sift_planner::r3_plan_core::part_prune_outcome;

/// Computes estimated surviving partition share at scan start (`sift_agg_part_prune_start_share`).
pub extern "C" fn sift_rs_part_prune_start_share(
    has_start: bool,
    nparts: c_int,
    all_equal: bool,
    has_array: bool,
    est_arr_len: f64,
    default_ineq_sel: f64,
) -> f64 {
    part_prune_start_share(
        has_start,
        nparts,
        all_equal,
        has_array,
        est_arr_len,
        default_ineq_sel,
    )
}

/// Computes `(parts_none, effective_kept, removed)` after partition pruning (`keep_parts`).
///
/// # Safety
/// Output pointers must be writable.
pub unsafe extern "C" fn sift_rs_part_prune_outcome(
    kept_count: c_int,
    nparts: c_int,
    preserves_dims: bool,
    parts_none_out: *mut bool,
    kept_out: *mut c_int,
    removed_out: *mut c_int,
) {
    let (none, kept, rem) = part_prune_outcome(kept_count, nparts, preserves_dims);
    // SAFETY: output pointers are writable.
    unsafe {
        *parts_none_out = none;
        *kept_out = kept;
        *removed_out = rem;
    }
}
