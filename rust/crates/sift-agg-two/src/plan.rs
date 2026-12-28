//! Safe Rust two-level cost, disjointness, explain-stats, and dead-dim helpers
//! (`src/agg/two/{cost,disjoint,exec_join}.c`, `src/agg/unnest/cells_two_dead.c`).

use sift_abi::pg::{BOOLOID, INT2OID, INT4OID, INT8OID, TEXTOID, VARCHAROID};
const SIFT_HT_MAX_LOAD_NUM: u64 = 7;
const SIFT_HT_MAX_LOAD_DEN: u64 = 8;
const SIFT_HT_MIN_SLOTS: u64 = 64;
use sift_abi::agg::SIFT_VEC_LEN;
const SIFT_AGG_SLOT64_SIZE: f64 = 64.0;
const AGG_ACC_SIZE: f64 = 24.0;

// SiftTwoBinOp codes (`src/agg/expr/pg.h`)
const STWO_PRED_LT: u8 = 2;
const STWO_PRED_LE: u8 = 3;
const STWO_PRED_EQ: u8 = 4;
const STWO_PRED_GE: u8 = 5;
const STWO_PRED_GT: u8 = 6;
const STWO_PRED_NE: u8 = 7;

/// Per-key descriptor passed to [`two_gen_fits_bytes`].
#[derive(Clone, Copy, Debug)]
pub struct TwoGenKeyMeta {
    pub is_generic: bool,
    pub is_text: bool,
    pub typbyval: bool,
    pub avg_width: i32,
}

/// Computes `sift_two_gen_fits` memory estimate for generic-key two-level plans (`src/agg/two/cost.c`).
///
/// Returns `true` when estimated memory fits within `avail`.
pub fn two_gen_fits_generic_keys(
    keyed_sets: i32,
    naggs: i32,
    ngenref: i32,
    cells: f64,
    groups: f64,
    avail: f64,
    keys: &[TwoGenKeyMeta],
) -> bool {
    let ks = keyed_sets.max(1) as f64;
    let g_set = cells.max(1.0).max(groups / ks);
    if g_set >= (1u64 << 30) as f64 {
        return false;
    }
    let need_slots =
        ((g_set * (SIFT_HT_MAX_LOAD_DEN as f64) / (SIFT_HT_MAX_LOAD_NUM as f64)).ceil() as u64)
            .max(SIFT_HT_MIN_SLOTS);
    let ht_cap = need_slots.next_power_of_two();
    let grow_at = ht_cap * SIFT_HT_MAX_LOAD_NUM / SIFT_HT_MAX_LOAD_DEN;
    let g_ceil = g_set.ceil() as u64;
    let ext_cap = if naggs > 1 {
        g_ceil.max(SIFT_HT_MIN_SLOTS).next_power_of_two()
    } else {
        0
    };
    let ht_mult = if g_ceil.saturating_add(SIFT_VEC_LEN as u64) > grow_at {
        3.0
    } else {
        1.0
    };
    let set_bytes = ht_mult * (ht_cap as f64) * (SIFT_AGG_SLOT64_SIZE + 1.0)
        + (ext_cap as f64) * (naggs.max(0) as f64) * AGG_ACC_SIZE;
    let vcap = g_ceil.max(64).next_power_of_two();
    let tslots = ((g_set * 2.0).ceil() as u64 + 1)
        .max(64)
        .next_power_of_two();

    let mut wide_per_group = 0.0;
    if keys.len() > 1 {
        for k in keys {
            wide_per_group += if !k.is_generic && k.is_text {
                4.0 + (k.avg_width.max(16) as f64)
            } else {
                8.0
            };
        }
    }
    let mut bytes = ks
        * (set_bytes
            + if keys.len() > 1 {
                g_set * wide_per_group
            } else {
                0.0
            });
    for k in keys {
        if !k.is_generic {
            continue;
        }
        let w = if k.typbyval {
            0.0
        } else {
            k.avg_width.max(24) as f64
        };
        let raw_w = k.avg_width.max(8) as f64;
        bytes += (SIFT_VEC_LEN as f64) * 8.0
            + g_set * w
            + (vcap as f64) * 12.0
            + (tslots as f64) * 4.0
            + if raw_w > 8.0 { g_set * raw_w } else { 0.0 }
            + (vcap as f64) * 24.0
            + (tslots as f64) * 4.0;
    }
    bytes += 1024.0 + (ngenref.max(0) as f64) * 8192.0 + g_set * ks * 128.0;
    bytes <= avail
}

