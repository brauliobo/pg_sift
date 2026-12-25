//! Safe-Rust implementation of star-join planning, key extraction, cost
//! pricing, dominance pruning, column resolution, and hoist eligibility
//! (`src/agg/star/plan.c`).

use crate::dim_guard::{MODE_INNER_EQUI, mode_keeps_fact};
use crate::model::{
    SIFT_STAR_DENSE_LOAD_OPS, SIFT_STAR_DENSE_PROBE_OPS, SIFT_STAR_LOAD_OPS, SIFT_STAR_PROBE_OPS,
};
use crate::star_cost::STAR_MAX_DIMS;
use crate::star_dim_cost::{STAR_MAX_KEYS, STAR_MAX_PAY};
use sift_abi::agg::SAGG_C_I32;
use sift_abi::agg::SAGG_C_I64;
use sift_abi::pg::NUMERICOID;

/// `SiftAggSrc` discriminant for table/index attribute (`SAGG_SRC_ATTR`).
pub const SAGG_SRC_ATTR: u32 = 0;

/// `SIFT_AGG_SCALE_DATUM` sentinel (`src/agg/engine.h`).
pub const SIFT_AGG_SCALE_DATUM: i32 = -1;

/// Normalized PG `JoinType` tags for `star_plan` (PG-version independent).
pub const JT_INNER: u8 = 0;
pub const JT_LEFT: u8 = 1;
pub const JT_SEMI: u8 = 3;
pub const JT_OTHER: u8 = 4;

/// Finds dimension index of `rti` in `dim_relids[..nd]`, or `-1`.
#[inline]
pub fn star_dim_of(dim_relids: &[u32], rti: u32) -> i32 {
    for (i, &r) in dim_relids.iter().enumerate() {
        if r == rti {
            return i as i32;
        }
    }
    -1
}

/// Validates one special join of a star query and sets its bit in `left_mask`.
#[inline]
pub fn star_join_step(
    dim_relids: &[u32],
    is_left: bool,
    rhs_singleton: bool,
    rhs_rti: u32,
    left_mask: &mut u32,
) -> bool {
    if !is_left || !rhs_singleton {
        return false;
    }
    let d = star_dim_of(dim_relids, rhs_rti);
    if d < 0 {
        return false;
    }
    *left_mask |= 1u32 << (d as u32);
    true
}

/// Checks if a single candidate output path dominates `reads`.
#[inline]
pub fn star_path_dominates(
    reads: f64,
    disabled: bool,
    skip_agg: bool,
    total_cost: f64,
    order_ok: bool,
) -> bool {
    !disabled && !skip_agg && total_cost <= reads && order_ok
}

/// Checks whether a `Param` node is hoistable (`resolve_dim_expr_mutator`).
#[inline]
pub const fn star_hoist_param_ok(
    is_extern: bool,
    is_exec: bool,
    in_subparams: bool,
    initplan_ok: bool,
) -> bool {
    is_extern || (is_exec && (in_subparams || initplan_ok))
}

/// Validates all special joins of a star query (`joins_ok`) and returns the
/// `left_mask` of left-joined dimensions, or `None` if any special join is
/// invalid.
pub fn star_joins_ok(
    dim_relids: &[u32],
    sj_types: &[u8],
    sj_rhs_singleton: &[bool],
    sj_rhs_rti: &[u32],
) -> Option<u32> {
    if dim_relids.len() > STAR_MAX_DIMS {
        return None;
    }
    let n = sj_types
        .len()
        .min(sj_rhs_singleton.len())
        .min(sj_rhs_rti.len());
    let mut left_mask = 0u32;
    for i in 0..n {
        if sj_types[i] != JT_LEFT || !sj_rhs_singleton[i] {
            return None;
        }
        let d = star_dim_of(dim_relids, sj_rhs_rti[i]);
        if d < 0 {
            return None;
        }
        left_mask |= 1u32 << (d as u32);
    }
    Some(left_mask)
}

