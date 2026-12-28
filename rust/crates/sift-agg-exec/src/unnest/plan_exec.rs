//! Safe Rust helpers drained from `src/agg/unnest/{pairs_host,plan,cells}.c`
//! and `src/agg/exec/scan.c`.

use crate::agg_tail::SAGG_SRC_DIM;
use crate::unnest::plan::SAGG_E_EACH;
use crate::unnest::plan::SAGG_E_EACH_TEXT;
use crate::unnest::plan::SAGG_SRC_ATTR;
use crate::unnest::plan::SAGG_SRC_ELEM;
use sift_abi::agg::SAGG_AVG;
use sift_abi::agg::SAGG_AVG_DISTINCT;
use sift_abi::agg::SAGG_C_DATUM;
use sift_abi::agg::SAGG_C_NONE;
use sift_abi::agg::SAGG_C_TEXT;
use sift_abi::agg::SAGG_COUNT_DISTINCT;
use sift_abi::agg::SAGG_COUNT_ROWS;
use sift_abi::pg::BOOLOID;
use sift_abi::pg::BPCHAROID;
use sift_abi::pg::DATEOID;
use sift_abi::pg::FLOAT8OID;
use sift_abi::pg::INT2OID;
use sift_abi::pg::INT4OID;
use sift_abi::pg::INT8OID;
use sift_abi::pg::JSONBOID;
use sift_abi::pg::NUMERICOID;
use sift_abi::pg::TEXTOID;
use sift_abi::pg::TIMESTAMPOID;
use sift_abi::pg::TIMESTAMPTZOID;
use sift_abi::pg::VARCHAROID;
const SIFT_AGG_SCALE_DATUM: i16 = -1;
const SIFT_AGG_JLEAF_VATT: i16 = sift_abi::agg::JSON_LEAF_VIRTUAL_ATT as i16;
const SIFT_AGG_JVIRT_VATT: i16 = 3 << 13;
const SIFT_AGG_XFLAG_VATT: i16 = 3 << 12;
const SIFT_AGG_XTESTS: i16 = sift_abi::agg::MAX_UNNEST_TESTS as i16;
const SIFT_AGG_ORD_LEAF: i32 = -2;

const HEAVY_AGG_PAIR_FACTOR: f64 = 6.0;
const PULL_ROW_OPS: f64 = 8.0;
const REREAD_ELEM_TUPLES: f64 = 2.0;

/// Checks `sift_un_fn_late`: true when `elem.semi` or any dim does not preserve dim side.
#[inline]
pub fn unnest_fn_late(semi: bool, dim_modes: &[u32]) -> bool {
    if semi {
        return true;
    }
    // sift_star_preserves_dim: RIGHT_EQUI=6, FULL_EQUI=7, RANGE_RIGHT=10, RIGHT_ANTI=11
    dim_modes.iter().any(|&m| !matches!(m, 6 | 7 | 10 | 11))
}

/// Checks `sift_agg_unnest_class`: `BPCHAROID` maps to `SAGG_C_TEXT`.
#[inline]
pub(crate) const fn unnest_class(typid: u32, agg_class: u32) -> u32 {
    if typid == BPCHAROID {
        SAGG_C_TEXT
    } else {
        agg_class
    }
}

/// Checks `sift_agg_unnest_match_type` (`src/agg/unnest/plan.c`).
#[inline]
pub const fn unnest_match_type(typid: u32, base_typid: u32, agg_class: u32) -> bool {
    let cls = unnest_class(typid, agg_class);
    cls != SAGG_C_DATUM && cls != SAGG_C_NONE && base_typid != NUMERICOID
}

