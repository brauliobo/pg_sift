//! Safe aggregate planning, distinct-row proof, grouping-set compilation,
//! native aggregate validation, and path costing/dispatch (`src/agg/plan/plan.c`).

/// Aggregate kinds mirrored from `src/agg/agg.h` (passed as opaque `u8` codes
/// by C; only specific checked constants are compared via parameters).
pub const NATIVE_OK: u8 = 1;
pub const NATIVE_FAIL: u8 = 0;

/// Packed `SiftAggXDim` key entry stride (`8` `u32` words) for `var_is_map_key`.
pub const XDIM_KEY_STRIDE: usize = 8;

/// Evaluates `in_all_group_sets`: returns whether `target_ref` appears in every
/// grouping set represented by `(set_offsets, set_refs)`.
pub fn in_all_group_sets(set_offsets: &[u32], set_refs: &[i32], target_ref: i32) -> bool {
    if set_offsets.len() < 2 {
        return true;
    }
    for w in set_offsets.windows(2) {
        let lo = w[0] as usize;
        let hi = w[1] as usize;
        if lo > hi || hi > set_refs.len() {
            return false;
        }
        if !set_refs[lo..hi].contains(&target_ref) {
            return false;
        }
    }
    true
}

/// Evaluates `var_is_map_key` over packed `(dim_key_entries)` for one candidate `Var`.
///
/// Each entry in `dim_keys` is 8 `u32` words:
/// `[0] dim_matches` (1 if `xd->mode == SAGG_J_INNER_EQUI && bms_is_member(varno, drel->relids)`),
/// `[1] is_src_elem` (1 if `xd->fsrc[k] == SAGG_SRC_ELEM`),
/// `[2] fslot`, `[3] kx`, `[4] kres`,
/// `[5] null_safe_bit` (0 or 1),
/// `[6] type_eq` (1 if `xd->ftype[k] == xd->ktype[k]`),
/// `[7] col_and_varno_match` (1 if `xd->kcol[k] == varattno && (kvarno == 0 || kvarno == varno)`).
pub fn var_is_map_key_eval(
    varlevelsup: i32,
    nulling_empty: bool,
    varno: u32,
    varattno: i32,
    elem_relid: u32,
    dim_keys: &[u32],
) -> bool {
    if varlevelsup != 0 || !nulling_empty {
        return false;
    }
    if varno == elem_relid && varattno == 1 {
        return true;
    }
    let n = dim_keys.len() / XDIM_KEY_STRIDE;
    for i in 0..n {
        let b = i * XDIM_KEY_STRIDE;
        if dim_keys[b] != 0
            && dim_keys[b + 1] != 0
            && dim_keys[b + 2] == 0
            && dim_keys[b + 3] == 0
            && dim_keys[b + 4] == 0
            && dim_keys[b + 5] == 0
            && dim_keys[b + 6] != 0
            && dim_keys[b + 7] != 0
        {
            return true;
        }
    }
    false
}

/// Evaluates `distinct_counts_rows` top-level gate and group-clause scan.
///
/// `sgc_entries`: 4 `u32` words per `SortGroupClause`:
/// `[0] is_map_key`, `[1] tle_ref`, `[2] eqop_valid`, `[3] coll_det`.
#[allow(clippy::too_many_arguments)]
pub fn distinct_counts_rows_eval(
    has_series_rel: bool,
    ext_on_keeps_fact: bool,
    has_xseed: bool,
    ndims: i32,
    ext_no_fanout: bool,
    distinct_key_of_row: bool,
    arg_nulling_empty: bool,
    x_unnest: bool,
    has_elem_rel: bool,
    elem_is_each: bool,
    set_offsets: &[u32],
    set_refs: &[i32],
    sgc_entries: &[u32],
) -> bool {
    if has_series_rel
        || ext_on_keeps_fact
        || !has_xseed
        || (ndims > 0 && !ext_no_fanout)
        || !distinct_key_of_row
        || !arg_nulling_empty
    {
        return false;
    }
    if !x_unnest && !has_elem_rel {
        return true;
    }
    if !has_elem_rel || !x_unnest || !elem_is_each {
        return false;
    }
    let n = sgc_entries.len() / 4;
    for i in 0..n {
        let b = i * 4;
        if sgc_entries[b] != 0
            && sgc_entries[b + 2] != 0
            && sgc_entries[b + 3] != 0
            && in_all_group_sets(set_offsets, set_refs, sgc_entries[b + 1] as i32)
        {
            return true;
        }
    }
    false
}

/// Maps `ref` through `(gclause_refs, key_bits)` (`key_index_of`).
pub fn key_index_of(gclause_refs: &[u32], key_bits: &[i32], target_ref: u32) -> i32 {
    let n = gclause_refs.len().min(key_bits.len());
    for i in 0..n {
        if gclause_refs[i] == target_ref {
            return key_bits[i];
        }
    }
    -1
}

/// Compiles a `GroupingFunc` (`compile_grouping`), filling `keys_out`.
pub fn compile_grouping_eval(
    agglevelsup: i32,
    max_keys: usize,
    gclause_refs: &[u32],
    key_bits: &[i32],
    gf_refs: &[i32],
) -> Option<Vec<i32>> {
    if gf_refs.len() > max_keys || agglevelsup != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(gf_refs.len());
    for &r in gf_refs {
        let k = key_index_of(gclause_refs, key_bits, r as u32);
        if k < 0 {
            return None;
        }
        out.push(k);
    }
    Some(out)
}

/// Compiles all grouping sets into bitmasks (`compile_sets`).
pub fn compile_sets_eval(
    gclause_refs: &[u32],
    key_bits: &[i32],
    set_offsets: &[u32],
    set_refs: &[i32],
) -> Option<Vec<u32>> {
    if set_offsets.is_empty() {
        return Some(Vec::new());
    }
    let nsets = set_offsets.len() - 1;
    let mut masks = Vec::with_capacity(nsets);
    for s in 0..nsets {
        let lo = set_offsets[s] as usize;
        let hi = set_offsets[s + 1] as usize;
        if lo > hi || hi > set_refs.len() {
            return None;
        }
        let mut mask = 0u32;
        for &r in &set_refs[lo..hi] {
            let k = key_index_of(gclause_refs, key_bits, r as u32);
            if !(0..32).contains(&k) {
                return None;
            }
            mask |= 1u32 << (k as u32);
        }
        masks.push(mask);
    }
    Some(masks)
}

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