/// Attempts to insert or deduplicate a `(fact_att, dim_att)` key pair in a
/// single dimension's key arrays (`add_key`).
///
/// Returns `1` if already present, `2` if appended (caller stores metadata at
/// index `*nkeys - 1`), or `0` if rejected.
pub fn star_add_key_slot(
    nkeys: &mut u32,
    fatt: &mut [i16],
    datt: &mut [i16],
    f_att: i16,
    d_att: i16,
    types_agree: bool,
) -> u8 {
    let cur = (*nkeys as usize).min(fatt.len()).min(datt.len());
    for k in 0..cur {
        if fatt[k] == f_att && datt[k] == d_att {
            return 1;
        }
    }
    if cur >= STAR_MAX_KEYS || cur >= fatt.len() || cur >= datt.len() || !types_agree {
        return 0;
    }
    fatt[cur] = f_att;
    datt[cur] = d_att;
    *nkeys = (cur + 1) as u32;
    2
}

/// Validates and classifies a single join clause (`clause_key`).
///
/// Returns `0` = reject, `1` = skip (clone), `2` = add key on `dim_out` with
/// `swapped_out` indicating whether `(a, b)` must be swapped so `a` is fact.
#[allow(clippy::too_many_arguments)]
pub fn star_classify_clause_key(
    fact_rti: u32,
    dim_relids: &[u32],
    left_mask: u32,
    is_clone: bool,
    is_key_op: bool,
    is_pushed_down: bool,
    a_valid: bool,
    a_varno: u32,
    b_valid: bool,
    b_varno: u32,
    a_in_outer: bool,
    b_in_outer: bool,
) -> (u8, i32, bool) {
    if is_clone {
        return (1, -1, false);
    }
    if !is_key_op || !a_valid || !b_valid {
        return (0, -1, false);
    }
    let swapped = b_varno == fact_rti;
    let (fa, db, dim_in_outer) = if swapped {
        (b_varno, a_varno, a_in_outer)
    } else {
        (a_varno, b_varno, b_in_outer)
    };
    if fa != fact_rti {
        return (0, -1, false);
    }
    let d = star_dim_of(dim_relids, db);
    if d < 0 {
        return (0, -1, false);
    }
    let is_left = ((left_mask >> (d as u32)) & 1) != 0;
    if is_pushed_down == is_left || (is_left && dim_in_outer) {
        return (0, -1, false);
    }
    (2, d, swapped)
}

/// Validates `none_rels` (256-bit mask) against `dim_relids` and `left_mask`,
/// building `dim_empty_none` (`try_fact`).
pub fn star_empty_none_mask_bits(
    dim_relids: &[u32],
    left_mask: u32,
    none_bits: &[u64; 4],
) -> Option<u32> {
    let mut mask = 0u32;
    for (wi, &word_init) in none_bits.iter().enumerate() {
        let mut w = word_init;
        while w != 0 {
            let rti = ((wi as u32) << 6) + w.trailing_zeros();
            w &= w - 1;
            let d = star_dim_of(dim_relids, rti);
            if d < 0 || ((left_mask >> (d as u32)) & 1) != 0 {
                return None;
            }
            mask |= 1u32 << (d as u32);
        }
    }
    Some(mask)
}

/// Validates `none_rels` against `dim_relids` and `left_mask`, building
/// `dim_empty_none` (`try_fact`).
pub fn star_empty_none_mask(dim_relids: &[u32], left_mask: u32, none_rtis: &[u32]) -> Option<u32> {
    let mut mask = 0u32;
    for &rti in none_rtis {
        let d = star_dim_of(dim_relids, rti);
        if d < 0 || ((left_mask >> (d as u32)) & 1) != 0 {
            return None;
        }
        mask |= 1u32 << (d as u32);
    }
    Some(mask)
}

/// Returns true iff a dimension table fits the star memory budget (`dim_fits`).
#[inline]
pub fn star_dim_fits(bytes: f64, limited: bool, budget: u64) -> bool {
    let factor = if limited { 2.0 } else { 1.0 };
    bytes * factor <= budget as f64
}

