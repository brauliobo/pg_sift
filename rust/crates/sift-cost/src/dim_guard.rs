//! Safe-Rust implementation of guarded-first raising dimension analysis,
//! range/bound non-emptiness proving, strict-clause coverage, and retained PG
//! guard-path selection (`src/agg/join/dim_guard.c`).

use sift_abi::pg::DATEOID;
use sift_abi::pg::INT4OID;
use sift_abi::pg::INT8OID;
use sift_abi::pg::TIMESTAMPOID;
use sift_abi::pg::TIMESTAMPTZOID;
pub const PG_INT4RANGEOID: u32 = 3904;
pub const PG_TSRANGEOID: u32 = 3908;
pub const PG_TSTZRANGEOID: u32 = 3910;
pub const PG_DATERANGEOID: u32 = 3912;
pub const PG_INT8RANGEOID: u32 = 3926;

pub const PG_F_TIMESTAMPTZ_DATE: u32 = 1174;
pub const PG_F_DATE_TIMESTAMPTZ: u32 = 1178;
pub const PG_F_TIMESTAMP_DATE: u32 = 2024;
pub const PG_F_DATE_TIMESTAMP: u32 = 2029;
pub const PG_F_JSON_BUILD_ARRAY_ANY: u32 = 3198;
pub const PG_F_JSON_BUILD_OBJECT_ANY: u32 = 3200;
pub const PG_F_JSONB_BUILD_ARRAY_ANY: u32 = 3271;
pub const PG_F_JSONB_BUILD_OBJECT_ANY: u32 = 3273;

pub const PG_F_INT4RANGE_CTOR: u32 = 3841;
pub const PG_F_TSRANGE_CTOR: u32 = 3934;
pub const PG_F_TSTZRANGE_CTOR: u32 = 3938;
pub const PG_F_DATERANGE_CTOR: u32 = 3942;
pub const PG_F_INT8RANGE_CTOR: u32 = 3946;

pub const PG_FIRST_NORMAL_OID: u32 = 16384;

/// B-tree strategy numbers (mirrors `access/stratnum.h`).
pub const BT_LESS: i32 = 1;
pub const BT_LESS_EQUAL: i32 = 2;
pub const BT_EQUAL: i32 = 3;
pub const BT_GREATER_EQUAL: i32 = 4;
pub const BT_GREATER: i32 = 5;

/// `SiftAggJoinMode` constants (mirrors `src/agg/star/star.h`).
pub const MODE_INNER_EQUI: u8 = 1;
pub const MODE_LEFT_EQUI: u8 = 2;
pub const MODE_SEMI_EQUI: u8 = 3;
pub const MODE_ANTI_EQUI: u8 = 4;
pub const MODE_RANGE_SMALL: u8 = 5;
pub const MODE_RIGHT_EQUI: u8 = 6;
pub const MODE_FULL_EQUI: u8 = 7;
pub const MODE_RANGE_SEMI: u8 = 8;
pub const MODE_RANGE_ANTI: u8 = 9;
pub const MODE_RANGE_RIGHT: u8 = 10;
pub const MODE_RIGHT_ANTI: u8 = 11;
pub const MODE_RANGE_LEFT: u8 = 12;

/// Packed bit flags for `GuardPathNode::flags`.
pub const GF_KIND_MASK: u32 = 0x7;
pub const GF_KIND_SCAN: u32 = 1;
pub const GF_KIND_NEST: u32 = 2;
pub const GF_KIND_HASH: u32 = 3;
pub const GF_KIND_MERGE: u32 = 4;
pub const GF_BLOCK_IF_FALSE: u32 = 1 << 3;
pub const GF_BLOCK_IF_TRUE: u32 = 1 << 4;
pub const GF_SCAN_TARGET: u32 = 1 << 5;
pub const GF_SCAN_SUBQ_BLOCK: u32 = 1 << 6;
pub const GF_KEEPS_OUTER: u32 = 1 << 7;
pub const GF_KEEPS_INNER: u32 = 1 << 8;
pub const GF_NEST_INNER_EXTRA: u32 = 1 << 9;
pub const GF_INNER_RAISES: u32 = 1 << 10;
pub const GF_JOINQUAL_RAISES: u32 = 1 << 11;
pub const GF_HASH_OUTER_FIRST: u32 = 1 << 12;
pub const GF_MERGE_SORTS_OUTER: u32 = 1 << 13;
pub const GF_MERGE_HAS_CLAUSES: u32 = 1 << 14;
pub const GF_MERGE_INNERSORT_NIL: u32 = 1 << 15;
pub const GF_GUARD_NON_EMPTY: u32 = 1 << 16;
pub const GF_STRICT_COVERED: u32 = 1 << 17;