#[derive(Debug)]
pub struct UnnestColPredArgs {
    pub pred_kind: u32,
    pub src: u32,
    pub derive: i32,
    pub attno: i16,
    pub typid: u32,
    pub scale: i16,
    pub jleaf: i32,
    pub jtype: bool,
    pub jmember: u8,
    pub col_class: u32,
    pub agg_class: u32,
    pub exact_unnest_keys: bool,
}
/// Evaluates `table_datum`, `is_type_tag`, `is_untyped`, `is_non_native`, `is_non_native_qual`.
///
/// `pred_kind`: 0=table_datum, 1=is_type_tag, 2=is_untyped, 3=is_non_native, 4=is_non_native_qual.
pub const fn unnest_col_pred(
    UnnestColPredArgs {
        pred_kind,
        src,
        derive,
        attno,
        typid,
        scale,
        jleaf,
        jtype,
        jmember,
        col_class,
        agg_class,
        exact_unnest_keys,
    }: UnnestColPredArgs,
) -> bool {
    let is_flag = src == SAGG_SRC_ATTR
        && derive == 0
        && jleaf == 0
        && attno >= SIFT_AGG_XFLAG_VATT
        && attno < SIFT_AGG_XFLAG_VATT + SIFT_AGG_XTESTS;
    let is_vatt_json = attno >= SIFT_AGG_JVIRT_VATT;
    match pred_kind {
        0 => src == SAGG_SRC_ATTR && derive == 0 && col_class == SAGG_C_DATUM,
        1 => jtype && typid != BOOLOID && !exact_unnest_keys,
        2 => {
            if src != SAGG_SRC_ATTR || derive != 0 || is_flag {
                return false;
            }
            let type_tag = jtype && typid != BOOLOID && !exact_unnest_keys;
            type_tag
                || (attno >= SIFT_AGG_JLEAF_VATT && jleaf == 0)
                || col_class == SAGG_C_DATUM
                || col_class == SAGG_C_NONE
        }
        3 => {
            let cls = unnest_class(typid, agg_class);
            src == SAGG_SRC_ATTR
                && jmember == 0
                && !is_vatt_json
                && !is_flag
                && (cls == SAGG_C_NONE
                    || cls == SAGG_C_DATUM
                    || (typid == NUMERICOID && scale == SIFT_AGG_SCALE_DATUM))
        }
        4 => {
            if typid == JSONBOID {
                return false;
            }
            let cls = unnest_class(typid, agg_class);
            src == SAGG_SRC_ATTR
                && jmember == 0
                && !is_vatt_json
                && !is_flag
                && (cls == SAGG_C_NONE
                    || cls == SAGG_C_DATUM
                    || (typid == NUMERICOID && scale == SIFT_AGG_SCALE_DATUM))
        }
        _ => false,
    }
}

/// Checks `bin_type_ok` for `computes_only_months`.
#[inline]
pub const fn unnest_bin_type_ok(typid: u32) -> bool {
    matches!(typid, DATEOID | TIMESTAMPOID | TIMESTAMPTZOID)
}

#[derive(Debug)]
pub struct UnnestPairsCostArgs {
    pub has_elem_rel: bool,
    pub elem_tuples: f64,
    pub input_rows: f64,
    pub has_dims: bool,
    pub rel_rows: f64,
    pub rel_tuples: f64,
    pub guess: f64,
    pub unnest_rows: f64,
    pub read_share: f64,
    pub res_qual: f64,
    pub heavy: i32,
    pub cpu_operator_cost: f64,
    pub reread_cost_val: f64,
}
/// Computes `sift_agg_unnest_pairs_cost` (`src/agg/unnest/plan.c`).
#[inline]
pub fn unnest_pairs_cost(
    UnnestPairsCostArgs {
        has_elem_rel,
        elem_tuples,
        input_rows,
        has_dims,
        rel_rows,
        rel_tuples,
        guess,
        unnest_rows,
        read_share,
        res_qual,
        heavy,
        cpu_operator_cost,
        reread_cost_val,
    }: UnnestPairsCostArgs,
) -> f64 {
    let fact_kept = if has_elem_rel && elem_tuples > 0.0 {
        input_rows / elem_tuples
    } else {
        input_rows
    };
    let dim_sel = if has_dims {
        (fact_kept / rel_rows.max(1.0)).clamp(0.0, 1.0)
    } else {
        1.0
    };
    let pull_share = if dim_sel < 1.0 {
        read_share.min(read_share * dim_sel + 1.75 * read_share / PULL_ROW_OPS)
    } else {
        read_share
    };
    (unnest_rows * (1.0 + HEAVY_AGG_PAIR_FACTOR * (heavy as f64))
        + pull_share * guess * rel_tuples * PULL_ROW_OPS)
        * cpu_operator_cost
        + pull_share * guess * rel_tuples * res_qual
        + reread_cost_val
}

