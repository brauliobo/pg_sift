//! Pure-Rust scope summary target compilation, Top-N shape/order/tie/output
//! planning, JSONB measure cast retry, and dim-join filter encoding
//! (`src/agg/scope/{plan,plan_ext}.c`).

use crate::dim::make_dim_fclause;
use crate::map_each::{BT_LESS, OID_FLOAT4, OID_FLOAT8, OID_NUMERIC};
use crate::union_probe::{OID_INT2, OID_INT4, OID_INT8};
use crate::window::{BT_GREATER, GRAIN_WEEK, OID_DATE, OID_TIMESTAMP, OID_TIMESTAMPTZ};

/// PG function OIDs (`utils/fmgroids.h`).
const FN_NUMERIC_JSONB: u32 = 3449;
const FN_FLOAT8_JSONB: u32 = 2580;
const FN_INT8_JSONB: u32 = 3452;

/// `SiftColStore` ordinals (`src/col/ffi.h`).
const COLS_INT: u32 = 1;
const COLS_F4: u32 = 2;
const COLS_F8: u32 = 3;

use sift_abi::agg::{SAGG_AVG, SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_SUM};

/// `ScopeTimeGrain` ordinals (`src/agg/star/ffi.h`).
pub(crate) const GRAIN_DAY: u8 = 2;

/// `SCOPE_FCLAUSE_*` constants (`src/agg/scope/{scope,ext}.h`).
pub(crate) const FCLAUSE_DIST_DIM: i32 = 0x0400;
const FCLAUSE_DIM_JOIN_FLT: i32 = 0xA000;

/// `SCOPE_TOPK_MAX` (`src/agg/star/ffi.h`).
pub const SCOPE_TOPK_MAX: i64 = 1000;

#[inline]
pub const fn is_int_oid(t: u32) -> bool {
    matches!(t, OID_INT2 | OID_INT4 | OID_INT8)
}

/// Validates aggregate measure argument type compatibility (`plan.c::compile_agg_arg`).
#[inline]
pub const fn compile_agg_arg_ok(
    kind: u32,
    is_f8_leaf: bool,
    arg_is_f64: bool,
    exact_float: bool,
    arg_typid: u32,
) -> bool {
    if kind == SAGG_COUNT {
        return true;
    }
    if is_f8_leaf || arg_is_f64 {
        return !exact_float || (kind != SAGG_SUM && kind != SAGG_AVG);
    }
    is_int_oid(arg_typid) || arg_typid == OID_NUMERIC
}

/// Checks whether `count(col)` / `count(DISTINCT pk)` can be folded to `count(*)` (`plan.c::rows_counted`).
#[inline]
pub const fn rows_counted_ok(
    kind: u32,
    by_key: bool,
    key_given: bool,
    key_array: bool,
    once: bool,
    distinct_key_of_row: bool,
) -> bool {
    if kind == SAGG_COUNT {
        return true;
    }
    if kind == SAGG_COUNT_DISTINCT {
        return (by_key || (key_given && !key_array) || once) && distinct_key_of_row;
    }
    false
}

/// Computes column permutation ordering `scan_tlist` like `target->exprs` (`plan.c::order_like_target`).
///
/// `target_matches` holds the matched `scan_tlist` index (`0..ncols`, or `-1` if unmatched)
/// for each expression in `target->exprs`. Writes permutation into `perm_out` and reordered
/// column codes into `cols_out`. Returns `ncols`.
pub fn order_like_target_perm(
    target_matches: &[i32],
    cols_in: &[i32],
    perm_out: &mut [i32],
    cols_out: &mut [i32],
) -> usize {
    let ncols = cols_in.len().min(perm_out.len()).min(cols_out.len());
    if ncols == 0 {
        return 0;
    }
    let mut taken = vec![false; ncols];
    let mut n = 0usize;
    for &idx in target_matches {
        if idx >= 0 && (idx as usize) < ncols {
            let i = idx as usize;
            if !taken[i] {
                taken[i] = true;
                perm_out[n] = i as i32;
                cols_out[n] = cols_in[i];
                n += 1;
            }
        }
    }
    for i in 0..ncols {
        if !taken[i] {
            perm_out[n] = i as i32;
            cols_out[n] = cols_in[i];
            n += 1;
        }
    }
    n
}

