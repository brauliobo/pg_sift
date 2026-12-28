use core::ffi::c_char;
use core::slice;
use sift_planner::{
    ArithBound, advice_trunc_unit, agg_members_again, arith_add_sub, arith_const_bound, arith_div,
    arith_mul, cte_alt_agg_ok, cte_alt_order_ok, cte_lateral_beats, int_width_max_abs,
    semi_rel_too_small, series_cost_exact, star_fit_int_keys, star_fit_int_ranges, truth_apply_op,
    truth_passes_mask,
};
use sift_scope_plan::{
    BinBandFinalizeArgs, bin_band_arm_eff, bin_band_finalize, bin_band_remainder,
    marker_join_reason, scope_shape_reason,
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
pub unsafe fn sift_rs_f6_arith_const_bound(v: f64, out: *mut SiftRsArithBound) -> bool {
    let Some(b) = arith_const_bound(v) else {
        return false;
    };
    if let Some(o) = unsafe { out.as_mut() } {
        *o = b.into();
    }
    true
}
pub fn sift_rs_f6_int_width_max_abs(bits: u8) -> f64 {
    int_width_max_abs(bits)
}
pub unsafe fn sift_rs_f6_arith_binop(
    op: u8,
    a: *const SiftRsArithBound,
    b: *const SiftRsArithBound,
    is_f8: bool,
    out: *mut SiftRsArithBound,
) -> bool {
    unsafe {
        let (Some(ar), Some(br)) = (a.as_ref(), b.as_ref()) else {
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
        if let Some(o) = out.as_mut() {
            *o = r.into();
        }
        true
    }
}
pub fn sift_rs_f6_advice_trunc_unit(stride_us: i64) -> *const c_char {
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
pub fn sift_rs_f6_cte_alt_order_ok(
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
pub fn sift_rs_f6_cte_alt_agg_ok(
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
pub fn sift_rs_f6_cte_lateral_beats(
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
pub fn sift_rs_f6_agg_members_again(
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
pub unsafe fn sift_rs_f6_star_fit_int_keys(
    src: *const i64,
    n: u32,
    tlo: i64,
    thi: i64,
    dst: *mut i64,
) -> u32 {
    unsafe {
        if src.is_null() || dst.is_null() || n == 0 {
            return 0;
        }
        let len = n as usize;
        let s = slice::from_raw_parts(src, len);
        let d = slice::from_raw_parts_mut(dst, len);
        star_fit_int_keys(s, tlo, thi, d) as u32
    }
}
pub unsafe fn sift_rs_f6_star_fit_int_ranges(
    los: *mut i64,
    his: *mut i64,
    n: u32,
    tlo: i64,
    thi: i64,
) -> u32 {
    unsafe {
        if los.is_null() || his.is_null() || n == 0 {
            return 0;
        }
        let len = n as usize;
        let l = slice::from_raw_parts_mut(los, len);
        let h = slice::from_raw_parts_mut(his, len);
        star_fit_int_ranges(l, h, tlo, thi) as u32
    }
}
pub fn sift_rs_f6_series_cost(pairs: f64, cpu_operator_cost: f64) -> f64 {
    series_cost_exact(pairs, cpu_operator_cost)
}
pub fn sift_rs_f6_semi_rel_too_small(force: bool, pages: f64, tuples: f64) -> bool {
    semi_rel_too_small(force, pages, tuples)
}
pub unsafe fn sift_rs_f6_truth_apply_op(is_not: bool, booltesttype: u8, tv: *mut u8) {
    if tv.is_null() {
        return;
    }
    let arr = unsafe { &mut *(tv as *mut [u8; 3]) };
    truth_apply_op(is_not, booltesttype, arr);
}
pub unsafe fn sift_rs_f6_truth_passes_mask(tv: *const u8) -> u32 {
    if tv.is_null() {
        return 0;
    }
    let arr = unsafe { *(tv as *const [u8; 3]) };
    truth_passes_mask(arr)
}
pub unsafe fn sift_rs_f6_bin_band_arm_eff(pm: u8, map_mode: bool, seen: *mut u8) -> u8 {
    let Some(s) = (unsafe { seen.as_mut() }) else {
        return 0;
    };
    bin_band_arm_eff(pm, map_mode, s)
}
pub fn sift_rs_f6_bin_band_remainder(map_mode: bool, seen: u8) -> u8 {
    bin_band_remainder(map_mode, seen)
}
#[derive(Debug)]
pub struct SiftRsF6BinBandFinalizeArgs<'a0, 'a1, 'a2, 'a3> {
    pub nbin_bands: u32,
    pub bin_qual_meas: i32,
    pub bin_band_meas: i32,
    pub bin_qual_mask: u8,
    pub map_each: bool,
    pub has_dim_usage: bool,
    pub nlookups: i32,
    pub has_distinct_agg: bool,
    pub has_keys_col: bool,
    pub map_agg_mask: u32,
    pub agg_kinds: &'a0 [u32],
    pub agg_fclauses: &'a1 [i32],
    pub agg_attnos: &'a2 [i32],
    pub naggs: u32,
    pub band_masks: &'a3 mut [u8],
}
pub fn sift_rs_f6_bin_band_finalize(
    SiftRsF6BinBandFinalizeArgs {
        nbin_bands,
        bin_qual_meas,
        bin_band_meas,
        bin_qual_mask,
        map_each,
        has_dim_usage,
        nlookups,
        has_distinct_agg,
        has_keys_col,
        map_agg_mask,
        agg_kinds,
        agg_fclauses,
        agg_attnos,
        naggs,
        band_masks,
    }: SiftRsF6BinBandFinalizeArgs<'_, '_, '_, '_>,
) -> bool {
    let (_n, nb) = (naggs as usize, nbin_bands as usize);
    let (kinds, fclauses, attnos, masks) = (agg_kinds, agg_fclauses, agg_attnos, band_masks);
    bin_band_finalize(BinBandFinalizeArgs {
        nbin_bands: nb,
        bin_qual_meas,
        bin_band_meas,
        bin_qual_mask,
        map_each,
        has_dim_usage,
        nlookups,
        has_distinct_agg,
        has_keys_col,
        map_agg_mask,
        agg_kinds: kinds,
        agg_fclauses: fclauses,
        agg_attnos: attnos,
        band_masks: masks,
    })
}
pub fn sift_rs_f6_marker_join_reason(scope_enabled: bool, is_pushed_down: bool) -> *const c_char {
    match marker_join_reason(scope_enabled, is_pushed_down) {
        "disabled" => c"disabled".as_ptr(),
        "scope qual under an outer join that can null it" => {
            c"scope qual under an outer join that can null it".as_ptr()
        }
        _ => c"scope qual in the ON clause of a join that keeps the scanned rows".as_ptr(),
    }
}
pub fn sift_rs_f6_scope_shape_reason(code: u8) -> *const c_char {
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
