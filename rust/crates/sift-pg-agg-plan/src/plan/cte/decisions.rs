//! C-ABI FFI for CTE decisions, grouping-sets bounded arithmetic prover,
//! index advice unit mapping, hybrid member retry, star push clamping, series/semi
//! helpers, unnest 3-valued truth algebra, and scope bin-band/shape/marker rules.

use core::ffi::c_char;
use core::slice;

use sift_planner::{
    ArithBound, advice_trunc_unit, agg_members_again, arith_add_sub, arith_const_bound, arith_div,
    arith_mul, cte_alt_agg_ok, cte_alt_order_ok, cte_lateral_beats, int_width_max_abs,
    semi_rel_too_small, series_cost_exact, star_fit_int_keys, star_fit_int_ranges, truth_apply_op,
    truth_passes_mask,
};
use sift_scope_plan::{
    bin_band_arm_eff, bin_band_finalize, bin_band_remainder, marker_join_reason, scope_shape_reason,
};

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftRsArithBound {
    pub max_abs: f64,
    pub min_nz: f64,
    pub nonzero: bool,
}

impl From<SiftRsArithBound> for ArithBound {
    fn from(b: SiftRsArithBound) -> Self {
        Self {
            max_abs: b.max_abs,
            min_nz: b.min_nz,
            nonzero: b.nonzero,
        }
    }
}

impl From<ArithBound> for SiftRsArithBound {
    fn from(b: ArithBound) -> Self {
        Self {
            max_abs: b.max_abs,
            min_nz: b.min_nz,
            nonzero: b.nonzero,
        }
    }
}

/// Validates and extracts an `ArithBound` from a finite double (`src/agg/plan/gsets_safe.c`).
///
/// # Safety
/// `out` must be valid or null.
pub unsafe extern "C" fn sift_rs_f6_arith_const_bound(v: f64, out: *mut SiftRsArithBound) -> bool {
    let Some(b) = arith_const_bound(v) else {
        return false;
    };
    // SAFETY: `out` is null-checked before writing.
    if let Some(o) = unsafe { out.as_mut() } {
        *o = b.into();
    }
    true
}

/// Returns the max absolute value for an integer bit width (`16`, `32`, `64`).
pub extern "C" fn sift_rs_f6_int_width_max_abs(bits: u8) -> f64 {
    int_width_max_abs(bits)
}

/// Propagates `ArithBound` across `+`/`-` (`op=0`), `*` (`op=1`), `/` (`op=2`).
///
/// # Safety
/// `a`, `b`, and `out` must be valid pointers or null.
pub unsafe extern "C" fn sift_rs_f6_arith_binop(
    op: u8,
    a: *const SiftRsArithBound,
    b: *const SiftRsArithBound,
    is_f8: bool,
    out: *mut SiftRsArithBound,
) -> bool {
    // SAFETY: caller passes valid pointers (null-checked).
    let (Some(ar), Some(br)) = (unsafe { a.as_ref() }, unsafe { b.as_ref() }) else {
        return false;
    };
    let av: ArithBound = (*ar).into();
    let bv: ArithBound = (*br).into();
    let res = match op {
        0 => arith_add_sub(av, bv),
        1 => arith_mul(av, bv, is_f8),
        2 => arith_div(av, bv, is_f8),
        _ => None,
    };
    let Some(r) = res else {
        return false;
    };
    // SAFETY: `out` is null-checked before writing.
    if let Some(o) = unsafe { out.as_mut() } {
        *o = r.into();
    }
    true
}

/// Maps `date_bin` stride to static NUL-terminated `date_trunc` unit name (`index_advice.c`).
pub extern "C" fn sift_rs_f6_advice_trunc_unit(stride_us: i64) -> *const c_char {
    match advice_trunc_unit(stride_us) {
        Some("minute") => c"minute".as_ptr(),
        Some("hour") => c"hour".as_ptr(),
        Some("day") => c"day".as_ptr(),
        Some("week") => c"week".as_ptr(),
        Some("month") => c"month".as_ptr(),
        Some("quarter") => c"quarter".as_ptr(),
        Some("year") => c"year".as_ptr(),
        _ => core::ptr::null(),
    }
}

/// CTE alternative join-order safety check (`src/agg/plan/cte/alternatives.c`).
pub extern "C" fn sift_rs_f6_cte_alt_order_ok(
    serial_append_needed: bool,
    trial_has_par_append: bool,
    full_join_order_needed: bool,
    hoisted: i32,
    bounded_union: bool,
    same_join_order: bool,
) -> bool {
    cte_alt_order_ok(
        serial_append_needed,
        trial_has_par_append,
        full_join_order_needed,
        hoisted,
        bounded_union,
        same_join_order,
    )
}