/// Returns true iff `mode` is a range/period join mode (`sift_star_period`).
#[inline]
pub const fn mode_is_period(mode: u8) -> bool {
    matches!(
        mode,
        MODE_RANGE_SMALL | MODE_RANGE_SEMI | MODE_RANGE_ANTI | MODE_RANGE_RIGHT | MODE_RANGE_LEFT
    )
}

/// Returns true iff `mode` preserves unmatched dimension rows (`sift_star_preserves_dim`).
#[inline]
pub const fn mode_preserves_dim(mode: u8) -> bool {
    matches!(
        mode,
        MODE_RIGHT_EQUI | MODE_FULL_EQUI | MODE_RANGE_RIGHT | MODE_RIGHT_ANTI
    )
}

/// Returns true iff an empty dimension empties the join (`sift_star_emptied_by_dim`).
#[inline]
pub const fn mode_emptied_by_dim(mode: u8) -> bool {
    matches!(
        mode,
        MODE_INNER_EQUI | MODE_SEMI_EQUI | MODE_RANGE_SMALL | MODE_RANGE_SEMI
    )
}

/// Returns true iff `mode` preserves unmatched fact rows (`sift_star_keeps_fact`).
#[inline]
pub const fn mode_keeps_fact(mode: u8) -> bool {
    matches!(mode, MODE_LEFT_EQUI | MODE_FULL_EQUI | MODE_RANGE_LEFT)
}

/// Returns true iff `mode` is a semi/anti filter join (`sift_star_filters`).
#[inline]
pub const fn mode_filters(mode: u8) -> bool {
    matches!(
        mode,
        MODE_SEMI_EQUI | MODE_ANTI_EQUI | MODE_RANGE_SEMI | MODE_RANGE_ANTI
    )
}

/// Maps a supported range element OID to `(range_ctor_fid, range_oid)`.
#[inline]
pub const fn range_ctor_of(elem_oid: u32) -> (u32, u32) {
    match elem_oid {
        DATEOID => (PG_F_DATERANGE_CTOR, PG_DATERANGEOID),
        INT4OID => (PG_F_INT4RANGE_CTOR, PG_INT4RANGEOID),
        INT8OID => (PG_F_INT8RANGE_CTOR, PG_INT8RANGEOID),
        TIMESTAMPOID => (PG_F_TSRANGE_CTOR, PG_TSRANGEOID),
        TIMESTAMPTZOID => (PG_F_TSTZRANGE_CTOR, PG_TSTZRANGEOID),
        _ => (0, 0),
    }
}

/// Returns true iff a deserialized range constant of type `range_oid` contains
/// at least one discrete/timestamp point (`const_range_non_empty`).
#[allow(clippy::too_many_arguments)]
pub const fn const_range_non_empty(
    range_oid: u32,
    is_empty: bool,
    lo_inf: bool,
    lo_inc: bool,
    lo_val: i64,
    hi_inf: bool,
    hi_inc: bool,
    hi_val: i64,
) -> bool {
    if is_empty {
        return false;
    }
    let known = matches!(
        range_oid,
        PG_TSRANGEOID | PG_TSTZRANGEOID | PG_DATERANGEOID | PG_INT4RANGEOID | PG_INT8RANGEOID
    );
    if !known {
        return true;
    }
    let lo = if lo_inf { i64::MIN } else { lo_val };
    let hi = if hi_inf { i64::MAX } else { hi_val };
    if (!lo_inf && !lo_inc && lo == i64::MAX) || (!hi_inf && !hi_inc && hi == i64::MIN) {
        return false;
    }
    let lo_adj = if !lo_inf && !lo_inc { lo + 1 } else { lo };
    let hi_adj = if !hi_inf && !hi_inc { hi - 1 } else { hi };
    lo_adj <= hi_adj
}