#[derive(Debug)]
pub struct UnnestRereadCostArgs {
    pub group_leaf: i32,
    pub unheld_rows: f64,
    pub heap_rows: bool,
    pub rel_tuples: f64,
    pub rel_rows: f64,
    pub fetch_cost: f64,
    pub fn_total_cost: f64,
    pub elem_rows: f64,
    pub cpu_tuple_cost: f64,
}
/// Computes `reread_cost` (`src/agg/unnest/plan.c`).
#[inline]
pub fn unnest_reread_cost(
    UnnestRereadCostArgs {
        group_leaf,
        unheld_rows,
        heap_rows,
        rel_tuples,
        rel_rows,
        fetch_cost,
        fn_total_cost,
        elem_rows,
        cpu_tuple_cost,
    }: UnnestRereadCostArgs,
) -> f64 {
    let rows = if group_leaf >= 0 {
        unheld_rows
    } else if heap_rows {
        rel_tuples
    } else {
        rel_rows
    };
    rows * (fetch_cost + fn_total_cost + elem_rows * cpu_tuple_cost * REREAD_ELEM_TUPLES)
}

/// Computes `native_map_cost` (`src/agg/unnest/plan.c`).
#[inline]
pub fn unnest_native_map_cost(
    native_read_cost: f64,
    fact_rows: f64,
    elem_total_cost: f64,
    per_row: f64,
    cpu_tuple_cost: f64,
    cpu_operator_cost: f64,
) -> f64 {
    let pairs = fact_rows * per_row;
    native_read_cost
        + fact_rows * elem_total_cost
        + pairs * (cpu_tuple_cost + 2.0 * pairs.max(2.0).log2() * cpu_operator_cost)
}

/// Checks `vqual_array_var_ok` type compatibility (`src/agg/unnest/cells.c`).
#[inline]
pub const fn cells_vqual_array_oid_ok(
    vartype: u32,
    elem_type: u32,
    var_cls: u32,
    elem_cls: u32,
) -> bool {
    let var_ok = matches!(
        vartype,
        INT2OID
            | INT4OID
            | INT8OID
            | DATEOID
            | TIMESTAMPOID
            | TIMESTAMPTZOID
            | BOOLOID
            | TEXTOID
            | VARCHAROID
    );
    if !var_ok || elem_type == 0 {
        return false;
    }
    let var_int = matches!(vartype, INT2OID | INT4OID | INT8OID);
    let elem_int = matches!(elem_type, INT2OID | INT4OID | INT8OID);
    elem_type == vartype
        || (var_int && elem_int)
        || (var_cls == SAGG_C_TEXT && elem_cls == SAGG_C_TEXT)
}

#[derive(Debug)]
pub struct CellsF2InputOkArgs<'a0> {
    pub src: u32,
    pub derive: i32,
    pub dim: i16,
    pub slot: i16,
    pub base_typid: u32,
    pub ldim: i32,
    pub kdim: i32,
    pub max_pay: i16,
    pub attr_input_ok: bool,
    pub dims: Option<&'a0 mut u64>,
}
/// Checks `f2_input_ok` (`src/agg/unnest/cells.c`).
#[inline]
pub fn cells_f2_input_ok(
    CellsF2InputOkArgs {
        src,
        derive,
        dim,
        slot,
        base_typid,
        ldim,
        kdim,
        max_pay,
        attr_input_ok,
        dims,
    }: CellsF2InputOkArgs<'_>,
) -> bool {
    if ldim >= 0 && derive == 0 && src == SAGG_SRC_DIM && (dim as i32) == ldim {
        return slot >= 0 && slot < max_pay;
    }
    if kdim >= 0 && derive == 0 && src == SAGG_SRC_DIM && (dim as i32) == kdim {
        return slot >= 0 && slot < max_pay;
    }
    if derive == 0 && src == SAGG_SRC_ELEM && slot == 0 && base_typid == TEXTOID {
        if let Some(d) = dims {
            *d |= 1u64;
        }
        return true;
    }
    attr_input_ok
}