/// CTE alternative aggregate acceptance check (`src/agg/plan/cte/alternatives.c`).
pub extern "C" fn sift_rs_f6_cte_alt_agg_ok(
    trial_has_agg: bool,
    union_scans_safe: bool,
    union_collapsed: bool,
    left_partials: bool,
    trial_has_family: bool,
    plain_has_family: bool,
) -> bool {
    cte_alt_agg_ok(
        trial_has_agg,
        union_scans_safe,
        union_collapsed,
        left_partials,
        trial_has_family,
        plain_has_family,
    )
}

/// Lateral CTE sharing cost comparison (`src/agg/plan/cte/alternatives.c`).
pub extern "C" fn sift_rs_f6_cte_lateral_beats(
    order_ok: bool,
    ds: i32,
    db: i32,
    cs: f64,
    extra: f64,
    cb: f64,
    fuzz: f64,
) -> bool {
    cte_lateral_beats(order_ok, ds, db, cs, extra, cb, fuzz)
}

/// Hybrid map-member retry check (`src/agg/plan/hybrid.c`).
pub extern "C" fn sift_rs_f6_agg_members_again(
    members: bool,
    reads_map_members: bool,
    ok: bool,
    int_casts: bool,
    exact_values: bool,
    members_raise: bool,
    has_post_filter: bool,
) -> bool {
    agg_members_again(
        members,
        reads_map_members,
        ok,
        int_casts,
        exact_values,
        members_raise,
        has_post_filter,
    )
}

/// Clamps star-join integer push keys to `[tlo, thi]` (`src/agg/star/keys.c`).
///
/// # Safety
/// `src` and `dst` must cover `n` elements when `n > 0`.
pub unsafe extern "C" fn sift_rs_f6_star_fit_int_keys(
    src: *const i64,
    n: u32,
    tlo: i64,
    thi: i64,
    dst: *mut i64,
) -> u32 {
    if src.is_null() || dst.is_null() || n == 0 {
        return 0;
    }
    let len = n as usize;
    // SAFETY: caller guarantees `src` has `n` readable elements.
    let s = unsafe { slice::from_raw_parts(src, len) };
    // SAFETY: caller guarantees `dst` has `n` writable elements.
    let d = unsafe { slice::from_raw_parts_mut(dst, len) };
    star_fit_int_keys(s, tlo, thi, d) as u32
}

/// Clamps star-join integer push ranges in place (`src/agg/star/keys.c`).
///
/// # Safety
/// `los` and `his` must cover `n` writable elements when `n > 0`.
pub unsafe extern "C" fn sift_rs_f6_star_fit_int_ranges(
    los: *mut i64,
    his: *mut i64,
    n: u32,
    tlo: i64,
    thi: i64,
) -> u32 {
    if los.is_null() || his.is_null() || n == 0 {
        return 0;
    }
    let len = n as usize;
    // SAFETY: caller guarantees `los` and `his` have `n` writable elements.
    let l = unsafe { slice::from_raw_parts_mut(los, len) };
    // SAFETY: caller guarantees `his` has `n` writable elements.
    let h = unsafe { slice::from_raw_parts_mut(his, len) };
    star_fit_int_ranges(l, h, tlo, thi) as u32
}

/// Lateral `generate_series` per-pair cost (`src/agg/join/series_plan.c`).
pub extern "C" fn sift_rs_f6_series_cost(pairs: f64, cpu_operator_cost: f64) -> f64 {
    series_cost_exact(pairs, cpu_operator_cost)
}

/// Semi-join tiny-relation skip check (`src/agg/join/semi.c`).
pub extern "C" fn sift_rs_f6_semi_rel_too_small(force: bool, pages: f64, tuples: f64) -> bool {
    semi_rel_too_small(force, pages, tuples)
}

/// Applies `NOT` or `BooleanTest` to a 3-valued truth table (`src/agg/unnest/exists_flags.c`).
///
/// # Safety
/// `tv` must point to 3 writable `u8` entries.
pub unsafe extern "C" fn sift_rs_f6_truth_apply_op(is_not: bool, booltesttype: u8, tv: *mut u8) {
    if tv.is_null() {
        return;
    }
    // SAFETY: caller passes a pointer to `[u8; 3]`.
    let arr = unsafe { &mut *(tv as *mut [u8; 3]) };
    truth_apply_op(is_not, booltesttype, arr);
}

/// Computes `TV_BIT` pass mask from a 3-valued truth table (`src/agg/unnest/exists_flags.c`).
///
/// # Safety
/// `tv` must point to 3 readable `u8` entries.
pub unsafe extern "C" fn sift_rs_f6_truth_passes_mask(tv: *const u8) -> u32 {
    if tv.is_null() {
        return 0;
    }
    // SAFETY: caller passes a pointer to `[u8; 3]`.
    let arr = unsafe { *(tv as *const [u8; 3]) };
    truth_passes_mask(arr)
}

