//! Pure-Rust EXISTS/path unnest test planning, stream reuse verification, cost model,
//! and array/member element helpers (`src/agg/unnest/{exists,array_elem,members}.c`).

use sift_abi::agg::{SCMP_EQ, SCMP_GE, SCMP_GT, SCMP_LE, SCMP_LT, SCMP_NE};
use sift_abi::pg::{
    BTEQUAL_STRATEGY_NUMBER, BTGREATER_STRATEGY_NUMBER, BTLESS_STRATEGY_NUMBER, FLOAT8OID, INT2OID,
    INT4OID, INT8OID, JSONBOID, TEXTOID,
};

/// `SiftAggElemFn` discriminants (`src/agg/ext.h`).
pub const ELEM_FN_RECORDSET: u32 = 1;
pub const ELEM_FN_ELEMS_TEXT: u32 = 3;
pub(crate) const ELEM_FN_OBJECT_KEYS: u32 = 4;
pub const ELEM_FN_MEMBERS: u32 = 6;
pub const ELEM_FN_EACH: u32 = 7;
pub(crate) const ELEM_FN_EACH_TEXT: u32 = 8;

/// `SiftAggValueRead` discriminants (`src/agg/ext.h`).
pub const VREAD_CAST: u32 = 3;
pub(crate) const VREAD_NUMERIC: u32 = 5;

#[derive(Debug)]
pub struct ExistsSubplanFlagsOkArgs {
    pub has_sub_rel: bool,
    pub has_aggs: bool,
    pub has_window_funcs: bool,
    pub has_target_srfs: bool,
    pub has_group_clause: bool,
    pub has_having_qual: bool,
    pub has_limit_count: bool,
    pub has_limit_offset: bool,
    pub has_distinct_clause: bool,
    pub has_row_marks: bool,
    pub has_set_ops: bool,
    pub has_cte_list: bool,
}
/// Checks the 12 subquery-level flags for `exists_subplan` (`src/agg/unnest/exists.c`).
#[inline]
#[must_use]
pub const fn exists_subplan_flags_ok(
    ExistsSubplanFlagsOkArgs {
        has_sub_rel,
        has_aggs,
        has_window_funcs,
        has_target_srfs,
        has_group_clause,
        has_having_qual,
        has_limit_count,
        has_limit_offset,
        has_distinct_clause,
        has_row_marks,
        has_set_ops,
        has_cte_list,
    }: ExistsSubplanFlagsOkArgs,
) -> bool {
    has_sub_rel
        && !has_aggs
        && !has_window_funcs
        && !has_target_srfs
        && !has_group_clause
        && !has_having_qual
        && !has_limit_count
        && !has_limit_offset
        && !has_distinct_clause
        && !has_row_marks
        && !has_set_ops
        && !has_cte_list
}

/// Maps PG btree strategy lists for `opno` and its negator to `SiftCmpOp` (`cmp_op_of`).
#[must_use]
pub fn cmp_op_from_strategies(op_strats: &[i32], neg_strats: &[i32]) -> Option<i32> {
    const OPS: [i32; 5] = [SCMP_LT, SCMP_LE, SCMP_EQ, SCMP_GE, SCMP_GT];
    for &strat in op_strats {
        if (BTLESS_STRATEGY_NUMBER..=BTGREATER_STRATEGY_NUMBER).contains(&strat) {
            return Some(OPS[(strat - 1) as usize]);
        }
    }
    if neg_strats.contains(&BTEQUAL_STRATEGY_NUMBER) {
        return Some(SCMP_NE);
    }
    None
}

/// Checks whether a PostgreSQL type OID is an integer key type (`INT2`/`INT4`/`INT8`).
#[inline]
#[must_use]
pub(crate) const fn oid_is_int(typid: u32) -> bool {
    matches!(typid, INT2OID | INT4OID | INT8OID)
}

