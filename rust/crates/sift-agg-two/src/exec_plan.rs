//! Pure-Rust two-level executor planning, arm-order/mode dispatch, paired-arm rollup verification,
//! and arm-disjointness solver (`src/agg/two/{exec,exec_join,disjoint}.c`).

use crate::plan::two_const_bitwise_ok;
use crate::plan_cost::{DIM_KIND_INNER, DIM_KIND_LEFT, DIM_KIND_SPINE_LEFT};

/// `SiftTwoKeyKind` discriminants (`src/agg/two/ffi.h`).
pub const STWO_KEY_ELEM: u8 = 1;
pub const STWO_KEY_CONST: u8 = 9;

/// `SiftTwoAggSrc` discriminants (`src/agg/expr/pg.h`).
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

#[derive(Debug)]
pub struct FindPerGranPairArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub x0: i32,
    pub x1: i32,
    pub common_mask: u32,
    pub k0_kinds: &'a0 [u8],
    pub k0_idx: &'a1 [i32],
    pub k0_null: &'a2 [bool],
    pub k1_kinds: &'a3 [u8],
    pub k1_idx: &'a4 [i32],
    pub k1_null: &'a5 [bool],
}
/// Finds a per-granule `(detail_arm, rollup_arm, sub_ecol)` pair among two non-disjoint arms
/// (`sift_two_find_per_gran_pair` in `src/agg/two/disjoint.c`).
#[must_use]
pub fn find_per_gran_pair(
    FindPerGranPairArgs {
        x0,
        x1,
        common_mask,
        k0_kinds,
        k0_idx,
        k0_null,
        k1_kinds,
        k1_idx,
        k1_null,
    }: FindPerGranPairArgs<'_, '_, '_, '_, '_, '_>,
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

#[derive(Debug)]
pub struct PreaggArmStateOkArgs {
    pub id_attno: i32,
    pub ran: bool,
    pub arm_started: bool,
    pub has_fallback: bool,
    pub has_spec: bool,
    pub has_ext: bool,
    pub ext_unnest: bool,
    pub par_strategy: i32,
    pub has_text_index: bool,
    pub spec_rows: bool,
    pub spec_topk: i64,
    pub nsources: i32,
}
/// Checks the executor-state eligibility gates for one arm (`preagg_arm_plan` in `exec.c`).
#[inline]
#[must_use]
pub const fn preagg_arm_state_ok(
    PreaggArmStateOkArgs {
        id_attno,
        ran,
        arm_started,
        has_fallback,
        has_spec,
        has_ext,
        ext_unnest,
        par_strategy,
        has_text_index,
        spec_rows,
        spec_topk,
        nsources,
    }: PreaggArmStateOkArgs,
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

#[derive(Debug)]
pub struct SelectPreaggArmModeArgs {
    pub multi: bool,
    pub is_disjoint: bool,
    pub has_pair: bool,
    pub pair_a0: i32,
    pub pair_a1: i32,
    pub arm_idx: i32,
    pub has_fold: bool,
    pub has_hash: bool,
    pub run_preagg: bool,
}
/// Computes the execution mode & bail flags for arm `a` in `two_run_preagg`.
#[must_use]
pub const fn select_preagg_arm_mode(
    SelectPreaggArmModeArgs {
        multi,
        is_disjoint,
        has_pair,
        pair_a0,
        pair_a1,
        arm_idx,
        has_fold,
        has_hash,
        run_preagg,
    }: SelectPreaggArmModeArgs,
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

#[derive(Debug)]
pub struct PairRollupMetaOkArgs<'a0, 'a1> {
    pub sub_ecol: i32,
    pub p0_mapped_raw_leaf: i32,
    pub p1_mapped_raw_leaf: i32,
    pub p0_dead_left_dim: i32,
    pub p1_dead_left_dim: i32,
    pub p0_mapping_entity_dim: i32,
    pub p1_mapping_entity_dim: i32,
    pub p0_lookup_dims: u32,
    pub p1_lookup_dims: u32,
    pub p0_lookup_group_pay: &'a0 [u32],
    pub p1_lookup_group_pay: &'a1 [u32],
    pub p0_elem_filter_union: u64,
    pub p0_n_spine_keys: i32,
    pub p1_n_spine_keys: i32,
    pub p0_has_month: bool,
    pub p1_has_month: bool,
    pub p0_month_shifted: bool,
    pub p1_month_shifted: bool,
    pub p0_month_unit: u32,
    pub p1_month_unit: u32,
    pub p0_month_date_rcol: i32,
    pub p1_month_date_rcol: i32,
    pub p0_month_iv_pay: i32,
    pub p1_month_iv_pay: i32,
}
/// Checks scalar/mask metadata invariants of `sift_two_pair_rollup_ok` (`src/agg/two/exec_join.c`).
#[must_use]
pub fn pair_rollup_meta_ok(
    PairRollupMetaOkArgs {
        sub_ecol,
        p0_mapped_raw_leaf,
        p1_mapped_raw_leaf,
        p0_dead_left_dim,
        p1_dead_left_dim,
        p0_mapping_entity_dim,
        p1_mapping_entity_dim,
        p0_lookup_dims,
        p1_lookup_dims,
        p0_lookup_group_pay,
        p1_lookup_group_pay,
        p0_elem_filter_union,
        p0_n_spine_keys,
        p1_n_spine_keys,
        p0_has_month,
        p1_has_month,
        p0_month_shifted,
        p1_month_shifted,
        p0_month_unit,
        p1_month_unit,
        p0_month_date_rcol,
        p1_month_date_rcol,
        p0_month_iv_pay,
        p1_month_iv_pay,
    }: PairRollupMetaOkArgs<'_, '_>,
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

#[derive(Debug)]
pub struct PairRollupAggOkArgs<'a0> {
    pub a0_src: u32,
    pub a1_src: u32,
    pub a0_has_bin: bool,
    pub a1_has_bin: bool,
    pub a0_ecol: i32,
    pub a1_ecol: i32,
    pub bin_eq: bool,
    pub elem_map: &'a0 [i32],
}
/// Checks one `rewrite_dist_id` aggregate pair in `sift_two_pair_rollup_ok`.
#[inline]
#[must_use]
pub fn pair_rollup_agg_ok(
    PairRollupAggOkArgs {
        a0_src,
        a1_src,
        a0_has_bin,
        a1_has_bin,
        a0_ecol,
        a1_ecol,
        bin_eq,
        elem_map,
    }: PairRollupAggOkArgs<'_>,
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

#[derive(Debug)]
pub struct ArmsScanMetaCompatArgs {
    pub a_nsources: i32,
    pub b_nsources: i32,
    pub a_has_star: bool,
    pub b_has_star: bool,
    pub a_has_marker: bool,
    pub b_has_marker: bool,
    pub a_has_route: bool,
    pub b_has_route: bool,
    pub a_route_keys_null: bool,
    pub b_route_keys_null: bool,
    pub routes_same: bool,
    pub a_route_has_next: bool,
    pub b_route_has_next: bool,
    pub a_route_summary_oid: u32,
    pub b_route_summary_oid: u32,
    pub a_route_ord: u32,
    pub b_route_ord: u32,
    pub a_route_once: bool,
    pub b_route_once: bool,
    pub has_multi_fn: bool,
    pub a_has_router: bool,
    pub b_has_router: bool,
    pub a_has_ext: bool,
    pub b_has_ext: bool,
    pub a_index_oid: u32,
    pub b_index_oid: u32,
    pub a_heap_oid: u32,
    pub b_heap_oid: u32,
    pub a_group_leaf: i32,
    pub b_group_leaf: i32,
    pub a_elem_fn: u32,
    pub b_elem_fn: u32,
}
/// Checks the non-PG route/source/elem metadata compatibility in `arms_scan_compatible`.
#[must_use]
pub const fn arms_scan_meta_compat(
    ArmsScanMetaCompatArgs {
        a_nsources,
        b_nsources,
        a_has_star,
        b_has_star,
        a_has_marker,
        b_has_marker,
        a_has_route,
        b_has_route,
        a_route_keys_null,
        b_route_keys_null,
        routes_same,
        a_route_has_next,
        b_route_has_next,
        a_route_summary_oid,
        b_route_summary_oid,
        a_route_ord,
        b_route_ord,
        a_route_once,
        b_route_once,
        has_multi_fn,
        a_has_router,
        b_has_router,
        a_has_ext,
        b_has_ext,
        a_index_oid,
        b_index_oid,
        a_heap_oid,
        b_heap_oid,
        a_group_leaf,
        b_group_leaf,
        a_elem_fn,
        b_elem_fn,
    }: ArmsScanMetaCompatArgs,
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