/// Computes available memory for `sift_two_gen_fits` after reserving distinct budget.
#[inline]
pub fn two_gen_avail_mem(hash_limit: u64, work_mem_kb: i32, has_dist: bool) -> f64 {
    let budget = hash_limit as f64;
    if has_dist {
        budget - (budget / 2.0).min((work_mem_kb as f64) * 1024.0)
    } else {
        budget
    }
}

/// Computes `sift_two_gen_fits` when `keyed_sets == 0`.
#[inline]
pub fn two_gen_unkeyed_fits(ngenref: i32, nsets: i32, avail: f64) -> bool {
    1024.0 + (ngenref.max(0) as f64) * 8192.0 + (nsets.max(1) as f64) * 128.0 <= avail
}

/// Computes `common_mask` across grouping sets (`sift_two_disjoint_arms` & `sift_two_find_per_gran_pair`).
pub fn two_common_key_mask(nkeys: i32, set_masks: &[u32]) -> u32 {
    if nkeys <= 0 {
        return 0;
    }
    if set_masks.is_empty() {
        return if nkeys >= 32 {
            u32::MAX
        } else {
            (1u32 << (nkeys as u32)) - 1
        };
    }
    let mut mask = set_masks[0];
    for &m in &set_masks[1..] {
        mask &= m;
    }
    mask
}

/// Checks whether a constant OID can be compared bitwise for arm disjointness (`const_bitwise_ok`).
#[inline]
pub const fn two_const_bitwise_ok(const_type: u32, text_bytes_eq: bool) -> bool {
    match const_type {
        INT2OID | INT4OID | INT8OID | BOOLOID => true,
        TEXTOID | VARCHAROID => text_bytes_eq,
        _ => false,
    }
}

/// Computes blended cost for a stored/scope arm (`two_arm_stored_blend`).
#[inline]
pub fn two_arm_stored_blend(
    stored: f64,
    stored_read_cost: f64,
    stream_cost: f64,
    children_cost: f64,
) -> f64 {
    stored * (children_cost + stored_read_cost) + (1.0 - stored) * stream_cost
}

/// Computes scope arm `(fold_cells, total_cost)`.
#[inline]
pub fn two_arm_scope_cost(
    arm_rows: f64,
    stored: f64,
    read_cost: f64,
    stream_cost: f64,
) -> (f64, f64) {
    let fold_cells = stored + arm_rows * (1.0 - stored);
    let cost = two_arm_stored_blend(stored, read_cost, stream_cost, 0.0);
    (fold_cells, cost)
}

/// Computes stored-preagg arm fallback cost when no summary read cost applies.
#[inline]
pub fn two_arm_stored_fallback_cost(
    cp_total_cost: f64,
    cp_rows: f64,
    cpu_tuple_cost: f64,
    stored: f64,
) -> f64 {
    (cp_total_cost - cp_rows * cpu_tuple_cost * (0.5 + 0.5 * stored)).max(0.0)
}

/// Computes raw arm cost.
#[inline]
pub fn two_arm_raw_cost(cp_total_cost: f64, cp_rows: f64, cpu_tuple_cost: f64) -> f64 {
    (cp_total_cost - cp_rows * cpu_tuple_cost * 0.5).max(0.0)
}