/// Returns true iff a `(lo, hi)` bound pair on a supported discrete/timestamp
/// type admits at least one value (`bounds_row_non_empty`).
pub const fn bounds_row_non_empty(
    elem_oid: u32,
    lo_val: i64,
    lo_inc: bool,
    hi_val: i64,
    hi_inc: bool,
) -> bool {
    let (ctor, _) = range_ctor_of(elem_oid);
    if ctor == 0 {
        return false;
    }
    if lo_inc && hi_inc {
        return lo_val <= hi_val;
    }
    if lo_val >= hi_val {
        return false;
    }
    if (!lo_inc && lo_val == i64::MAX) || (!hi_inc && hi_val == i64::MIN) {
        return false;
    }
    let lo_adj = if !lo_inc { lo_val + 1 } else { lo_val };
    let hi_adj = if !hi_inc { hi_val - 1 } else { hi_val };
    lo_adj <= hi_adj
}

/// Classifies a B-tree inequality strategy number on a join bound
/// (`nest_dim_provably_non_empty`).
///
/// Returns `Some((upper, inclusive))` for `<`, `<=`, `>`, `>=`, else `None`.
pub const fn classify_bound_strat(strat: i32, commuted: bool) -> Option<(bool, bool)> {
    let s = if commuted {
        match strat {
            BT_LESS => BT_GREATER,
            BT_LESS_EQUAL => BT_GREATER_EQUAL,
            BT_GREATER_EQUAL => BT_LESS_EQUAL,
            BT_GREATER => BT_LESS,
            _ => return None,
        }
    } else {
        match strat {
            BT_LESS | BT_LESS_EQUAL | BT_GREATER_EQUAL | BT_GREATER => strat,
            _ => return None,
        }
    };
    Some((
        s == BT_LESS || s == BT_LESS_EQUAL,
        s == BT_LESS_EQUAL || s == BT_GREATER_EQUAL,
    ))
}

/// Validates all `(lower, upper)` bound pairs on the same fact expression
/// (`nest_row_ok`) from parallel arrays.
pub fn nest_bounds_non_empty(
    fact_groups: &[u32],
    elem_oids: &[u32],
    vals: &[i64],
    flags: &[u8],
) -> bool {
    let n = fact_groups
        .len()
        .min(elem_oids.len())
        .min(vals.len())
        .min(flags.len());
    for i in 0..n {
        if (flags[i] & 1) != 0 {
            continue;
        }
        let lo_inc = (flags[i] & 2) != 0;
        for j in 0..n {
            if i == j || (flags[j] & 1) == 0 || fact_groups[i] != fact_groups[j] {
                continue;
            }
            let hi_inc = (flags[j] & 2) != 0;
            if !bounds_row_non_empty(elem_oids[i], vals[i], lo_inc, vals[j], hi_inc) {
                return false;
            }
        }
    }
    true
}

/// Classifies a `FuncExpr` for `sift_agg_dim_expr_non_null`:
/// - `0`: not provably non-null
/// - `1`: provably non-null directly
/// - `2`: provably non-null iff its single argument is provably non-null
pub const fn dim_expr_func_non_null_kind(
    funcid: u32,
    variadic: bool,
    nargs: i32,
    json_build_object_oid: u32,
) -> u8 {
    if nargs == 1
        && matches!(
            funcid,
            PG_F_TIMESTAMPTZ_DATE
                | PG_F_TIMESTAMP_DATE
                | PG_F_DATE_TIMESTAMPTZ
                | PG_F_DATE_TIMESTAMP
        )
    {
        return 2;
    }
    if !variadic
        && (matches!(
            funcid,
            PG_F_JSONB_BUILD_ARRAY_ANY
                | PG_F_JSON_BUILD_ARRAY_ANY
                | PG_F_JSONB_BUILD_OBJECT_ANY
                | PG_F_JSON_BUILD_OBJECT_ANY
        ) || (json_build_object_oid != 0 && funcid == json_build_object_oid))
    {
        return 1;
    }
    0
}

/// Returns true iff `funcid` is a 1-arg date/timestamp cast preserving non-null
/// (`series_out_non_null`).
#[inline]
pub const fn is_date_ts_cast_func(funcid: u32, nargs: i32) -> bool {
    nargs == 1
        && matches!(
            funcid,
            PG_F_TIMESTAMPTZ_DATE
                | PG_F_TIMESTAMP_DATE
                | PG_F_DATE_TIMESTAMPTZ
                | PG_F_DATE_TIMESTAMP
        )
}

