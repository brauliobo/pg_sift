//! Pure-Rust two-level executor planning, arm-order/mode dispatch, paired-arm rollup verification,
//! and arm-disjointness solver (`src/agg/two/{exec,exec_join,disjoint}.c`).

use crate::plan_cost::{DIM_KIND_INNER, DIM_KIND_LEFT, DIM_KIND_SPINE_LEFT};
use crate::plan_helpers::two_const_bitwise_ok;

/// `SiftTwoKeyKind` discriminants (`src/agg/unnest/cells_two.h`).
pub const STWO_KEY_ELEM: u8 = 1;
pub const STWO_KEY_CONST: u8 = 9;

/// `SiftTwoAggSrc` discriminants (`src/agg/unnest/ffi.h`).
pub use sift_abi::agg::FACT_COUNT as STWO_AGG_FACT_COUNT;
pub const STWO_AGG_BIN_COUNT: u32 = 10;

/// Per-arm execution mode computed by [`select_preagg_arm_mode`].
pub const ARM_RUN_SKIP: u8 = 0;
pub const ARM_RUN_PAIR: u8 = 1;
pub const ARM_RUN_OVERLAP: u8 = 2;
pub const ARM_RUN_DISJOINT: u8 = 3;

/// Summary of one `(arm, key)` expression for [`solve_disjoint_arms`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum DisjointCell<'a> {
    Unknown,
    NullConst,
    ProvenNotNull,
    IntConst(i64),
    BoolConst(bool),
    TextConst(&'a [u8]),
}

/// Checks whether a `(arm_a, arm_b)` pair is provably disjoint on one common key column.
#[must_use]
pub(crate) fn pair_disjoint_on_key(
    a: DisjointCell<'_>,
    b: DisjointCell<'_>,
    a_type: u32,
    text_bytes_eq: bool,
    allow_null_disjoint: bool,
) -> bool {
    match (a, b) {
        (DisjointCell::NullConst, DisjointCell::ProvenNotNull)
        | (DisjointCell::NullConst, DisjointCell::IntConst(_))
        | (DisjointCell::NullConst, DisjointCell::BoolConst(_))
        | (DisjointCell::NullConst, DisjointCell::TextConst(_)) => allow_null_disjoint,
        (DisjointCell::ProvenNotNull, DisjointCell::NullConst)
        | (DisjointCell::IntConst(_), DisjointCell::NullConst)
        | (DisjointCell::BoolConst(_), DisjointCell::NullConst)
        | (DisjointCell::TextConst(_), DisjointCell::NullConst) => true,
        (DisjointCell::IntConst(va), DisjointCell::IntConst(vb)) => {
            two_const_bitwise_ok(a_type, text_bytes_eq) && va != vb
        }
        (DisjointCell::BoolConst(va), DisjointCell::BoolConst(vb)) => {
            two_const_bitwise_ok(a_type, text_bytes_eq) && va != vb
        }
        (DisjointCell::TextConst(va), DisjointCell::TextConst(vb)) => {
            two_const_bitwise_ok(a_type, text_bytes_eq) && text_bytes_eq && va != vb
        }
        _ => false,
    }
}