/// Maps comparison operator name to `SiftTwoBinOp`, optionally flipped (`two_bin_op_of`).
pub fn two_bin_op_of_name(name: &[u8], swapped: bool) -> Option<u8> {
    let (op, reversed_op) = match name {
        b"<" => (STWO_PRED_LT, STWO_PRED_GT),
        b"<=" => (STWO_PRED_LE, STWO_PRED_GE),
        b"=" => (STWO_PRED_EQ, STWO_PRED_EQ),
        b">=" => (STWO_PRED_GE, STWO_PRED_LE),
        b">" => (STWO_PRED_GT, STWO_PRED_LT),
        b"<>" => (STWO_PRED_NE, STWO_PRED_NE),
        _ => return None,
    };
    Some(if swapped { reversed_op } else { op })
}

/// Computes `mapping_entity_dim`: returns the unique dim index in `dims` referenced by
/// `dead_lookup` keys (`key_mask`), or `-1` if 0 or >1 dims match.
pub fn two_mapping_entity_dim(
    key_mask: u32,
    key_srcs: &[u32],
    key_dims: &[i32],
    max_dims: i32,
    dims: u32,
) -> i32 {
    const SAGG_SRC_DIM: u32 = 1;
    let mut entity_dims = 0u32;
    let mut m = key_mask;
    while m != 0 {
        let idx = m.trailing_zeros() as usize;
        m &= m - 1;
        if idx < key_srcs.len()
            && idx < key_dims.len()
            && key_srcs[idx] == SAGG_SRC_DIM
            && key_dims[idx] >= 0
            && key_dims[idx] < max_dims
        {
            entity_dims |= dims & (1u32 << (key_dims[idx] as u32));
        }
    }
    if entity_dims.count_ones() == 1 {
        entity_dims.trailing_zeros() as i32
    } else {
        -1
    }
}

/// Checks whether any arm in `SiftAggExt` has a star join preserving the dimension side.
/// `SAGG_J_RIGHT_EQUI = 6`, `SAGG_J_FULL_EQUI = 7`, `SAGG_J_RANGE_RIGHT = 10`, `SAGG_J_RIGHT_ANTI = 11`.
#[inline]
pub fn two_ext_preserves_any_dim(dim_modes: &[u32]) -> bool {
    dim_modes.iter().any(|&m| matches!(m, 6 | 7 | 10 | 11))
}

/// Checks whether a star join mode preserves fact rows (`LEFT=2, FULL=7, RANGE_LEFT=12`).
#[inline]
pub const fn star_keeps_fact(mode: u32) -> bool {
    matches!(mode, 2 | 7 | 12)
}

#[derive(Debug)]
pub struct TwoExplainHasNonzeroArgs {
    pub grans_scanned: u64,
    pub grans_pruned_zone: u64,
    pub grans_pruned_skip: u64,
    pub grans_pruned_search: u64,
    pub grans_pruned_dict: u64,
    pub grans_pruned_router: u64,
    pub grans_preagg: u64,
    pub spill_count: u64,
    pub peak_mem_bytes: u64,
    pub budget_mem_bytes: u64,
}
/// Checks whether `SiftTwoExplainStats` has any non-zero explain fields (`sift_two_explain_arms`).
#[inline]
pub const fn two_explain_has_nonzero(
    TwoExplainHasNonzeroArgs {
        grans_scanned,
        grans_pruned_zone,
        grans_pruned_skip,
        grans_pruned_search,
        grans_pruned_dict,
        grans_pruned_router,
        grans_preagg,
        spill_count,
        peak_mem_bytes,
        budget_mem_bytes,
    }: TwoExplainHasNonzeroArgs,
) -> bool {
    (grans_scanned
        | grans_pruned_zone
        | grans_pruned_skip
        | grans_pruned_search
        | grans_pruned_dict
        | grans_pruned_router
        | grans_preagg
        | spill_count
        | peak_mem_bytes
        | budget_mem_bytes)
        != 0
}

