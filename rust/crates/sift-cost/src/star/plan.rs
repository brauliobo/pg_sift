//! Safe-Rust implementation of star-join planning, key extraction, cost
//! pricing, dominance pruning, column resolution, and hoist eligibility
//! (`src/agg/star/plan.c`).

use crate::dim_guard::{MODE_INNER_EQUI, mode_keeps_fact};
use crate::model::{
    SIFT_STAR_DENSE_LOAD_OPS, SIFT_STAR_DENSE_PROBE_OPS, SIFT_STAR_LOAD_OPS, SIFT_STAR_PROBE_OPS,
};
use crate::star::dim_cost::STAR_MAX_KEYS;
use crate::star::dim_cost::STAR_MAX_PAY;
use sift_abi::agg::SAGG_C_I32;
use sift_abi::agg::SAGG_C_I64;
use sift_abi::pg::NUMERICOID;

/// `SiftAggSrc` discriminant for table/index attribute (`SAGG_SRC_ATTR`).
pub const SAGG_SRC_ATTR: u32 = 0;

/// `SIFT_AGG_SCALE_DATUM` sentinel (`src/agg/engine.h`).
pub const SIFT_AGG_SCALE_DATUM: i32 = -1;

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

#[derive(Debug)]
pub struct StarClassifyClauseKeyArgs<'a0> {
    pub fact_rti: u32,
    pub dim_relids: &'a0 [u32],
    pub left_mask: u32,
    pub is_clone: bool,
    pub is_key_op: bool,
    pub is_pushed_down: bool,
    pub a_valid: bool,
    pub a_varno: u32,
    pub b_valid: bool,
    pub b_varno: u32,
    pub a_in_outer: bool,
    pub b_in_outer: bool,
}
/// Validates and classifies a single join clause (`clause_key`).
///
/// Returns `0` = reject, `1` = skip (clone), `2` = add key on `dim_out` with
/// `swapped_out` indicating whether `(a, b)` must be swapped so `a` is fact.
pub fn star_classify_clause_key(
    StarClassifyClauseKeyArgs {
        fact_rti,
        dim_relids,
        left_mask,
        is_clone,
        is_key_op,
        is_pushed_down,
        a_valid,
        a_varno,
        b_valid,
        b_varno,
        a_in_outer,
        b_in_outer,
    }: StarClassifyClauseKeyArgs<'_>,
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

/// Returns true iff a dimension table fits the star memory budget (`dim_fits`).
#[inline]
pub fn star_dim_fits(bytes: f64, limited: bool, budget: u64) -> bool {
    let factor = if limited { 2.0 } else { 1.0 };
    bytes * factor <= budget as f64
}

#[derive(Debug)]
pub struct StarAddCostsArgs<'a0, 'a1, 'a2, 'a3> {
    pub found: &'a0 [bool],
    pub dim_costs: &'a1 [f64],
    pub child_rows: &'a2 [f64],
    pub dense: &'a3 [bool],
    pub input_rows: f64,
    pub cpu_operator_cost: f64,
    pub row_tests: bool,
    pub unnest_exists_cost: f64,
    pub key_share: f64,
}
/// Accumulates startup and total extra costs for `star_add_fn`.
pub fn star_add_costs(
    StarAddCostsArgs {
        found,
        dim_costs,
        child_rows,
        dense,
        input_rows,
        cpu_operator_cost,
        row_tests,
        unnest_exists_cost,
        key_share,
    }: StarAddCostsArgs<'_, '_, '_, '_>,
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

/// Sorts candidate fact indices `(relid, tuples)` by `tuples DESC, relid ASC`
/// (`by_tuples_desc`).
pub fn star_sort_facts(relids: &mut [u32], tuples: &mut [f64]) {
    let n = relids.len().min(tuples.len());
    let mut pairs: Vec<(u32, f64)> = (0..n).map(|i| (relids[i], tuples[i])).collect();
    sift_host::sort::sort_by(&mut pairs[..], &mut |a, b| {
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

#[derive(Debug)]
pub struct StarJoinedColPlanArgs {
    pub piped: bool,
    pub derive_raises: bool,
    pub gen_raises: bool,
    pub raises: bool,
    pub plan_ok: bool,
    pub has_vars: bool,
    pub is_native: bool,
    pub key_generic_ok: bool,
    pub jexpr_order: i32,
    pub jexpr_last_order: i32,
    pub jexpr_unordered: bool,
    pub jexpr_row: bool,
    pub jexpr_nonempty: bool,
    pub jexpr_may_raise: bool,
}
/// Evaluates `sift_agg_star_joined_col` eligibility and updates `jexpr` raise
/// ordering state.
pub fn star_joined_col_plan(
    StarJoinedColPlanArgs {
        piped,
        derive_raises,
        gen_raises,
        raises,
        plan_ok,
        has_vars,
        is_native,
        key_generic_ok,
        jexpr_order,
        jexpr_last_order,
        jexpr_unordered,
        jexpr_row,
        jexpr_nonempty,
        jexpr_may_raise,
    }: StarJoinedColPlanArgs,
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

#[derive(Debug)]
pub struct StarResolveColumnArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7, 'a8, 'a9> {
    pub mode: u8,
    pub nkeys: usize,
    pub kcol: &'a0 [i16],
    pub kvarno: &'a1 [u32],
    pub fsrc: &'a2 [u32],
    pub kx: &'a3 [i32],
    pub kres: &'a4 [i32],
    pub null_safe: u32,
    pub ftype: &'a5 [u32],
    pub ktype: &'a6 [u32],
    pub fatt: &'a7 [i32],
    pub npay: usize,
    pub pcol: &'a8 [i16],
    pub pvarno: &'a9 [u32],
    pub var_attno: i16,
    pub var_type: u32,
    pub varno: u32,
    pub var_cls: u32,
    pub is_native: bool,
}
/// Resolution result for `sift_agg_star_column` + `probing_col`.
/// - `action = 0`: rejected
/// - `action = 1`: matched fact probing column (`val_out = fact attno`)
/// - `action = 2`: existing payload slot (`val_out = slot`, `scale_out`)
/// - `action = 3`: new payload slot (`val_out = slot`, `scale_out`)
pub fn star_resolve_column(
    StarResolveColumnArgs {
        mode,
        nkeys,
        kcol,
        kvarno,
        fsrc,
        kx,
        kres,
        null_safe,
        ftype,
        ktype,
        fatt,
        npay,
        pcol,
        pvarno,
        var_attno,
        var_type,
        varno,
        var_cls,
        is_native,
    }: StarResolveColumnArgs<'_, '_, '_, '_, '_, '_, '_, '_, '_, '_>,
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