/// Computes effective new-band bitmask for a `CASE WHEN` arm (`src/agg/scope/bin_band.c`).
///
/// # Safety
/// `seen` must be a valid mutable pointer.
pub unsafe extern "C" fn sift_rs_f6_bin_band_arm_eff(pm: u8, map_mode: bool, seen: *mut u8) -> u8 {
    // SAFETY: `seen` is null-checked before mutating.
    let Some(s) = (unsafe { seen.as_mut() }) else {
        return 0;
    };
    bin_band_arm_eff(pm, map_mode, s)
}

/// Returns the uncovered remainder mask for scope bin bands (`src/agg/scope/bin_band.c`).
pub extern "C" fn sift_rs_f6_bin_band_remainder(map_mode: bool, seen: u8) -> u8 {
    bin_band_remainder(map_mode, seen)
}

/// Finalizes and validates scope bin bands (`src/agg/scope/bin_band.c`).
///
/// # Safety
/// Slices must cover `naggs` and `nbin_bands` elements respectively.
pub unsafe extern "C" fn sift_rs_f6_bin_band_finalize(
    nbin_bands: u32,
    bin_qual_meas: i32,
    bin_band_meas: i32,
    bin_qual_mask: u8,
    map_each: bool,
    has_dim_usage: bool,
    nlookups: i32,
    has_distinct_agg: bool,
    has_keys_col: bool,
    map_agg_mask: u32,
    agg_kinds: *const u32,
    agg_fclauses: *const i32,
    agg_attnos: *const i32,
    naggs: u32,
    band_masks: *mut u8,
) -> bool {
    let n = naggs as usize;
    let nb = nbin_bands as usize;
    // SAFETY: caller guarantees `agg_kinds`, `agg_fclauses`, `agg_attnos` hold `n` elements.
    // SAFETY: caller guarantees `agg_fclauses` holds `n` elements.
    // SAFETY: caller guarantees `agg_attnos` holds `n` elements.
    // SAFETY: caller guarantees `band_masks` holds `nb` writable elements.
    let (kinds, fclauses, attnos, masks) = unsafe {
        (
            crate::guard::opt_slice(agg_kinds, n),
            crate::guard::opt_slice(agg_fclauses, n),
            crate::guard::opt_slice(agg_attnos, n),
            crate::guard::opt_slice_mut(band_masks, nb),
        )
    };
    bin_band_finalize(
        nb,
        bin_qual_meas,
        bin_band_meas,
        bin_qual_mask,
        map_each,
        has_dim_usage,
        nlookups,
        has_distinct_agg,
        has_keys_col,
        map_agg_mask,
        kinds,
        fclauses,
        attnos,
        masks,
    )
}

/// Returns static NUL-terminated marker join reason (`src/agg/scope/marker.c`).
pub extern "C" fn sift_rs_f6_marker_join_reason(
    scope_enabled: bool,
    is_pushed_down: bool,
) -> *const c_char {
    match marker_join_reason(scope_enabled, is_pushed_down) {
        "disabled" => c"disabled".as_ptr(),
        "scope qual under an outer join that can null it" => {
            c"scope qual under an outer join that can null it".as_ptr()
        }
        _ => c"scope qual in the ON clause of a join that keeps the scanned rows".as_ptr(),
    }
}

/// Returns static NUL-terminated scope shape refusal explanation (`src/agg/scope/shape.c`).
pub extern "C" fn sift_rs_f6_scope_shape_reason(code: u8) -> *const c_char {
    let _ = scope_shape_reason(code);
    match code {
        0 => c"a sub-select reads the scope relation and is no select of it alone: the relation, a view or a sub-select that projects its columns, and the union of the two paths of a scope, are read from the units".as_ptr(),
        1 => c"the table of keys is a sub-select, a function or a CTE".as_ptr(),
        2 => c"the table of keys is a materialized view or a foreign table".as_ptr(),
        3 => c"the table of keys is sampled, or an inheritance parent whose rows depend on its children".as_ptr(),
        4 => c"the table of keys is read through a view".as_ptr(),
        5 => c"a condition of the table of keys is volatile, reads a sub-select or an executor parameter, or may raise an error".as_ptr(),
        6 => c"the table of keys is joined to another table".as_ptr(),
        7 => c"the scope relation is a table inside a join in the sub-select of a semi join: only a semi join to the scope relation itself is read from the units".as_ptr(),
        8 => c"a scan reads one scope relation: another join to a scope relation stays a join".as_ptr(),
        _ => c"the table of keys may hold a key more than once, and the join counts a row for each of them".as_ptr(),
    }
}