#[derive(Debug)]
pub struct TwoInnerSpecHeaderOkArgs {
    pub allow_ext: bool,
    pub allow_month: bool,
    pub allow_vqual: bool,
    pub nfilters: i32,
    pub nbins: i32,
    pub nfuncs: i32,
    pub nderive: i32,
    pub nsets: i32,
    pub has_text_queries: bool,
    pub has_jsonqual: bool,
    pub has_vqual: bool,
    pub has_genref: bool,
    pub constant_groups: bool,
    pub lock_k: i32,
    pub rows: bool,
    pub affine: bool,
    pub tid_range: bool,
    pub has_indexqual: bool,
}
/// Checks `two_inner_ok` spec-level header flags (`src/agg/unnest/cells_two.c`).
#[inline]
pub const fn two_inner_spec_header_ok(
    TwoInnerSpecHeaderOkArgs {
        allow_ext,
        allow_month,
        allow_vqual,
        nfilters,
        nbins,
        nfuncs,
        nderive,
        nsets,
        has_text_queries,
        has_jsonqual,
        has_vqual,
        has_genref,
        constant_groups,
        lock_k,
        rows,
        affine,
        tid_range,
        has_indexqual,
    }: TwoInnerSpecHeaderOkArgs,
) -> bool {
    !((!allow_ext && nfilters != 0)
        || nbins > if allow_month { 1 } else { 0 }
        || nfuncs != 0
        || (!allow_ext && nderive != 0)
        || nderive > 32
        || nsets != 0
        || has_text_queries
        || has_jsonqual
        || (!allow_vqual && has_vqual)
        || has_genref
        || constant_groups
        || lock_k != 0
        || rows
        || affine
        || tid_range
        || has_indexqual)
}

#[derive(Debug)]
pub struct TwoPlanHeaderOkArgs {
    pub allow_ext: bool,
    pub outer_naggs: i32,
    pub outer_nkeys: i32,
    pub inner_nkeys: i32,
    pub outer_nfilters: i32,
    pub outer_nbins: i32,
    pub outer_nfuncs: i32,
    pub outer_nsets: i32,
    pub outer_nderive: i32,
    pub outer_constant_groups: bool,
    pub outer_lock_k: i32,
}
/// Checks `plan_two_cells` outer/inner header flags (`src/agg/unnest/cells_two.c`).
#[inline]
pub const fn two_plan_header_ok(
    TwoPlanHeaderOkArgs {
        allow_ext,
        outer_naggs,
        outer_nkeys,
        inner_nkeys,
        outer_nfilters,
        outer_nbins,
        outer_nfuncs,
        outer_nsets,
        outer_nderive,
        outer_constant_groups,
        outer_lock_k,
    }: TwoPlanHeaderOkArgs,
) -> bool {
    const SIFT_TWO_CELLS_MAX_AGGS: i32 = 64;
    const SIFT_AGG_MAX_KEYS: i32 = sift_abi::agg::MAX_GROUP_KEYS as i32;
    outer_naggs >= 1
        && outer_naggs <= SIFT_TWO_CELLS_MAX_AGGS
        && outer_nkeys <= SIFT_AGG_MAX_KEYS
        && inner_nkeys <= SIFT_AGG_MAX_KEYS
        && outer_nfilters == 0
        && outer_nbins == 0
        && (allow_ext || (outer_nfuncs == 0 && outer_nsets == 0))
        && outer_nderive == 0
        && !outer_constant_groups
        && outer_lock_k == 0
}