/// Validates builtin-only OIDs for `sift_agg_join_eq_builtin_nonraising`.
#[allow(clippy::too_many_arguments)]
pub const fn eq_builtin_oids_ok(
    opno: u32,
    fn_oid: u32,
    hash_op: u32,
    hfn_oid: u32,
    lhash: u32,
    rhash: u32,
    has_hash_fns: bool,
) -> bool {
    if opno >= PG_FIRST_NORMAL_OID || fn_oid == 0 || fn_oid >= PG_FIRST_NORMAL_OID {
        return false;
    }
    if hash_op != 0
        && (hash_op >= PG_FIRST_NORMAL_OID
            || hfn_oid == 0
            || hfn_oid >= PG_FIRST_NORMAL_OID
            || !has_hash_fns
            || lhash >= PG_FIRST_NORMAL_OID
            || rhash >= PG_FIRST_NORMAL_OID)
    {
        return false;
    }
    true
}

/// Verifies that a set of strict join clauses covers every non-null-safe key of
/// a guard dimension (`strict_clauses_cover_dim`).
pub fn strict_clauses_cover(
    mode: u8,
    nkeys: u32,
    null_safe_mask: u32,
    clause_key_masks: &[u32],
) -> bool {
    if mode_is_period(mode) || nkeys == 0 || nkeys > 31 || clause_key_masks.is_empty() {
        return false;
    }
    let mut required = 0u32;
    for k in 0..nkeys {
        if ((null_safe_mask >> k) & 1) == 0 {
            required |= 1u32 << k;
        }
    }
    if required == 0 {
        return false;
    }
    let mut covered = 0u32;
    for &m in clause_key_masks {
        let hit = m & required;
        if hit == 0 {
            return false;
        }
        covered |= hit;
    }
    (covered & required) == required
}

/// Compact packed PG `Path` node used by `eval_dim_guards`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct GuardPathNode {
    pub flags: u32,
    pub outer_idx: i32,
    pub inner_idx: i32,
    pub guard_dim: i16,
}

fn eval_node_guards(
    nodes: &[GuardPathNode],
    idx: i32,
    need_block: bool,
    depth: usize,
) -> Option<(u32, u32)> {
    if idx < 0 || depth > 256 {
        return None;
    }
    let n = *nodes.get(idx as usize)?;
    let f = n.flags;
    let nb = if need_block {
        (f & GF_BLOCK_IF_TRUE) != 0
    } else {
        (f & GF_BLOCK_IF_FALSE) != 0
    };
    let keeps_outer = (f & GF_KEEPS_OUTER) != 0;
    let keeps_inner = (f & GF_KEEPS_INNER) != 0;
    let inner_raises = (f & GF_INNER_RAISES) != 0;
    let jqual_raises = (f & GF_JOINQUAL_RAISES) != 0;
    let guard_ne = (f & GF_GUARD_NON_EMPTY) != 0;
    let strict_cov = (f & GF_STRICT_COVERED) != 0;
    let gdim = n.guard_dim;

    match f & GF_KIND_MASK {
        GF_KIND_SCAN => {
            if (f & GF_SCAN_TARGET) != 0 && (!nb || (f & GF_SCAN_SUBQ_BLOCK) != 0) {
                Some((0, 0))
            } else {
                None
            }
        }
        GF_KIND_NEST => {
            if let Some(res) = eval_node_guards(nodes, n.outer_idx, nb || inner_raises, depth + 1) {
                return Some(res);
            }
            if !keeps_inner && gdim >= 0 {
                let extra = (f & GF_NEST_INNER_EXTRA) != 0;
                if let Some((mut g, mut a)) =
                    eval_node_guards(nodes, n.inner_idx, nb || extra || jqual_raises, depth + 1)
                {
                    if !guard_ne && (gdim as u32) < 32 {
                        let bit = 1u32 << (gdim as u32);
                        g |= bit;
                        a |= bit;
                    }
                    return Some((g, a));
                }
            }
            None
        }
        GF_KIND_HASH => {
            if (f & GF_HASH_OUTER_FIRST) == 0 {
                if let Some(res) = eval_node_guards(nodes, n.inner_idx, false, depth + 1) {
                    return Some(res);
                }
                if !keeps_outer
                    && gdim >= 0
                    && strict_cov
                    && let Some((mut g, a)) =
                        eval_node_guards(nodes, n.outer_idx, nb || jqual_raises, depth + 1)
                {
                    if !guard_ne && (gdim as u32) < 32 {
                        g |= 1u32 << (gdim as u32);
                    }
                    return Some((g, a));
                }
                return None;
            }
            if let Some(res) = eval_node_guards(
                nodes,
                n.outer_idx,
                !keeps_outer || nb || inner_raises,
                depth + 1,
            ) {
                return Some(res);
            }
            if gdim >= 0
                && let Some((mut g, mut a)) = eval_node_guards(nodes, n.inner_idx, false, depth + 1)
            {
                if !guard_ne && (gdim as u32) < 32 {
                    let bit = 1u32 << (gdim as u32);
                    g |= bit;
                    a |= bit;
                }
                return Some((g, a));
            }
            None
        }
        GF_KIND_MERGE => {
            let mso = (f & GF_MERGE_SORTS_OUTER) != 0;
            if let Some(res) = eval_node_guards(nodes, n.outer_idx, !mso, depth + 1) {
                return Some(res);
            }
            if !keeps_inner
                && (f & GF_MERGE_HAS_CLAUSES) != 0
                && gdim >= 0
                && strict_cov
                && let Some((mut g, a)) = eval_node_guards(
                    nodes,
                    n.inner_idx,
                    (f & GF_MERGE_INNERSORT_NIL) != 0,
                    depth + 1,
                )
            {
                if !guard_ne && (gdim as u32) < 32 {
                    g |= 1u32 << (gdim as u32);
                }
                return Some((g, a));
            }
            None
        }
        _ => None,
    }
}

