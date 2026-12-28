//! Safe-Rust planning classifiers, slot allocators, and coercion planners for
//! `src/agg/plan/{all_rewrite,date_shift,filter,having_filter,rows_out,shared_reduce_build}.c`.

use sift_abi::pg::{DATEOID, FLOAT4OID, FLOAT8OID, INT8OID, INVALID_OID, NUMERICOID};

pub const PG_F_FLOAT8_INT8: u32 = 482;
pub const PG_F_FLOAT4_INT8: u32 = 652;
pub const PG_F_DATE_PLI: u32 = 1141;
pub const PG_F_DATE_MII: u32 = 1142;
pub const PG_F_NUMERIC_INT8: u32 = 1781;
pub const PG_F_DATE_TIMESTAMP: u32 = 2029;
pub const PG_F_DATE_PL_INTERVAL: u32 = 2071;
pub const PG_F_DATE_MI_INTERVAL: u32 = 2072;
pub const PG_F_COUNT_ANY: u32 = 2147;
pub const PG_F_INTERVAL_PL_DATE: u32 = 2546;
pub const PG_F_INTEGER_PL_DATE: u32 = 2550;
pub const PG_F_COUNT_STAR: u32 = 2803;

/// PostgreSQL `AGGKIND_NORMAL`.
pub const PG_AGGKIND_NORMAL: u8 = b'n';

/// PostgreSQL `RELKIND_*` characters eligible for NOT NULL propagation.
pub const PG_RELKIND_RELATION: u8 = b'r';
pub const PG_RELKIND_PARTITIONED_TABLE: u8 = b'p';
pub const PG_RELKIND_MATVIEW: u8 = b'm';

/// `SiftAggSrc::SAGG_SRC_DIM` (`src/agg/engine.h`).
pub const SAGG_SRC_DIM: u32 = 1;

/// Virtual attribute range for array-element EXISTS/jsonpath test flags (`src/agg/engine.h`, `ext.h`).
pub const SIFT_AGG_XFLAG_VATT: i32 = 3 << 12;
pub const SIFT_AGG_XTESTS: i32 = sift_abi::agg::MAX_UNNEST_TESTS as i32;

/// PostgreSQL `BoolTestType` discriminants (`nodes/primnodes.h`).
pub const PG_BOOLTEST_IS_TRUE: i32 = 0;
pub const PG_BOOLTEST_IS_NOT_TRUE: i32 = 1;

/// Maps an aggregate function name to its `plan_tail` dispatch code (`1..=9`, or `0`).
#[inline]
pub fn pt_func_name_code(name: &[u8]) -> u64 {
    match name {
        b"count" => 1,
        b"sum" => 2,
        b"avg" => 3,
        b"min" => 4,
        b"max" => 5,
        b"bool_and" => 6,
        b"bool_or" => 7,
        b"string_agg" => 8,
        b"array_agg" => 9,
        _ => 0,
    }
}

/// Maps a PostgreSQL date-arithmetic function OID to its `plan_tail` date-op code (`1..=7`, or `0`).
#[inline]
pub const fn pt_date_op_kind(fnoid: u32) -> u64 {
    match fnoid {
        PG_F_DATE_PLI => 1,
        PG_F_DATE_MII => 2,
        PG_F_INTEGER_PL_DATE => 3,
        PG_F_DATE_PL_INTERVAL => 4,
        PG_F_DATE_MI_INTERVAL => 5,
        PG_F_INTERVAL_PL_DATE => 6,
        PG_F_DATE_TIMESTAMP => 7,
        _ => 0,
    }
}

/// Returns `true` when an `Aggref` is a plain top-level `count(*)` or `count(x)` returning `int8`.
#[inline]
pub const fn pt_is_plain_count_agg(
    agglevelsup: u32,
    aggkind: u8,
    aggfnoid: u32,
    aggtype: u32,
) -> bool {
    agglevelsup == 0
        && aggkind == PG_AGGKIND_NORMAL
        && (aggfnoid == PG_F_COUNT_STAR || aggfnoid == PG_F_COUNT_ANY)
        && aggtype == INT8OID
}

/// Returns `true` when a table `relkind` and child attribute number `catt` may establish NOT NULL.
#[inline]
pub const fn relkind_notnull_eligible(relkind: u8, catt: i16) -> bool {
    catt > 0
        && matches!(
            relkind,
            PG_RELKIND_RELATION | PG_RELKIND_PARTITIONED_TABLE | PG_RELKIND_MATVIEW
        )
}

/// Decision for placing an injective date-shift base key and optional dimension shift key.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct DateShiftKeyPlan {
    pub append_base: bool,
    pub append_shift: bool,
}

#[derive(Debug)]
pub struct PlanDateShiftKeysArgs {
    pub nkeys: usize,
    pub max_keys: usize,
    pub base_derive: i32,
    pub base_typid: u32,
    pub has_base: bool,
    pub has_shift: bool,
    pub shift_derive: i32,
    pub shift_src: u32,
    pub has_shift_var: bool,
}
/// Validates and plans key-slot additions for `date_shift.c:date_shift_ext_impl(op == 4)`.
#[inline]
pub const fn plan_date_shift_keys(
    PlanDateShiftKeysArgs {
        nkeys,
        max_keys,
        base_derive,
        base_typid,
        has_base,
        has_shift,
        shift_derive,
        shift_src,
        has_shift_var,
    }: PlanDateShiftKeysArgs,
) -> Option<DateShiftKeyPlan> {
    if base_derive != 0 || base_typid != DATEOID {
        return None;
    }
    if has_shift && (shift_derive != 0 || shift_src != SAGG_SRC_DIM) {
        return None;
    }
    let append_base = !has_base;
    let append_shift = has_shift && !has_shift_var;
    let need = (append_base as usize) + (append_shift as usize);
    if nkeys.saturating_add(need) > max_keys {
        return None;
    }
    Some(DateShiftKeyPlan {
        append_base,
        append_shift,
    })
}