/// Accumulates startup and total extra costs for `star_add_fn`.
#[allow(clippy::too_many_arguments)]
pub fn star_add_costs(
    found: &[bool],
    dim_costs: &[f64],
    child_rows: &[f64],
    dense: &[bool],
    input_rows: f64,
    cpu_operator_cost: f64,
    row_tests: bool,
    unnest_exists_cost: f64,
    key_share: f64,
) -> (f64, f64) {
    let n = found
        .len()
        .min(dim_costs.len())
        .min(child_rows.len())
        .min(dense.len());
    let mut xs = 0.0;
    let mut xt = 0.0;
    for i in 0..n {
        let load_ops = if dense[i] {
            SIFT_STAR_DENSE_LOAD_OPS
        } else {
            SIFT_STAR_LOAD_OPS
        };
        let probe_ops = if dense[i] {
            SIFT_STAR_DENSE_PROBE_OPS
        } else {
            SIFT_STAR_PROBE_OPS
        };
        if !found[i] {
            xs += dim_costs[i];
            xt += dim_costs[i] + child_rows[i] * cpu_operator_cost * load_ops;
        }
        xt += input_rows * cpu_operator_cost * probe_ops;
    }
    if row_tests {
        let share = if key_share > 0.0 { key_share } else { 1.0 };
        xt += unnest_exists_cost * share;
    }
    (xs, xt)
}

/// Checks whether an existing output path already dominates reading the star
/// dimensions alone (`dims_dominated`).
pub fn star_dims_dominated(
    force: bool,
    fact_connects: bool,
    dim_costs: &[f64],
    path_disabled: &[bool],
    path_skip_agg: &[bool],
    path_total_cost: &[f64],
    path_order_ok: &[bool],
) -> bool {
    if force || fact_connects {
        return false;
    }
    let reads: f64 = dim_costs.iter().copied().sum();
    let n = path_disabled
        .len()
        .min(path_skip_agg.len())
        .min(path_total_cost.len())
        .min(path_order_ok.len());
    for i in 0..n {
        if !path_disabled[i] && !path_skip_agg[i] && path_total_cost[i] <= reads && path_order_ok[i]
        {
            return true;
        }
    }
    false
}

/// Sorts candidate fact indices `(relid, tuples)` by `tuples DESC, relid ASC`
/// (`by_tuples_desc`).
pub fn star_sort_facts(relids: &mut [u32], tuples: &mut [f64]) {
    let n = relids.len().min(tuples.len());
    let mut pairs: Vec<(u32, f64)> = (0..n).map(|i| (relids[i], tuples[i])).collect();
    pairs.sort_by(|a, b| {
        if a.1 != b.1 {
            if a.1 > b.1 {
                core::cmp::Ordering::Less
            } else {
                core::cmp::Ordering::Greater
            }
        } else {
            a.0.cmp(&b.0)
        }
    });
    for (i, (r, t)) in pairs.into_iter().enumerate() {
        relids[i] = r;
        tuples[i] = t;
    }
}

/// Checks `star_compile_fn` unnest-exists allowance.
#[inline]
pub const fn star_allow_row_tests(
    topk: u32,
    is_table: bool,
    has_order_morsels: bool,
    unnest_raise_rows: bool,
) -> bool {
    topk == 0 || (!is_table && has_order_morsels && unnest_raise_rows)
}

/// Validates a dimension-hoist candidate (`hoist_dim_expr`) across its
/// referenced variable dim indices, returning the single target dimension index
/// or `-1`.
pub fn star_hoist_pick_dim(var_dims: &[i32], ndims: i32, nmain: i32) -> i32 {
    if var_dims.is_empty() {
        return -1;
    }
    let mut d = -1i32;
    for &found in var_dims {
        if found < 0 || (d >= 0 && found != d) {
            return -1;
        }
        d = found;
    }
    if d < 0 || d >= ndims || (nmain > 0 && d >= nmain) {
        return -1;
    }
    d
}