#[derive(Debug)]
pub struct ValidateSummaryTargetArgs<'a0, 'a1, 'a2> {
    pub grouped_const: bool,
    pub key_given: bool,
    pub key_array: bool,
    pub by_key: bool,
    pub nkey_rel_groups: i32,
    pub by_month: bool,
    pub month_grain: u8,
    pub nperiods: i32,
    pub ndim_joins: i32,
    pub by_member: bool,
    pub has_entity_month: bool,
    pub has_dsets: bool,
    pub has_dim_usage: bool,
    pub member_rollup: bool,
    pub has_distinct_agg: bool,
    pub map_each: bool,
    pub nlookups: i32,
    pub has_leaf: bool,
    pub has_member_rel: bool,
    pub has_cover_probe: bool,
    pub dim_mask_in: u32,
    pub agg_kinds: &'a0 [u32],
    pub agg_fclauses: &'a1 [i32],
    pub agg_attnos: &'a2 [i32],
}
/// Validates summary target constraints and `grain_distinct_ok` (`plan.c::compile_target` & `grain_distinct_ok`).
///
/// Returns `Some(updated_dim_mask)` when valid.
pub fn validate_summary_target(
    ValidateSummaryTargetArgs {
        grouped_const,
        key_given,
        key_array,
        by_key,
        nkey_rel_groups,
        by_month,
        month_grain,
        nperiods,
        ndim_joins,
        by_member,
        has_entity_month,
        has_dsets,
        has_dim_usage,
        member_rollup,
        has_distinct_agg,
        map_each,
        nlookups,
        has_leaf,
        has_member_rel,
        has_cover_probe,
        dim_mask_in,
        agg_kinds,
        agg_fclauses,
        agg_attnos,
    }: ValidateSummaryTargetArgs<'_, '_, '_>,
) -> Option<u32> {
    if grouped_const && !key_given {
        return None;
    }
    if by_month && !(key_given && !key_array) && !by_key && nkey_rel_groups == 0 {
        return None;
    }
    if nperiods > 0 && ndim_joins > 0 {
        return None;
    }
    if by_member
        && (!has_entity_month
            || !has_dsets
            || !key_given
            || key_array
            || has_dim_usage
            || nkey_rel_groups > 0
            || by_key)
    {
        return None;
    }
    if member_rollup && (has_distinct_agg || by_month || map_each || nlookups > 0 || has_leaf) {
        return None;
    }
    if (has_member_rel || has_cover_probe) && (!key_given || key_array || by_key || by_member) {
        return None;
    }
    let mut dim_mask = dim_mask_in;
    let naggs = agg_kinds
        .len()
        .min(agg_fclauses.len())
        .min(agg_attnos.len());
    for j in 0..naggs {
        if agg_kinds[j] != SAGG_COUNT_DISTINCT {
            continue;
        }
        if by_month && (month_grain == GRAIN_DAY || month_grain == GRAIN_WEEK) {
            return None;
        }
        if agg_fclauses[j] == FCLAUSE_DIST_DIM {
            if has_dim_usage || by_member || nkey_rel_groups > 0 {
                return None;
            }
            if agg_attnos[j] >= 0 && agg_attnos[j] < 32 {
                dim_mask |= 1u32 << (agg_attnos[j] as u32);
            }
        }
    }
    Some(dim_mask)
}

#[derive(Debug)]
pub struct SummaryShapeOkArgs {
    pub enable_agg: bool,
    pub without_sift: bool,
    pub has_aggs: bool,
    pub has_rls: bool,
    pub qual_sec_level: i32,
    pub has_distinct_on: bool,
    pub has_srfs: bool,
    pub ngrouping_sets: i32,
}
/// Validates query shape for summary/scan scope planning (`plan.c::shape_ok`).
#[inline]
pub const fn summary_shape_ok(
    SummaryShapeOkArgs {
        enable_agg,
        without_sift,
        has_aggs,
        has_rls,
        qual_sec_level,
        has_distinct_on,
        has_srfs,
        ngrouping_sets,
    }: SummaryShapeOkArgs,
) -> bool {
    enable_agg
        && !without_sift
        && has_aggs
        && !has_rls
        && qual_sec_level == 0
        && !has_distinct_on
        && !has_srfs
        && (ngrouping_sets == 0 || ngrouping_sets == 2)
}

#[derive(Debug)]
pub struct TopkShapeOkArgs {
    pub enable_agg: bool,
    pub without_sift: bool,
    pub is_select: bool,
    pub plain_flags: bool,
    pub has_rls: bool,
    pub qual_sec_level: i32,
    pub no_row_marks: bool,
    pub nrels: i32,
    pub njoin_info: i32,
    pub is_limit_count_opt: bool,
    pub nsort: i32,
    pub limit_tuples: f64,
    pub lim_is_param: bool,
    pub lim_is_const: bool,
    pub lim_val: i64,
    pub off_is_null_node: bool,
    pub off_is_param: bool,
    pub off_is_const: bool,
    pub off_is_const_null: bool,
    pub off_val: i64,
}
/// Validates Top-N query shape and resolves `(limit, offset)` (`plan.c::topk_shape_ok` & `compile_topk`).
pub const fn topk_shape_ok(
    TopkShapeOkArgs {
        enable_agg,
        without_sift,
        is_select,
        plain_flags,
        has_rls,
        qual_sec_level,
        no_row_marks,
        nrels,
        njoin_info,
        is_limit_count_opt,
        nsort,
        limit_tuples,
        lim_is_param,
        lim_is_const,
        lim_val,
        off_is_null_node,
        off_is_param,
        off_is_const,
        off_is_const_null,
        off_val,
    }: TopkShapeOkArgs,
) -> Option<(i32, i32)> {
    let lim_c = lim_is_const && lim_val >= 1 && lim_val <= SCOPE_TOPK_MAX;
    let off_c = off_is_null_node
        || (off_is_const && (off_is_const_null || (off_val >= 0 && off_val <= SCOPE_TOPK_MAX)));
    let limited = ((lim_c
        && off_c
        && limit_tuples >= 1.0
        && limit_tuples <= SCOPE_TOPK_MAX as f64)
        || ((lim_is_param || off_is_param) && (lim_c || lim_is_param) && (off_c || off_is_param)))
        && is_limit_count_opt
        && (nsort == 1 || nsort == 2);
    if !(enable_agg
        && !without_sift
        && is_select
        && plain_flags
        && limited
        && !has_rls
        && qual_sec_level == 0
        && no_row_marks
        && nrels >= 2
        && njoin_info < nrels)
    {
        return None;
    }
    let limit = if lim_is_param { 0 } else { lim_val as i32 };
    let offset = if off_is_null_node {
        0
    } else if off_is_param {
        -1
    } else if off_is_const_null {
        0
    } else {
        off_val as i32
    };
    Some((limit, offset))
}