/// Checks whether `(elem_type, outer_type)` are comparable in `outer_cmp` (`exists.c`).
#[inline]
#[must_use]
pub const fn outer_cmp_types_ok(elem_type: u32, outer_type: u32) -> bool {
    (elem_type == FLOAT8OID && outer_type == FLOAT8OID)
        || (oid_is_int(elem_type) && oid_is_int(outer_type))
}

/// Finds `param_id` inside `par_params` (`outer_cmp` in `src/agg/unnest/exists.c`).
#[must_use]
pub fn find_subplan_param(par_params: &[i32], param_id: i32) -> Option<usize> {
    par_params.iter().position(|&id| id == param_id)
}

#[derive(Debug)]
pub struct ReuseFixedStreamCheckArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6> {
    pub nfixed: i32,
    pub own_fn: u32,
    pub fn_kind: u32,
    pub same_array: bool,
    pub own_names: &'a0 [&'a1 [u8]],
    pub own_types: &'a2 [u32],
    pub one_names: &'a3 [&'a4 [u8]],
    pub one_types: &'a5 [u32],
    pub map_out: &'a6 mut [i32],
}
/// Verifies whether an EXISTS test can reuse fixed stream 0 (`reuse_fixed_stream` in `exists.c`).
///
/// On success, fills `map_out[..one_names.len()]` with the matching column indices in `own`
/// (empty for non-recordset functions) and returns `true`.
#[must_use]
pub fn reuse_fixed_stream_check(
    ReuseFixedStreamCheckArgs {
        nfixed,
        own_fn,
        fn_kind,
        same_array,
        own_names,
        own_types,
        one_names,
        one_types,
        map_out,
    }: ReuseFixedStreamCheckArgs<'_, '_, '_, '_, '_, '_, '_>,
) -> bool {
    if nfixed != 1 || own_fn != fn_kind || !same_array {
        return false;
    }
    if fn_kind != ELEM_FN_RECORDSET {
        return true;
    }
    if one_names.len() != one_types.len()
        || own_names.len() != own_types.len()
        || map_out.len() < one_names.len()
    {
        return false;
    }
    for (c, (&name, &typid)) in one_names.iter().zip(one_types.iter()).enumerate() {
        let Some(found) = own_names
            .iter()
            .zip(own_types.iter())
            .position(|(&oname, &otyp)| oname == name && otyp == typid)
        else {
            return false;
        };
        map_out[c] = found as i32;
    }
    for (&oname, &otyp) in own_names.iter().zip(own_types.iter()) {
        if otyp == TEXTOID || otyp == JSONBOID {
            continue;
        }
        let covered = one_names
            .iter()
            .zip(one_types.iter())
            .any(|(&name, &typid)| name == oname && typid == otyp);
        if !covered {
            return false;
        }
    }
    true
}

/// Normalizes an EXISTS RTE function code (`build_exists` in `src/agg/unnest/exists.c`).
#[inline]
#[must_use]
pub const fn normalize_exists_fn(fn_kind: u32) -> u32 {
    match fn_kind {
        ELEM_FN_MEMBERS | ELEM_FN_ELEMS_TEXT | ELEM_FN_OBJECT_KEYS | ELEM_FN_EACH
        | ELEM_FN_EACH_TEXT => fn_kind,
        _ => ELEM_FN_RECORDSET,
    }
}

/// Computes `SiftAggXTest.need` (`0` = FILTER flag, `1` = WHERE positive, `2` = WHERE negated).
#[inline]
#[must_use]
pub const fn test_need_code(has_where: bool, negated: bool) -> i32 {
    if !has_where {
        0
    } else if negated {
        2
    } else {
        1
    }
}

/// Finds the matching test index for `sift_agg_unnest_test_info`.
#[must_use]
pub fn find_test_info_idx(dims: &[i32], ndims: &[i32], at: i32, by_dim: bool) -> Option<usize> {
    if !by_dim {
        return (at >= 0 && (at as usize) < dims.len()).then_some(at as usize);
    }
    for (k, (&dim, &nd)) in dims.iter().zip(ndims.iter()).enumerate() {
        if dim >= 0 && at >= dim && at < dim + nd.max(1) {
            return Some(k);
        }
    }
    None
}