/// Checks `hoist_dim_expr` eligibility on the target dimension.
#[allow(clippy::too_many_arguments)]
#[inline]
pub const fn star_hoist_dim_ok(
    first_row: bool,
    probed: bool,
    mode: u8,
    strict_on_nulls: bool,
    npay: i32,
    existing_slot: i32,
) -> bool {
    if first_row || probed || (mode_keeps_fact(mode) && !strict_on_nulls) {
        return false;
    }
    if existing_slot >= 0 {
        return true;
    }
    npay >= 0 && (npay as usize) < STAR_MAX_PAY
}

/// Evaluates `sift_agg_star_joined_col` eligibility and updates `jexpr` raise
/// ordering state.
#[allow(clippy::too_many_arguments)]
pub fn star_joined_col_plan(
    piped: bool,
    derive_raises: bool,
    gen_raises: bool,
    raises: bool,
    plan_ok: bool,
    has_vars: bool,
    is_native: bool,
    key_generic_ok: bool,
    jexpr_order: i32,
    jexpr_last_order: i32,
    jexpr_unordered: bool,
    jexpr_row: bool,
    jexpr_nonempty: bool,
    jexpr_may_raise: bool,
) -> (bool, bool, i32, bool, i32) {
    if !piped
        || ((derive_raises || gen_raises) && raises)
        || !plan_ok
        || !has_vars
        || !(is_native || key_generic_ok)
    {
        return (false, jexpr_unordered, jexpr_last_order, jexpr_row, 0);
    }
    let mut unord = jexpr_unordered;
    let mut last = jexpr_last_order;
    if raises {
        if jexpr_order <= 0 || jexpr_order < last {
            unord = true;
        }
        last = jexpr_order;
    }
    let row = jexpr_row || (raises && jexpr_nonempty && jexpr_may_raise);
    let scale = if is_native { 0 } else { SIFT_AGG_SCALE_DATUM };
    (true, unord, last, row, scale)
}

/// Resolution result for `sift_agg_star_column` + `probing_col`.
/// - `action = 0`: rejected
/// - `action = 1`: matched fact probing column (`val_out = fact attno`)
/// - `action = 2`: existing payload slot (`val_out = slot`, `scale_out`)
/// - `action = 3`: new payload slot (`val_out = slot`, `scale_out`)
#[allow(clippy::too_many_arguments)]
pub fn star_resolve_column(
    mode: u8,
    nkeys: usize,
    kcol: &[i16],
    kvarno: &[u32],
    fsrc: &[u32],
    kx: &[i32],
    kres: &[i32],
    null_safe: u32,
    ftype: &[u32],
    ktype: &[u32],
    fatt: &[i32],
    npay: usize,
    pcol: &[i16],
    pvarno: &[u32],
    var_attno: i16,
    var_type: u32,
    varno: u32,
    var_cls: u32,
    is_native: bool,
) -> (u8, i32, i32) {
    let nk = nkeys
        .min(kcol.len())
        .min(kvarno.len())
        .min(fsrc.len())
        .min(kx.len())
        .min(kres.len())
        .min(ftype.len())
        .min(ktype.len())
        .min(fatt.len());
    if mode == MODE_INNER_EQUI
        && (var_cls == SAGG_C_I32 || var_cls == SAGG_C_I64)
        && var_type != NUMERICOID
    {
        for k in 0..nk {
            if kcol[k] == var_attno
                && kvarno[k] == varno
                && fsrc[k] == SAGG_SRC_ATTR
                && kx[k] == 0
                && kres[k] == 0
                && ((null_safe >> (k as u32)) & 1) == 0
                && ftype[k] == var_type
                && ktype[k] == var_type
            {
                return (1, fatt[k], 0);
            }
        }
    }
    let np = npay.min(pcol.len()).min(pvarno.len());
    let scale = if is_native { 0 } else { SIFT_AGG_SCALE_DATUM };
    for c in 0..np {
        if pcol[c] == var_attno && pvarno[c] == varno {
            return (2, c as i32, scale);
        }
    }
    if np >= STAR_MAX_PAY {
        return (0, -1, 0);
    }
    (3, np as i32, scale)
}