/// Validates second Top-N `ORDER BY` tie-breaker column (`plan.c::topk_tie`).
///
/// Returns `Some(tie_desc)` when valid.
#[inline]
pub const fn validate_topk_tie(col: i32, not_null: bool, strat: i32, vartype: u32) -> Option<bool> {
    if col < 1 || !not_null || (strat != BT_LESS && strat != BT_GREATER) {
        return None;
    }
    if !is_int_oid(vartype)
        && vartype != OID_DATE
        && vartype != OID_TIMESTAMP
        && vartype != OID_TIMESTAMPTZ
    {
        return None;
    }
    Some(strat == BT_GREATER)
}

/// Returns the user-facing refusal message for a Top-N check step (`plan.c::compile_topk`).
#[inline]
pub const fn topk_refusal_why(code: u8) -> &'static str {
    match code {
        0 => {
            "the newest rows are read from the ring of one scope key: a list of keys runs the join"
        }
        1 => {
            "the newest rows of a key are read from its ring alone: a condition on the facts runs the join"
        }
        2 => "the ORDER BY is not a leaf the scope keeps a ring of, newest first",
        3 => "a window of the facts is read from the ring of their time leaf alone",
        4 => "the second ORDER BY column is not an integer or a time that is never NULL",
        _ => "the statement returns a column the scan does not decode as it is stored",
    }
}

/// Computes fallback cast retry for `plan_ext.c::match_json_expr`.
///
/// For `CoerceViaIO`, maps `NUMERIC -> FLOAT8`, `FLOAT8 -> INT8`.
/// For `FuncExpr`, maps `F_NUMERIC_JSONB -> (FLOAT8, F_FLOAT8_JSONB)`, `F_FLOAT8_JSONB -> (INT8, F_INT8_JSONB)`.
#[inline]
pub const fn measure_json_retry_cast(
    is_coerce_io: bool,
    res_typid: u32,
    funcid: u32,
) -> Option<(u32, u32)> {
    if is_coerce_io {
        match res_typid {
            OID_NUMERIC => Some((OID_FLOAT8, 0)),
            OID_FLOAT8 => Some((OID_INT8, 0)),
            _ => None,
        }
    } else {
        match funcid {
            FN_NUMERIC_JSONB => Some((OID_FLOAT8, FN_FLOAT8_JSONB)),
            FN_FLOAT8_JSONB => Some((OID_INT8, FN_INT8_JSONB)),
            _ => None,
        }
    }
}

/// Checks JSONB measure `typid` against `SiftColStore` (`plan_ext.c::sift_agg_scope_measure_json`).
///
/// Returns `Some(is_f8_leaf)` when compatible.
#[inline]
pub const fn measure_json_store_ok(typid: u32, store: u32) -> Option<bool> {
    let ok = if typid == OID_FLOAT4 {
        store == COLS_F4
    } else if typid == OID_NUMERIC || typid == OID_FLOAT8 {
        store == COLS_INT || store == COLS_F8
    } else {
        store == COLS_INT
    };
    if ok {
        Some(store == COLS_F8 || store == COLS_F4)
    } else {
        None
    }
}

/// Finds or allocates a `(k, slot)` entry in `join_filter_refs` and encodes `SCOPE_FCLAUSE_DIM_JOIN_FLT`
/// (`plan_ext.c::sift_agg_scope_compile_dim_join_filter`).
///
/// Returns `(ref_idx, is_new, fclause)`.
pub fn encode_dim_join_filter(
    refs_k: &[i32],
    refs_slot: &[i32],
    k: i32,
    slot: i32,
    dim: i32,
) -> (i32, bool, i32) {
    let n = refs_k.len().min(refs_slot.len());
    for i in 0..n {
        if refs_k[i] == k && refs_slot[i] == slot {
            return (
                i as i32,
                false,
                make_dim_fclause(FCLAUSE_DIM_JOIN_FLT, dim, 0, i as i32),
            );
        }
    }
    let idx = n as i32;
    (
        idx,
        true,
        make_dim_fclause(FCLAUSE_DIM_JOIN_FLT, dim, 0, idx),
    )
}