/// Computes `sift_agg_unnest_exists_cost` (`src/agg/unnest/exists.c`).
#[must_use]
pub fn unnest_exists_cost(
    read_share: f64,
    tuples: f64,
    cpu_operator_cost: f64,
    inits_cost: f64,
    test_ops: &[f64],
    part_counts: &[i32],
) -> f64 {
    let mut ops = 0.0f64;
    let mut predicates = 0.0f64;
    for (&t_op, &parts) in test_ops.iter().zip(part_counts.iter()) {
        if t_op > ops {
            ops = t_op;
        }
        predicates += f64::from(parts);
    }
    read_share * tuples * cpu_operator_cost * (ops + (predicates - 1.0).max(0.0)) + inits_cost
}

/// Selects the scalar element type for `sift_agg_elems_seed` (`src/agg/unnest/array_elem.c`).
#[inline]
#[must_use]
pub const fn select_elems_leaf_type(
    fn_kind: u32,
    holds_text: bool,
    holds_i2: bool,
    holds_i4: bool,
    holds_i8: bool,
) -> u32 {
    if fn_kind == ELEM_FN_ELEMS_TEXT {
        return if holds_text { TEXTOID } else { 0 };
    }
    if holds_i2 {
        INT2OID
    } else if holds_i4 {
        INT4OID
    } else if holds_i8 {
        INT8OID
    } else {
        0
    }
}

#[derive(Debug)]
pub struct ResolveArrayLengthLeafArgs<'a0, 'a1, 'a2> {
    pub is_table: bool,
    pub varattno: i16,
    pub elem_attno: i32,
    pub elem_group_leaf: i32,
    pub lane: i32,
    pub index_keys: &'a0 [i32],
    pub first_leaves: &'a1 [i32],
    pub is_arrlen_head: &'a2 [bool],
}
/// Resolves the virtual length leaf for `cardinality(a)` / `array_length(a, 1)`
/// (`length_leaf` in `src/agg/unnest/array_elem.c`).
#[must_use]
pub fn resolve_array_length_leaf(
    ResolveArrayLengthLeafArgs {
        is_table,
        varattno,
        elem_attno,
        elem_group_leaf,
        lane,
        index_keys,
        first_leaves,
        is_arrlen_head,
    }: ResolveArrayLengthLeafArgs<'_, '_, '_>,
) -> i32 {
    if varattno <= 0 || lane <= 0 {
        return -1;
    }
    if is_table {
        return if i32::from(varattno) == elem_attno && lane == 1 {
            elem_group_leaf
        } else {
            -1
        };
    }
    for (idx, &ikey) in index_keys.iter().enumerate() {
        let a = (idx + 1) as i32;
        if ikey == i32::from(varattno) {
            if idx < first_leaves.len() && idx < is_arrlen_head.len() && is_arrlen_head[idx] {
                return first_leaves[idx] + lane;
            }
            if a == elem_attno && lane == 1 {
                return elem_group_leaf;
            }
        }
    }
    -1
}

/// Checks whether `typid` is an allowed cast type in `src/agg/unnest/members.c`.
#[inline]
#[must_use]
pub const fn members_cast_type_ok(typid: u32) -> bool {
    matches!(typid, INT2OID | INT4OID | INT8OID | FLOAT8OID)
}

/// Checks `sift_agg_elem_null_cast_raises` (`src/agg/unnest/members.c`).
#[inline]
#[must_use]
pub const fn elem_null_cast_raises(
    json_null_cast_raises: bool,
    fn_kind: u32,
    col_idx: i32,
    vread: u32,
) -> bool {
    json_null_cast_raises
        && fn_kind == ELEM_FN_EACH
        && col_idx == 1
        && (vread == VREAD_CAST || vread >= VREAD_NUMERIC)
}