/// Solves outer-group disjointness across all `narms` arms and `nkeys` valid common keys
/// (`sift_two_disjoint_arms` in `src/agg/two/disjoint.c`).
///
/// `cells` is row-major of length `narms * nkeys`; `cell_types` has the same shape;
/// `text_bytes_eq` has length `nkeys`. Writes `out_disjoint[a] = true` for each arm `a`
/// provably disjoint from every other arm `b != a`.
pub fn solve_disjoint_arms(
    narms: usize,
    nkeys: usize,
    allow_null_disjoint: bool,
    cells: &[DisjointCell<'_>],
    cell_types: &[u32],
    text_bytes_eq: &[bool],
    out_disjoint: &mut [bool],
) {
    for d in out_disjoint.iter_mut().take(narms) {
        *d = false;
    }
    if narms <= 1 || nkeys == 0 {
        return;
    }
    if cells.len() < narms * nkeys
        || cell_types.len() < narms * nkeys
        || text_bytes_eq.len() < nkeys
        || out_disjoint.len() < narms
    {
        return;
    }
    for a in 0..narms {
        let mut all_sep = true;
        for b in 0..narms {
            if b == a {
                continue;
            }
            let mut pair_sep = false;
            for k in 0..nkeys {
                if pair_disjoint_on_key(
                    cells[a * nkeys + k],
                    cells[b * nkeys + k],
                    cell_types[a * nkeys + k],
                    text_bytes_eq[k],
                    allow_null_disjoint,
                ) {
                    pair_sep = true;
                    break;
                }
            }
            if !pair_sep {
                all_sep = false;
                break;
            }
        }
        out_disjoint[a] = all_sep;
    }
}

/// Finds a per-granule `(detail_arm, rollup_arm, sub_ecol)` pair among two non-disjoint arms
/// (`sift_two_find_per_gran_pair` in `src/agg/two/disjoint.c`).
#[allow(clippy::too_many_arguments)]
#[must_use]
pub fn find_per_gran_pair(
    x0: i32,
    x1: i32,
    common_mask: u32,
    k0_kinds: &[u8],
    k0_idx: &[i32],
    k0_null: &[bool],
    k1_kinds: &[u8],
    k1_idx: &[i32],
    k1_null: &[bool],
) -> Option<(i32, i32, i32)> {
    let n = k0_kinds
        .len()
        .min(k0_idx.len())
        .min(k0_null.len())
        .min(k1_kinds.len())
        .min(k1_idx.len())
        .min(k1_null.len())
        .min(32);
    for k in 0..n {
        if ((common_mask >> k) & 1) == 0 {
            continue;
        }
        if k1_kinds[k] == STWO_KEY_CONST && k1_null[k] && k0_kinds[k] == STWO_KEY_ELEM {
            return Some((x0, x1, k0_idx[k]));
        }
        if k0_kinds[k] == STWO_KEY_CONST && k0_null[k] && k1_kinds[k] == STWO_KEY_ELEM {
            return Some((x1, x0, k1_idx[k]));
        }
    }
    None
}

/// Computes `(stored_cells, fold_cells)` for a `TWO_ARM_STORED` arm (`sift_two_arm_cost`).
#[inline]
#[must_use]
pub fn two_arm_stored_cells(arm_rows: f64, stored: f64, gran_rows: f64) -> (f64, f64) {
    let stored_cells = (arm_rows * stored / gran_rows).max(1.0);
    let fold_cells = arm_rows * (1.0 - stored) + stored_cells;
    (stored_cells, fold_cells)
}

/// Checks whether `two_begin` needs a combined multi-dim `dim_slot` (`src/agg/two/exec.c`).
#[inline]
#[must_use]
pub const fn need_combined_dim_slot(ndims: i32, dim0_kind: i32) -> bool {
    ndims >= 2 || (ndims == 1 && dim0_kind != DIM_KIND_INNER && dim0_kind != DIM_KIND_SPINE_LEFT)
}

/// Computes cumulative column offsets for outer dimensions (`two_begin`).
/// Returns the total column count.
#[must_use]
pub fn compute_dim_offsets(ncols: &[i32], offs_out: &mut [i32]) -> i32 {
    let mut total = 0i32;
    for (&nc, off) in ncols.iter().zip(offs_out.iter_mut()) {
        *off = total;
        total += nc;
    }
    total
}

/// Checks whether `two_run_preagg` can run with the outer dimension configuration.
#[inline]
#[must_use]
pub const fn preagg_dims_supported(
    ndims: i32,
    dim0_kind: i32,
    has_post: bool,
    has_match_quals: bool,
) -> bool {
    if ndims == 0 {
        return true;
    }
    ndims == 1
        && (dim0_kind == DIM_KIND_INNER || dim0_kind == DIM_KIND_SPINE_LEFT)
        && !has_post
        && !has_match_quals
}

/// Checks whether the streaming fallback path is eligible (`two_run` in `src/agg/two/exec.c`).
#[inline]
#[must_use]
pub const fn stream_fallback_eligible(ndims: i32, dim0_kind: i32, has_post: bool) -> bool {
    ndims <= 1 && !has_post && (ndims == 0 || dim0_kind != DIM_KIND_LEFT)
}

/// Checks the executor-state eligibility gates for one arm (`preagg_arm_plan` in `exec.c`).
#[allow(clippy::too_many_arguments)]
#[inline]
#[must_use]
pub const fn preagg_arm_state_ok(
    id_attno: i32,
    ran: bool,
    arm_started: bool,
    has_fallback: bool,
    has_spec: bool,
    has_ext: bool,
    ext_unnest: bool,
    par_strategy: i32,
    has_text_index: bool,
    spec_rows: bool,
    spec_topk: i64,
    nsources: i32,
) -> bool {
    id_attno >= 0
        && !ran
        && !arm_started
        && !has_fallback
        && has_spec
        && has_ext
        && ext_unnest
        && par_strategy == 0
        && !has_text_index
        && !spec_rows
        && spec_topk == 0
        && nsources >= 1
}

/// Builds arm execution order placing `(pair_a0, pair_a1)` first when `has_pair` is true
/// (`two_run_preagg` in `src/agg/two/exec.c`).
#[must_use]
pub fn build_preagg_arm_order(
    narms: usize,
    has_pair: bool,
    pair_a0: i32,
    pair_a1: i32,
    order_out: &mut [i32],
) -> usize {
    let mut n = 0usize;
    if has_pair && order_out.len() >= 2 {
        order_out[0] = pair_a0;
        order_out[1] = pair_a1;
        n = 2;
    }
    for a in 0..narms {
        let ai = a as i32;
        if (!has_pair || (ai != pair_a0 && ai != pair_a1)) && n < order_out.len() {
            order_out[n] = ai;
            n += 1;
        }
    }
    n
}

/// Execution plan decision for one arm inside `two_run_preagg`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct PreaggArmDecision {
    pub mode: u8,
    pub defer: bool,
    pub allow_bail: bool,
    pub bail_no_cube: bool,
}