/// Decides whether a filter clause may compile as a JSONB key-presence qual and its expected boolean.
#[inline]
pub const fn plan_presence_qual(
    has_xseed: bool,
    unnest_keys: bool,
    has_booltest: bool,
    booltesttype: i32,
) -> Option<bool> {
    if has_xseed && !unnest_keys {
        return None;
    }
    let has = !has_booltest || booltesttype == PG_BOOLTEST_IS_TRUE;
    if has || booltesttype == PG_BOOLTEST_IS_NOT_TRUE {
        Some(has)
    } else {
        None
    }
}

/// Returns `true` when `(is_index_var, attno)` identifies an array-element test flag virtual attribute.
#[inline]
pub const fn is_xflag_vatt(is_index_var: bool, attno: i32) -> bool {
    is_index_var && attno >= SIFT_AGG_XFLAG_VATT && attno < SIFT_AGG_XFLAG_VATT + SIFT_AGG_XTESTS
}

/// Plans slot upsert into a bounded table given an optional existing match index.
#[inline]
pub const fn upsert_bounded_slot(
    len: usize,
    cap: usize,
    existing: Option<usize>,
) -> Option<(usize, bool)> {
    match existing {
        Some(idx) => Some((idx, false)),
        None if len < cap => Some((len, true)),
        None => None,
    }
}

/// Evaluates `sift_freg_add` registration outcome `(append_to_spec_filters, one_based_fclause)`.
#[inline]
pub const fn freg_commit_slot(id: i32, nfilters: i32) -> Option<(bool, i32)> {
    if id < 0 {
        None
    } else {
        Some((id == nfilters, id + 1))
    }
}

/// Projection of `SiftAggCol` identity fields used by `rows_out.c:add_dim_key`.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct DimKeyId {
    pub src: u32,
    pub dim: i32,
    pub slot: i32,
    pub attno: i32,
}

/// Finds or reserves a key slot in `keys` matching `target` up to `max_keys`.
pub fn upsert_dim_key_slot(
    keys: &[DimKeyId],
    max_keys: usize,
    target: DimKeyId,
) -> Option<(usize, bool)> {
    let existing = keys.iter().position(|k| *k == target);
    upsert_bounded_slot(keys.len(), max_keys, existing)
}

/// Finds an unbinned key slot matching `is_same` or optionally reserves a new slot up to `max_keys`.
pub fn upsert_unbinned_col_key(
    nkeys: usize,
    max_keys: usize,
    binned_keys: &[i32],
    allow_insert: bool,
    mut is_same: impl FnMut(usize) -> bool,
) -> Option<(usize, bool)> {
    for k in 0..nkeys {
        if is_same(k) && !binned_keys.contains(&(k as i32)) {
            return Some((k, false));
        }
    }
    if !allow_insert || nkeys >= max_keys {
        return None;
    }
    Some((nkeys, true))
}

/// Plans payload slot reuse or allocation for a wide varlena dimension column fetched via heap TID.
pub fn plan_dim_wide_ref_slot(
    varattno: i16,
    typlen: i16,
    kcols: &[(i16, u32)],
    pcols: &[(i16, u32)],
    prow_ref: u32,
    max_pay: usize,
) -> Option<(usize, bool)> {
    if varattno <= 0 || typlen != -1 {
        return None;
    }
    if kcols
        .iter()
        .any(|&(col, varno)| col == varattno && varno == 0)
    {
        return None;
    }
    if pcols
        .iter()
        .any(|&(col, varno)| col == varattno && varno == 0)
    {
        return None;
    }
    let npay = pcols.len();
    for c in 0..npay {
        if c < 32 && (prow_ref & (1u32 << c)) != 0 {
            return Some((c, false));
        }
    }
    if npay >= max_pay {
        return None;
    }
    Some((npay, true))
}

/// Returns the cast function OID converting `int8` copies to `val_type` (or `INVALID_OID` if none).
#[inline]
pub const fn copies_cast_func_oid(val_type: u32) -> u32 {
    match val_type {
        FLOAT8OID => PG_F_FLOAT8_INT8,
        FLOAT4OID => PG_F_FLOAT4_INT8,
        NUMERICOID => PG_F_NUMERIC_INT8,
        _ => INVALID_OID,
    }
}

/// Numerator cast kind for `shared_reduce_build.c:build_avg_outer_op`.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
#[repr(u8)]
pub enum AvgNumCast {
    None = 0,
    Float4ToFloat8 = 1,
    CoerceToNumeric = 2,
}

/// Pure coercion plan for constructing the outer `CASE WHEN den = 0 THEN NULL ELSE num / den END`.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct AvgOuterPlan {
    pub num_cast: AvgNumCast,
    pub den_to_float8: bool,
    pub zero_is_float8: bool,
}

/// Plans numerator/denominator coercions and zero-literal type for `build_avg_outer_op`.
#[inline]
pub const fn plan_avg_outer_coercion(num_aggtype: u32, out_type: u32) -> AvgOuterPlan {
    if out_type == FLOAT8OID {
        AvgOuterPlan {
            num_cast: if num_aggtype != FLOAT8OID {
                AvgNumCast::Float4ToFloat8
            } else {
                AvgNumCast::None
            },
            den_to_float8: true,
            zero_is_float8: true,
        }
    } else {
        AvgOuterPlan {
            num_cast: if num_aggtype != NUMERICOID {
                AvgNumCast::CoerceToNumeric
            } else {
                AvgNumCast::None
            },
            den_to_float8: false,
            zero_is_float8: false,
        }
    }
}