/// Evaluates `sift_agg_join_dim_guards` across all retained PG candidate paths.
pub fn eval_dim_guards(
    nodes: &[GuardPathNode],
    roots: &[i32],
    dim_modes: &[u8],
    need_block: bool,
) -> Option<(u32, u32)> {
    if roots.is_empty() {
        return None;
    }
    let mut first: Option<(u32, u32)> = None;
    for &r in roots {
        let cur = eval_node_guards(nodes, r, need_block, 0)?;
        match first {
            None => first = Some(cur),
            Some(prev) if prev == cur => {}
            Some(_) => return None,
        }
    }
    let (g0, a0) = first?;
    if g0 != 0 && dim_modes.iter().any(|&m| mode_preserves_dim(m)) {
        return None;
    }
    Some((g0, a0))
}

/// Evaluates whether a sorted candidate path should be retained against
/// `sort_total_cost` when `!has_limit && tuple_fraction <= 0.0`.
#[inline]
pub fn guard_keep_sorted(
    more_disabled: bool,
    less_disabled: bool,
    path_total_cost: f64,
    sort_total_cost: f64,
) -> bool {
    !more_disabled && (less_disabled || path_total_cost <= sort_total_cost)
}

/// Validates `Query` header flags for `query_values_src`.
///
/// `bad_mask` is non-zero if any disqualifying query field is set (non-SELECT,
/// setOperations, limit/offset, having, aggs, SRFs, group/distinct, sublinks,
/// rowMarks, modifyingCTE, non-singleton fromlist, non-RangeTblRef).
#[inline]
pub const fn values_query_header_ok(nqueries: i32, bad_mask: u32) -> bool {
    nqueries < 8 && bad_mask == 0
}

/// Selects the first quiet emptying guard dimension matching `path_rels`
/// (`quiet_guard_dim`).
#[allow(clippy::too_many_arguments)]
pub fn pick_quiet_guard_dim(
    path_rels: &[u64; 4],
    dim_rels: &[u64; 4],
    cand_rels: &[[u64; 4]],
    cand_modes: &[u8],
    cand_has_on: &[bool],
    cand_quals_raise: &[bool],
    nmain: usize,
) -> i32 {
    if path_rels == dim_rels {
        return -1;
    }
    let n = nmain
        .min(cand_rels.len())
        .min(cand_modes.len())
        .min(cand_has_on.len())
        .min(cand_quals_raise.len());
    for g in 0..n {
        if cand_rels[g] == *path_rels
            && mode_emptied_by_dim(cand_modes[g])
            && !cand_has_on[g]
            && !cand_quals_raise[g]
        {
            return g as i32;
        }
    }
    -1
}

/// Computes the normalized tuple fraction for `sift_agg_join_guard_paths`.
#[inline]
pub fn guard_effective_fraction(tuple_fraction: f64, total_rows: f64) -> f64 {
    if tuple_fraction >= 1.0 && total_rows > 0.0 {
        (tuple_fraction / total_rows).min(1.0)
    } else {
        tuple_fraction
    }
}