/// Computes the execution mode & bail flags for arm `a` in `two_run_preagg`.
#[allow(clippy::too_many_arguments)]
#[inline]
#[must_use]
pub const fn select_preagg_arm_mode(
    multi: bool,
    is_disjoint: bool,
    has_pair: bool,
    pair_a0: i32,
    pair_a1: i32,
    arm_idx: i32,
    has_fold: bool,
    has_hash: bool,
    run_preagg: bool,
) -> PreaggArmDecision {
    let is_pair = has_pair && (arm_idx == pair_a0 || arm_idx == pair_a1);
    let is_overlap = multi && !is_disjoint && !is_pair;
    let defer = multi && !has_fold;
    if !run_preagg {
        return PreaggArmDecision {
            mode: ARM_RUN_SKIP,
            defer,
            allow_bail: false,
            bail_no_cube: false,
        };
    }
    if is_pair {
        let bail_no_cube = defer && arm_idx == pair_a0;
        PreaggArmDecision {
            mode: ARM_RUN_PAIR,
            defer,
            allow_bail: bail_no_cube,
            bail_no_cube,
        }
    } else if is_overlap {
        PreaggArmDecision {
            mode: ARM_RUN_OVERLAP,
            defer,
            allow_bail: defer,
            bail_no_cube: defer,
        }
    } else {
        PreaggArmDecision {
            mode: ARM_RUN_DISJOINT,
            defer,
            allow_bail: defer || (!multi && !has_hash),
            bail_no_cube: defer,
        }
    }
}

/// Checks whether outer key `k` is present in every grouping set (`two_spine_unique_for_outer`).
#[must_use]
pub fn key_in_all_sets(k: i32, set_masks: &[u32]) -> bool {
    if !(0..32).contains(&k) {
        return false;
    }
    let bit = 1u32 << (k as u32);
    set_masks.iter().all(|&m| (m & bit) != 0)
}

