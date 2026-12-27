//! Safe aggregate planning, distinct-row proof, grouping-set compilation,
//! native aggregate validation, and path costing/dispatch (`src/agg/plan/plan.c`).

/// Finalizes `compile_keys`: returns `(ok, constant_groups)`.
pub fn compile_keys_finish(
    nkeys: i32,
    nconst: i32,
    has_group_clause: bool,
    has_sets: bool,
    has_group_exprs: bool,
    max_keys: i32,
) -> (bool, bool) {
    let constant_groups = nkeys == 0 && has_group_clause && !has_sets;
    let ok = nkeys + nconst <= max_keys
        && (nkeys > 0 || constant_groups || !has_group_exprs || nconst > 0);
    (ok, constant_groups)
}

/// Validates `affine_key` eligibility and initializes `aff_lo`/`aff_hi` when needed.
#[allow(clippy::too_many_arguments)]
pub fn affine_key_prepare(
    has_var: bool,
    nkeys: i32,
    has_sets: bool,
    base_ok: bool,
    base_attno: i32,
    key0_attno: i32,
    key0_derive: i32,
    key0_typid: u32,
    typid: u32,
    is_int4: bool,
    already_affine: bool,
    aff_lo: i64,
    aff_hi: i64,
) -> (bool, i64, i64) {
    if !has_var
        || nkeys == 0
        || has_sets
        || !base_ok
        || base_attno != key0_attno
        || key0_derive != 0
        || key0_typid != typid
    {
        return (false, aff_lo, aff_hi);
    }
    if !already_affine {
        let lo = if is_int4 { i32::MIN as i64 } else { i64::MIN };
        let hi = if is_int4 { i32::MAX as i64 } else { i64::MAX };
        return (true, lo, hi);
    }
    (true, aff_lo, aff_hi)
}

/// Validates post-argument rules in `sift_agg_compile_agg_native`.
///
/// Returns `(ok, set_datum_scale)`.
#[allow(clippy::too_many_arguments)]
pub fn native_agg_post_check(
    arg_ok: bool,
    class_is_none: bool,
    derive_is_pg_expr: bool,
    derive_is_num_expr: bool,
    is_moment_kind: bool,
    is_sum_avg_count: bool,
    two: bool,
    arg2_ok: bool,
    string_agg: bool,
    coll_order_ok: bool,
) -> (bool, bool) {
    if !arg_ok {
        return (false, false);
    }
    if derive_is_pg_expr && is_moment_kind {
        return (false, false);
    }
    if derive_is_num_expr && !is_sum_avg_count {
        return (false, false);
    }
    if two && !arg2_ok {
        return (false, false);
    }
    if !string_agg && !coll_order_ok {
        return (false, false);
    }
    (true, class_is_none)
}

/// Computes derived group-path counts (`groups`, `held`) and early gates in
/// `sift_agg_add_join_path`.
#[allow(clippy::too_many_arguments)]
pub fn join_path_group_counts(
    nkeys: i32,
    nsets: i32,
    floor_groups: f64,
    sets_groups_est: f64,
    sets_groups_raw: f64,
    postgres: bool,
    nparts: i32,
    has_text: bool,
) -> (bool, f64, f64) {
    let nsets_f = nsets.max(1) as f64;
    let groups = if nkeys == 0 {
        nsets_f
    } else if floor_groups > 0.0 {
        floor_groups * nsets_f
    } else {
        sets_groups_est
    };
    if postgres && (nparts != 0 || has_text) {
        return (false, groups, 0.0);
    }
    let held = groups.min(sets_groups_raw);
    (true, groups, held)
}

/// Finalizes `sift_agg_add_join_path` costs and flags.
///
/// Returns `(startup, total, groups_est, can_par_add, parallel_safe_base)`.
#[allow(clippy::too_many_arguments)]
pub fn join_path_finalize_costs(
    startup_in: f64,
    total_in: f64,
    aggs_row_cost: f64,
    agg_rows: f64,
    extra_startup: f64,
    extra_total: f64,
    passes_extra: f64,
    spill: f64,
    groups: f64,
    has_num_paths: bool,
    has_ext: bool,
    path_avgs: i32,
    postgres: bool,
    max_par_workers: i32,
    has_parent_root: bool,
) -> (f64, f64, u32, bool, bool) {
    let startup = startup_in + extra_startup + passes_extra + spill;
    let raw_total = total_in + aggs_row_cost * agg_rows + extra_total + passes_extra + spill;
    let total = raw_total.max(startup);
    let groups_est = groups.min(i32::MAX as f64).max(0.0) as u32;
    let try_par = !(has_num_paths || (has_ext && path_avgs > 0));
    let can_be_par_safe_base = !postgres && has_parent_root && max_par_workers >= 0;
    (startup, total, groups_est, try_par, can_be_par_safe_base)
}

/// Scales `extra_total` when a derived preagg covers part of an unnest scan.
#[inline]
pub fn scale_preagg_extra_total(
    has_derived_preagg: bool,
    has_elem_rel: bool,
    extra_startup: f64,
    extra_total: f64,
    preagg_scale: f64,
) -> f64 {
    if has_derived_preagg && has_elem_rel {
        extra_startup + (extra_total - extra_startup).max(0.0) * preagg_scale
    } else {
        extra_total
    }
}

/// Evaluates whether a single `SiftAggXDim` key matches a map-key `Var`.
#[allow(clippy::too_many_arguments)]
#[inline]
pub fn xdim_key_is_map_key(
    dim_matches: bool,
    is_src_elem: bool,
    fslot: i32,
    kx: i32,
    kres: i32,
    null_safe_bit: u32,
    ftype: u32,
    ktype: u32,
    kcol: i32,
    varattno: i32,
    kvarno: u32,
    varno: u32,
) -> bool {
    dim_matches
        && is_src_elem
        && fslot == 0
        && kx == 0
        && kres == 0
        && null_safe_bit == 0
        && ftype == ktype
        && kcol == varattno
        && (kvarno == 0 || kvarno == varno)
}

/// Evaluates whether `sift_agg_plan_path` should call `sift_agg_fuse_plan_paths`.
#[inline]
pub fn should_fuse_plan_paths(
    may_raise: bool,
    fuse_done: bool,
    has_parent_root: bool,
    has_setop: bool,
    has_ctes: bool,
    has_subplans: bool,
) -> bool {
    !may_raise && !fuse_done && (has_parent_root || has_setop || has_ctes || has_subplans)
}