#[derive(Debug)]
pub struct CellsSpecHeaderOkArgs<'a0, 'a1, 'a2> {
    pub allow_vqual: bool,
    pub allow_month: bool,
    pub nbins: i32,
    pub nfuncs: i32,
    pub has_text_queries: bool,
    pub has_jsonqual: bool,
    pub has_vqual: bool,
    pub has_genref: bool,
    pub constant_groups: bool,
    pub lock_k: u32,
    pub rows: bool,
    pub affine: bool,
    pub tid_range: bool,
    pub has_indexqual: bool,
    pub naggs: i32,
    pub nkeys: i32,
    pub has_ext: bool,
    pub unnest: bool,
    pub group_leaf: i32,
    pub ntests: i32,
    pub has_resid: bool,
    pub elem_left: bool,
    pub elem_semi: bool,
    pub null_cast_raises: bool,
    pub elem_fn: u32,
    pub kdim: i32,
    pub has_jexpr: bool,
    pub nrcol: i32,
    pub jexpr_len: i32,
    pub resid_len: i32,
    pub max_keys: i32,
    pub col_leaves: &'a0 [i32],
    pub col_kinds: &'a1 [bool],
    pub col_int_bits: &'a2 [u32],
}
/// Checks `spec_ok` element/header invariants (`src/agg/unnest/cells.c`).
pub fn cells_spec_header_ok(
    CellsSpecHeaderOkArgs {
        allow_vqual,
        allow_month,
        nbins,
        nfuncs,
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
        naggs,
        nkeys,
        has_ext,
        unnest,
        group_leaf,
        ntests,
        has_resid,
        elem_left,
        elem_semi,
        null_cast_raises,
        elem_fn,
        kdim,
        has_jexpr,
        nrcol,
        jexpr_len,
        resid_len,
        max_keys,
        col_leaves,
        col_kinds,
        col_int_bits,
    }: CellsSpecHeaderOkArgs<'_, '_, '_>,
) -> bool {
    if nbins > i32::from(allow_month)
        || (!allow_month && nfuncs != 0)
        || has_text_queries
        || has_jsonqual
        || (!allow_vqual && has_vqual)
        || has_genref
        || constant_groups
        || lock_k != 0
        || rows
        || affine
        || tid_range
        || has_indexqual
        || (naggs == 0 && (!allow_month || nkeys == 0))
    {
        return false;
    }
    if !has_ext
        || !unnest
        || group_leaf < 0
        || ntests != 0
        || (!allow_month && has_resid)
        || elem_left
        || elem_semi
        || null_cast_raises
    {
        return false;
    }
    if allow_month {
        if (kdim >= 0 && elem_fn != SAGG_E_EACH && elem_fn != SAGG_E_EACH_TEXT)
            || (!has_jexpr && !has_resid && nrcol != 0)
            || jexpr_len > max_keys
            || resid_len > max_keys
        {
            return false;
        }
    } else if nrcol != 0 || has_jexpr {
        return false;
    }
    for ((&lf, &kind), &ib) in col_leaves
        .iter()
        .zip(col_kinds.iter())
        .zip(col_int_bits.iter())
    {
        if lf == SIFT_AGG_ORD_LEAF || kind || ib > 0 {
            return false;
        }
    }
    true
}

/// Checks whether any aggregate in `kinds` is `SAGG_COUNT_ROWS`.
#[inline]
pub fn exec_has_count_rows(kinds: &[u32]) -> bool {
    kinds.contains(&SAGG_COUNT_ROWS)
}

/// Rewrites `SAGG_COUNT_ROWS` to `SAGG_COUNT_DISTINCT` in place.
#[inline]
pub fn exec_rewrite_count_rows(kinds: &mut [u32]) {
    for k in kinds.iter_mut() {
        if *k == SAGG_COUNT_ROWS {
            *k = SAGG_COUNT_DISTINCT;
        }
    }
}

/// Checks whether a float8 path-avg aggregate needs a range check (`sift_agg_path_avg_needs_check`).
#[inline]
pub const fn exec_path_avg_needs_check(jleaf: i32, typid: u32, kind: u32) -> bool {
    jleaf > 0 && typid == FLOAT8OID && (kind == SAGG_AVG || kind == SAGG_AVG_DISTINCT)
}

/// Checks whether all non-null float8 min/max bounds lie within `[-2^400, 2^400]`.
pub fn exec_path_avg_bounds_ok(nulls: &[bool], vals: &[f64]) -> bool {
    let limit = f64::from_bits(0x58F0_0000_0000_0000); // 0x1p400
    for (&nul, &v) in nulls.iter().zip(vals.iter()) {
        if !nul && (!v.is_finite() || v.abs() > limit) {
            return false;
        }
    }
    true
}
