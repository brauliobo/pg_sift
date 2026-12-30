//! Which columns of a looked-up table a joined aggregate reads, and where it keeps them.

use crate::dim_guard::{MODE_INNER_EQUI, mode_keeps_fact};
use crate::star::dim_cost::STAR_MAX_PAY;
use sift_abi::agg::{SAGG_C_I32, SAGG_C_I64};
use sift_abi::pg::NUMERICOID;

/// `SiftAggSrc` discriminant for table/index attribute (`SAGG_SRC_ATTR`).
pub const SAGG_SRC_ATTR: u32 = 0;

/// `SIFT_AGG_SCALE_DATUM` sentinel (`src/agg/engine.h`).
pub const SIFT_AGG_SCALE_DATUM: i32 = -1;

/// Checks whether a `Param` node is hoistable (`resolve_dim_expr_mutator`).
#[inline]
pub const fn star_hoist_param_ok(is_extern: bool, is_exec: bool, in_subparams: bool, initplan_ok: bool) -> bool {
    is_extern || (is_exec && (in_subparams || initplan_ok))
}

/// Checks `star_compile_fn` unnest-exists allowance.
#[inline]
pub const fn star_allow_row_tests(topk: u32, is_table: bool, has_order_morsels: bool, unnest_raise_rows: bool) -> bool {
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
    if !piped || ((derive_raises || gen_raises) && raises) || !plan_ok || !has_vars || !(is_native || key_generic_ok) {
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
    if mode == MODE_INNER_EQUI && (var_cls == SAGG_C_I32 || var_cls == SAGG_C_I64) && var_type != NUMERICOID {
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