/// Checks scalar/mask metadata invariants of `sift_two_pair_rollup_ok` (`src/agg/two/exec_join.c`).
#[allow(clippy::too_many_arguments)]
#[must_use]
pub fn pair_rollup_meta_ok(
    sub_ecol: i32,
    p0_mapped_raw_leaf: i32,
    p1_mapped_raw_leaf: i32,
    p0_dead_left_dim: i32,
    p1_dead_left_dim: i32,
    p0_mapping_entity_dim: i32,
    p1_mapping_entity_dim: i32,
    p0_lookup_dims: u32,
    p1_lookup_dims: u32,
    p0_lookup_group_pay: &[u32],
    p1_lookup_group_pay: &[u32],
    p0_elem_filter_union: u64,
    p0_n_spine_keys: i32,
    p1_n_spine_keys: i32,
    p0_has_month: bool,
    p1_has_month: bool,
    p0_month_shifted: bool,
    p1_month_shifted: bool,
    p0_month_unit: u32,
    p1_month_unit: u32,
    p0_month_date_rcol: i32,
    p1_month_date_rcol: i32,
    p0_month_iv_pay: i32,
    p1_month_iv_pay: i32,
) -> bool {
    if !(0..64).contains(&sub_ecol) {
        return false;
    }
    if p0_mapped_raw_leaf != p1_mapped_raw_leaf
        || p0_dead_left_dim != p1_dead_left_dim
        || p0_mapping_entity_dim != p1_mapping_entity_dim
        || p0_lookup_dims != p1_lookup_dims
        || p0_lookup_group_pay != p1_lookup_group_pay
    {
        return false;
    }
    if ((p0_elem_filter_union >> (sub_ecol as u32)) & 1) != 0 {
        return false;
    }
    p0_n_spine_keys == p1_n_spine_keys
        && p0_has_month == p1_has_month
        && p0_month_shifted == p1_month_shifted
        && p0_month_unit == p1_month_unit
        && p0_month_date_rcol == p1_month_date_rcol
        && p0_month_iv_pay == p1_month_iv_pay
}

/// Checks one `rewrite_dist_id` aggregate pair in `sift_two_pair_rollup_ok`.
#[allow(clippy::too_many_arguments)]
#[inline]
#[must_use]
pub fn pair_rollup_agg_ok(
    a0_src: u32,
    a1_src: u32,
    a0_has_bin: bool,
    a1_has_bin: bool,
    a0_ecol: i32,
    a1_ecol: i32,
    bin_eq: bool,
    elem_map: &[i32],
) -> bool {
    if a0_src != a1_src {
        return false;
    }
    if a0_src == STWO_AGG_BIN_COUNT {
        let ecol_ok = a0_ecol >= 0
            && (a0_ecol as usize) < elem_map.len()
            && elem_map[a0_ecol as usize] == a1_ecol;
        a0_has_bin == a1_has_bin && ecol_ok && bin_eq
    } else {
        a0_src == STWO_AGG_FACT_COUNT
    }
}

/// Checks the non-PG route/source/elem metadata compatibility in `arms_scan_compatible`.
#[allow(clippy::too_many_arguments)]
#[inline]
#[must_use]
pub const fn arms_scan_meta_compat(
    a_nsources: i32,
    b_nsources: i32,
    a_has_star: bool,
    b_has_star: bool,
    a_has_marker: bool,
    b_has_marker: bool,
    a_has_route: bool,
    b_has_route: bool,
    a_route_keys_null: bool,
    b_route_keys_null: bool,
    routes_same: bool,
    a_route_has_next: bool,
    b_route_has_next: bool,
    a_route_summary_oid: u32,
    b_route_summary_oid: u32,
    a_route_ord: u32,
    b_route_ord: u32,
    a_route_once: bool,
    b_route_once: bool,
    has_multi_fn: bool,
    a_has_router: bool,
    b_has_router: bool,
    a_has_ext: bool,
    b_has_ext: bool,
    a_index_oid: u32,
    b_index_oid: u32,
    a_heap_oid: u32,
    b_heap_oid: u32,
    a_group_leaf: i32,
    b_group_leaf: i32,
    a_elem_fn: u32,
    b_elem_fn: u32,
) -> bool {
    if a_nsources != 1
        || b_nsources != 1
        || a_has_star != b_has_star
        || a_has_marker
        || b_has_marker
        || a_has_route != b_has_route
    {
        return false;
    }
    let star_route = a_has_route && (a_route_keys_null || b_route_keys_null);
    if a_has_route {
        if star_route && (!a_has_star || !b_has_star) {
            return false;
        }
        if !routes_same
            && (!star_route
                || a_route_has_next
                || b_route_has_next
                || a_route_summary_oid != b_route_summary_oid
                || a_route_ord != b_route_ord
                || a_route_once != b_route_once)
        {
            return false;
        }
    }
    has_multi_fn
        && (star_route || a_has_router == b_has_router)
        && a_has_ext
        && b_has_ext
        && a_index_oid == b_index_oid
        && a_heap_oid == b_heap_oid
        && a_group_leaf == b_group_leaf
        && a_elem_fn == b_elem_fn
}