/// Maps an outer `AVG`/`SUM`/`MIN`/`MAX` over an inner element aggregate (`two_map_agg` tail).
/// Returns `(SiftTwoAggSrc, ecol)` or `(0, 0)` when unsupported.
pub const fn two_map_inner_elem_agg(
    oa_kind: u32,
    oa_typid: u32,
    oa_cls: u32,
    ia_kind: u32,
    ia_src: u32,
    ia_slot: i32,
) -> (u32, i32) {
    use sift_abi::agg::{SAGG_AVG, SAGG_COUNT, SAGG_MAX, SAGG_MIN, SAGG_SUM};

    const SAGG_SRC_ELEM: u32 = 2;
    use sift_abi::agg::{SAGG_C_F64, SAGG_C_I32, SAGG_C_I64};

    const STWO_AGG_FACT_AVG: u32 = 4;
    const STWO_AGG_ELEM_SUM: u32 = 5;
    const STWO_AGG_ELEM_SUM_AVG: u32 = 6;
    const STWO_AGG_ELEM_MINMAX: u32 = 7;
    const STWO_AGG_ELEM_CNT_COL: u32 = 9;

    if ia_src != SAGG_SRC_ELEM {
        return (0, 0);
    }
    if ia_kind == SAGG_AVG && oa_cls == SAGG_C_F64 {
        return (STWO_AGG_FACT_AVG, ia_slot);
    }
    let num_cls = matches!(oa_cls, SAGG_C_I32 | SAGG_C_I64 | SAGG_C_F64);
    if ia_kind == SAGG_SUM && (oa_kind == SAGG_SUM || oa_kind == SAGG_AVG) && num_cls {
        let src = if oa_kind == SAGG_SUM {
            STWO_AGG_ELEM_SUM
        } else {
            STWO_AGG_ELEM_SUM_AVG
        };
        return (src, ia_slot);
    }
    if ((oa_kind == SAGG_MIN && ia_kind == SAGG_MIN)
        || (oa_kind == SAGG_MAX && ia_kind == SAGG_MAX))
        && num_cls
    {
        return (STWO_AGG_ELEM_MINMAX, ia_slot);
    }
    if (oa_kind == SAGG_SUM || oa_kind == SAGG_AVG) && ia_kind == SAGG_COUNT && oa_typid == INT8OID
    {
        return (STWO_AGG_ELEM_CNT_COL, ia_slot);
    }
    (0, 0)
}

/// Checks whether any dimension in `guard_dims` guards `d` (`sift_two_arm_star_open`).
#[inline]
pub fn two_guard_blocks_dim(guard_dims: &[u32], d: i32) -> bool {
    if !(0..32).contains(&d) {
        return false;
    }
    let bit = 1u32 << (d as u32);
    guard_dims.iter().any(|&g| (g & bit) != 0)
}

#[derive(Debug)]
pub struct TwoCoversAllArgs<'a0, 'a1> {
    pub inner_elem: u64,
    pub common_elem: u64,
    pub inner_rdim: u32,
    pub common_rdim: u32,
    pub inner_month: bool,
    pub common_month: bool,
    pub multi_in_collapses: bool,
    pub outer_nsets: i32,
    pub lookup_group_pay: &'a0 [u32],
    pub outer_lookup_pay: &'a1 [u32],
}
/// Computes `covers_all` in `plan_two_cells` (`src/agg/unnest/cells_two.c`).
pub fn two_covers_all(
    TwoCoversAllArgs {
        inner_elem,
        common_elem,
        inner_rdim,
        common_rdim,
        inner_month,
        common_month,
        multi_in_collapses,
        outer_nsets,
        lookup_group_pay,
        outer_lookup_pay,
    }: TwoCoversAllArgs<'_, '_>,
) -> bool {
    if (inner_elem & !common_elem) != 0
        || (inner_rdim & !common_rdim) != 0
        || (inner_month && !common_month)
        || multi_in_collapses
    {
        return false;
    }
    if outer_nsets == 0 {
        for (&gp, &op) in lookup_group_pay.iter().zip(outer_lookup_pay.iter()) {
            if (gp & !op) != 0 {
                return false;
            }
        }
    }
    true
}
