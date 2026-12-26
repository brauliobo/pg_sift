//! Thin C-ABI FFI shims for two-level aggregate planning, costing, labels, spine joins,
//! executor arm-order/mode dispatch, paired-arm rollup, and disjointness solver
//! (`src/agg/two/{plan,label,spine,exec,exec_join,disjoint}.c`).

use core::ffi::{CStr, c_char};
use core::slice;

use sift_agg_two::exec_plan::{
    DisjointCell, arms_scan_meta_compat, build_preagg_arm_order, compute_dim_offsets,
    find_per_gran_pair, key_in_all_sets, need_combined_dim_slot, pair_rollup_agg_ok,
    pair_rollup_meta_ok, preagg_arm_state_ok, preagg_dims_supported, select_preagg_arm_mode,
    solve_disjoint_arms, stream_fallback_eligible, two_arm_stored_cells,
};
use sift_agg_two::plan_cost::{
    TwoArmCostEntry, TwoArmCostSummary, TwoDimCostEntry, TwoFoldCostInput,
    accumulate_two_arm_costs, build_grouping_set_mask, check_arm_query_shape,
    classify_join_dim_kind, classify_two_agg_arg, combine_arm_and_dim_costs, compute_fold_cost,
    dist_fuse_class_ok, finalize_two_path_cost, format_agg_label, is_numeric_gen_agg,
    join_dims_within_budget, plan_sort_decision, reduce_cell_read, resolve_vars_side,
    two_agg_kind_shape_ok, vars_in_step_rels,
};

/// C-ABI cell descriptor for `sift_rs_two_solve_disjoint_arms` (`CTwoDisjointCell` in `disjoint.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTwoDisjointCell {
    pub int_val: i64,
    pub text_ptr: *const u8,
    pub text_len: u32,
    pub typid: u32,
    pub kind: u8,
    pub bool_val: bool,
    pub _pad: [u8; 6],
}

/// C-ABI per-arm execution decision (`CTwoArmRunDecision` in `src/agg/two/exec.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CTwoArmRunDecision {
    pub mode: u8,
    pub defer: bool,
    pub allow_bail: bool,
    pub bail_no_cube: bool,
}

/// # Safety
/// `ptr` must be valid for `len` elements when non-null and `len > 0`.
#[inline]
pub(crate) unsafe fn opt_slice<'a, T>(ptr: *const T, len: i32) -> &'a [T] {
    if ptr.is_null() || len <= 0 {
        &[]
    } else {
        // SAFETY: caller guarantees `ptr` is valid for `len` elements.
        unsafe { slice::from_raw_parts(ptr, len as usize) }
    }
}

/// # Safety
/// `ptr` must be valid and writable for `len` elements when non-null and `len > 0`.
#[inline]
pub(crate) unsafe fn opt_slice_mut<'a, T>(ptr: *mut T, len: i32) -> &'a mut [T] {
    if ptr.is_null() || len <= 0 {
        &mut []
    } else {
        // SAFETY: caller guarantees `ptr` is valid and writable for `len` elements.
        unsafe { slice::from_raw_parts_mut(ptr, len as usize) }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn sift_rs_two_check_arm_shape(
    has_group_clause: bool,
    has_aggs: bool,
    has_grouping_sets: bool,
    has_distinct: bool,
    has_window_funcs: bool,
    has_target_srfs: bool,
    has_set_ops: bool,
    has_limit_count: bool,
    has_offset_zero_fence: bool,
    has_sort_clause: bool,
) -> u8 {
    check_arm_query_shape(
        has_group_clause,
        has_aggs,
        has_grouping_sets,
        has_distinct,
        has_window_funcs,
        has_target_srfs,
        has_set_ops,
        has_limit_count,
        has_offset_zero_fence,
        has_sort_clause,
    )
}

/// # Safety
/// `key_indices` must be valid for `n` elements (when `n > 0`); `mask_out` must be valid.
pub(crate) unsafe fn sift_rs_two_build_set_mask(
    key_indices: *const i32,
    n: i32,
    mask_out: *mut u32,
) -> bool {
    // SAFETY: caller upholds pointer contract for `key_indices`.
    let keys = unsafe { opt_slice(key_indices, n) };
    let Some(mask) = build_grouping_set_mask(keys) else {
        return false;
    };
    if !mask_out.is_null() {
        // SAFETY: caller guarantees `mask_out` is writable.
        unsafe { *mask_out = mask };
    }
    true
}

/// # Safety
/// `name` must be null or a valid NUL-terminated C string.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_two_is_numeric_gen_agg(
    in_pg_catalog: bool,
    name: *const c_char,
    has_order: bool,
    is_normal_kind: bool,
    is_variadic: bool,
    nargs: i32,
    arg_is_row: bool,
    has_distinct: bool,
) -> bool {
    let bytes = if name.is_null() {
        &[][..]
    } else {
        // SAFETY: caller guarantees `name` is a NUL-terminated C string.
        unsafe { CStr::from_ptr(name) }.to_bytes()
    };
    is_numeric_gen_agg(
        in_pg_catalog,
        bytes,
        has_order,
        is_normal_kind,
        is_variadic,
        nargs,
        arg_is_row,
        has_distinct,
    )
}

pub(crate) fn sift_rs_two_agg_kind_shape_ok(kind: u32, nargs: i32, arg_is_row: bool) -> bool {
    two_agg_kind_shape_ok(kind, nargs, arg_is_row)
}

pub(crate) fn sift_rs_two_classify_agg_arg(
    is_gen: bool,
    kind: u32,
    arg_typid: u32,
    kind_takes: bool,
    order_ok: bool,
    type_native: bool,
) -> u8 {
    classify_two_agg_arg(is_gen, kind, arg_typid, kind_takes, order_ok, type_native)
}

/// # Safety
/// `arms` must be valid for `narms` elements; `out` must be valid and writable.
pub(crate) unsafe fn sift_rs_two_accum_arm_costs(
    arms: *const TwoArmCostEntry,
    narms: i32,
    out: *mut TwoArmCostSummary,
) {
    if out.is_null() {
        return;
    }
    // SAFETY: caller upholds pointer contract for `arms`.
    let s = accumulate_two_arm_costs(unsafe { opt_slice(arms, narms) });
    // SAFETY: caller guarantees `out` is writable.
    unsafe { *out = s };
}

/// # Safety
/// `sum` must be valid; `dims` valid for `ndims`; out pointers must be valid and writable.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_two_combine_arm_dim_costs(
    sum: *const TwoArmCostSummary,
    use_stored: bool,
    arms_stream: bool,
    shared_savings: f64,
    dim_cache_cost: f64,
    dims: *const TwoDimCostEntry,
    ndims: i32,
    input_rows: f64,
    cpu_tuple_cost: f64,
    cpu_operator_cost: f64,
    startup_out: *mut f64,
    cells_out: *mut f64,
    fold_cells_out: *mut f64,
) {
    if sum.is_null() {
        return;
    }
    // SAFETY: caller guarantees `sum` points to a valid `TwoArmCostSummary`.
    let rs_sum = unsafe { &*sum };
    // SAFETY: caller upholds pointer contract for `dims`.
    let dslice = unsafe { opt_slice(dims, ndims) };
    let (st, c, fc) = combine_arm_and_dim_costs(
        rs_sum,
        use_stored,
        arms_stream,
        shared_savings,
        dim_cache_cost,
        dslice,
        input_rows,
        cpu_tuple_cost,
        cpu_operator_cost,
    );
    if !startup_out.is_null() {
        // SAFETY: caller guarantees `startup_out` is writable.
        unsafe { *startup_out = st };
    }
    if !cells_out.is_null() {
        // SAFETY: caller guarantees `cells_out` is writable.
        unsafe { *cells_out = c };
    }
    if !fold_cells_out.is_null() {
        // SAFETY: caller guarantees `fold_cells_out` is writable.
        unsafe { *fold_cells_out = fc };
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn sift_rs_two_fold_cost(
    join_startup: f64,
    join_per_tuple: f64,
    test_startup: f64,
    test_per_tuple: f64,
    has_having: bool,
    having_sel: f64,
    cells: f64,
    groups: f64,
    spill_cost: f64,
) -> f64 {
    compute_fold_cost(&TwoFoldCostInput {
        join_startup,
        join_per_tuple,
        test_startup,
        test_per_tuple,
        has_having,
        having_sel,
        cells,
        groups,
        spill_cost,
    })
}

/// # Safety
/// Non-null output pointers must be valid and writable.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_two_finalize_path_cost(
    startup_before_fold: f64,
    cells: f64,
    fold_cells: f64,
    fold_extra_cost: f64,
    nkeys: i32,
    naggs: i32,
    sorted: bool,
    groups: f64,
    cpu_operator_cost: f64,
    cpu_tuple_cost: f64,
    startup_out: *mut f64,
    total_out: *mut f64,
    groups_est_out: *mut u32,
) {
    let fin = finalize_two_path_cost(
        startup_before_fold,
        cells,
        fold_cells,
        fold_extra_cost,
        nkeys,
        naggs,
        sorted,
        groups,
        cpu_operator_cost,
        cpu_tuple_cost,
    );
    if !startup_out.is_null() {
        // SAFETY: caller guarantees `startup_out` is writable.
        unsafe { *startup_out = fin.startup };
    }
    if !total_out.is_null() {
        // SAFETY: caller guarantees `total_out` is writable.
        unsafe { *total_out = fin.total };
    }
    if !groups_est_out.is_null() {
        // SAFETY: caller guarantees `groups_est_out` is writable.
        unsafe { *groups_est_out = fin.groups_est };
    }
}

/// # Safety
/// `arms` must be valid for `narms` elements.
pub(crate) unsafe fn sift_rs_two_reduce_cell_read(arms: *const u8, narms: i32) -> u8 {
    // SAFETY: caller upholds pointer contract for `arms`.
    reduce_cell_read(unsafe { opt_slice(arms, narms) })
}

/// # Safety
/// `fn_name` must be null or a valid NUL-terminated C string; `buf` must be writable for `buf_len`.
pub(crate) unsafe fn sift_rs_two_format_agg_label(
    is_aggref: bool,
    aggstar: bool,
    has_distinct: bool,
    cell_read: u8,
    is_int8: bool,
    fn_name: *const c_char,
    buf: *mut c_char,
    buf_len: usize,
) {
    if buf.is_null() || buf_len == 0 {
        return;
    }
    let name_opt = if fn_name.is_null() {
        None
    } else {
        // SAFETY: caller guarantees `fn_name` is a NUL-terminated C string.
        unsafe { CStr::from_ptr(fn_name) }.to_str().ok()
    };
    let s = format_agg_label(
        is_aggref,
        aggstar,
        has_distinct,
        cell_read,
        is_int8,
        name_opt,
    );
    let bytes = s.as_bytes();
    let n = bytes.len().min(buf_len - 1);
    // SAFETY: caller guarantees `buf` is writable for `buf_len` bytes.
    let dst = unsafe { slice::from_raw_parts_mut(buf.cast::<u8>(), buf_len) };
    dst[..n].copy_from_slice(&bytes[..n]);
    dst[n] = 0;
}

pub(crate) fn sift_rs_two_plan_sort_decision(
    has_grouping_sets: bool,
    has_sort_clause: bool,
    all_matched: bool,
    nkeys: i32,
    has_distinct: bool,
    has_window: bool,
) -> u8 {
    plan_sort_decision(
        has_grouping_sets,
        has_sort_clause,
        all_matched,
        nkeys,
        has_distinct,
        has_window,
    )
}

pub(crate) fn sift_rs_two_dist_fuse_class_ok(cls: u32) -> bool {
    dist_fuse_class_ok(cls)
}

pub(crate) fn sift_rs_two_classify_join_dim(
    join_tag: u8,
    in_outer: bool,
    in_inner: bool,
    is_unique_dim: bool,
    is_direct_arms: bool,
) -> i32 {
    classify_join_dim_kind(join_tag, in_outer, in_inner, is_unique_dim, is_direct_arms)
}

/// # Safety
/// `var_sides` must be valid for `n` elements.
pub(crate) unsafe fn sift_rs_two_resolve_vars_side(var_sides: *const i32, n: i32) -> i32 {
    // SAFETY: caller upholds pointer contract for `var_sides`.
    resolve_vars_side(unsafe { opt_slice(var_sides, n) })
}

/// # Safety
/// `var_sides` must be valid for `n` elements.
pub(crate) unsafe fn sift_rs_two_vars_in_step_rels(
    var_sides: *const i32,
    n: i32,
    dim_idx: i32,
) -> bool {
    // SAFETY: caller upholds pointer contract for `var_sides`.
    vars_in_step_rels(unsafe { opt_slice(var_sides, n) }, dim_idx)
}

/// # Safety
/// `rows`, `widths`, `nattrs` must be valid for `ndims` elements.
pub(crate) unsafe fn sift_rs_two_join_dims_within_budget(
    rows: *const f64,
    widths: *const i32,
    nattrs: *const i32,
    ndims: i32,
    hash_budget: f64,
) -> bool {
    // SAFETY: caller upholds pointer contracts.
    let rs = unsafe { opt_slice(rows, ndims) };
    // SAFETY: caller upholds pointer contracts.
    let ws = unsafe { opt_slice(widths, ndims) };
    // SAFETY: caller upholds pointer contracts.
    let na = unsafe { opt_slice(nattrs, ndims) };
    join_dims_within_budget(rs, ws, na, hash_budget)
}

/// # Safety
/// `cells` must be valid for `narms * nkeys`; `text_bytes_eq` for `nkeys`; `out_disjoint` for `narms`.
pub(crate) unsafe fn sift_rs_two_solve_disjoint_arms(
    narms: i32,
    nkeys: i32,
    allow_null_disjoint: bool,
    cells: *const CTwoDisjointCell,
    text_bytes_eq: *const bool,
    out_disjoint: *mut bool,
) {
    if narms <= 0 || out_disjoint.is_null() {
        return;
    }
    let na = narms as usize;
    // SAFETY: caller guarantees `out_disjoint` is writable for `narms`.
    let out = unsafe { opt_slice_mut(out_disjoint, narms) };
    if na <= 1 || nkeys <= 0 || cells.is_null() || text_bytes_eq.is_null() {
        out.fill(false);
        return;
    }
    let nk = nkeys as usize;
    let total = na.saturating_mul(nk);
    // SAFETY: caller guarantees `cells` covers `narms * nkeys`.
    let raw_cells = unsafe { slice::from_raw_parts(cells, total) };
    // SAFETY: caller guarantees `text_bytes_eq` covers `nkeys`.
    let tbe = unsafe { slice::from_raw_parts(text_bytes_eq, nk) };
    let mut rs_cells: Vec<DisjointCell<'_>> = Vec::with_capacity(total);
    let mut types: Vec<u32> = Vec::with_capacity(total);
    for c in raw_cells {
        types.push(c.typid);
        let dc = match c.kind {
            1 => DisjointCell::NullConst,
            2 => DisjointCell::ProvenNotNull,
            3 => DisjointCell::IntConst(c.int_val),
            4 => DisjointCell::BoolConst(c.bool_val),
            5 => {
                let s = if c.text_ptr.is_null() || c.text_len == 0 {
                    &[][..]
                } else {
                    // SAFETY: caller guarantees `text_ptr` covers `text_len` bytes.
                    unsafe { slice::from_raw_parts(c.text_ptr, c.text_len as usize) }
                };
                DisjointCell::TextConst(s)
            }
            _ => DisjointCell::Unknown,
        };
        rs_cells.push(dc);
    }
    solve_disjoint_arms(na, nk, allow_null_disjoint, &rs_cells, &types, tbe, out);
}

/// # Safety
/// Key slices must be valid for `nkeys`; output pointers valid and writable.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_two_find_per_gran_pair(
    x0: i32,
    x1: i32,
    common_mask: u32,
    nkeys: i32,
    k0_kinds: *const u8,
    k0_idx: *const i32,
    k0_null: *const bool,
    k1_kinds: *const u8,
    k1_idx: *const i32,
    k1_null: *const bool,
    a0_out: *mut i32,
    a1_out: *mut i32,
    sub_ecol_out: *mut i32,
) -> bool {
    // SAFETY: caller upholds pointer contracts for all slices.
    let res = find_per_gran_pair(
        x0,
        x1,
        common_mask,
        unsafe { opt_slice(k0_kinds, nkeys) },
        unsafe { opt_slice(k0_idx, nkeys) },
        unsafe { opt_slice(k0_null, nkeys) },
        unsafe { opt_slice(k1_kinds, nkeys) },
        unsafe { opt_slice(k1_idx, nkeys) },
        unsafe { opt_slice(k1_null, nkeys) },
    );
    let Some((a0, a1, ecol)) = res else {
        return false;
    };
    if !a0_out.is_null() {
        // SAFETY: caller guarantees `a0_out` is writable.
        unsafe { *a0_out = a0 };
    }
    if !a1_out.is_null() {
        // SAFETY: caller guarantees `a1_out` is writable.
        unsafe { *a1_out = a1 };
    }
    if !sub_ecol_out.is_null() {
        // SAFETY: caller guarantees `sub_ecol_out` is writable.
        unsafe { *sub_ecol_out = ecol };
    }
    true
}

/// # Safety
/// `stored_cells_out` and `fold_cells_out` must be valid and writable when non-null.
pub(crate) unsafe fn sift_rs_two_arm_stored_cells(
    arm_rows: f64,
    stored: f64,
    gran_rows: f64,
    stored_cells_out: *mut f64,
    fold_cells_out: *mut f64,
) {
    let (sc, fc) = two_arm_stored_cells(arm_rows, stored, gran_rows);
    if !stored_cells_out.is_null() {
        // SAFETY: caller guarantees `stored_cells_out` is writable.
        unsafe { *stored_cells_out = sc };
    }
    if !fold_cells_out.is_null() {
        // SAFETY: caller guarantees `fold_cells_out` is writable.
        unsafe { *fold_cells_out = fc };
    }
}

pub(crate) fn sift_rs_two_need_dim_slot(ndims: i32, dim0_kind: i32) -> bool {
    need_combined_dim_slot(ndims, dim0_kind)
}

/// # Safety
/// `ncols` and `offs_out` must be valid for `ndims` elements.
pub(crate) unsafe fn sift_rs_two_compute_dim_offsets(
    ncols: *const i32,
    ndims: i32,
    offs_out: *mut i32,
) -> i32 {
    // SAFETY: caller upholds pointer contracts.
    compute_dim_offsets(unsafe { opt_slice(ncols, ndims) }, unsafe {
        opt_slice_mut(offs_out, ndims)
    })
}

pub(crate) fn sift_rs_two_preagg_dims_ok(
    ndims: i32,
    dim0_kind: i32,
    has_post: bool,
    has_match_quals: bool,
) -> bool {
    preagg_dims_supported(ndims, dim0_kind, has_post, has_match_quals)
}

pub(crate) fn sift_rs_two_stream_fallback_ok(ndims: i32, dim0_kind: i32, has_post: bool) -> bool {
    stream_fallback_eligible(ndims, dim0_kind, has_post)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn sift_rs_two_preagg_arm_state_ok(
    id_attno: i32,
    ran: bool,
    arm_started: bool,
    has_fallback: bool,
    has_spec: bool,
    has_ext: bool,
    ext_unnest: bool,
    par_strategy: i32,
    has_text_index: bool,
    spec_rows: bool,
    spec_topk: i64,
    nsources: i32,
) -> bool {
    preagg_arm_state_ok(
        id_attno,
        ran,
        arm_started,
        has_fallback,
        has_spec,
        has_ext,
        ext_unnest,
        par_strategy,
        has_text_index,
        spec_rows,
        spec_topk,
        nsources,
    )
}

/// # Safety
/// `order_out` must be valid and writable for `narms` elements.
pub(crate) unsafe fn sift_rs_two_build_arm_order(
    narms: i32,
    has_pair: bool,
    pair_a0: i32,
    pair_a1: i32,
    order_out: *mut i32,
) -> i32 {
    // SAFETY: caller guarantees `order_out` covers `narms`.
    let dst = unsafe { opt_slice_mut(order_out, narms) };
    build_preagg_arm_order(narms.max(0) as usize, has_pair, pair_a0, pair_a1, dst) as i32
}

/// # Safety
/// `out` must be valid and writable when non-null.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_two_select_arm_mode(
    multi: bool,
    is_disjoint: bool,
    has_pair: bool,
    pair_a0: i32,
    pair_a1: i32,
    arm_idx: i32,
    has_fold: bool,
    has_hash: bool,
    run_preagg: bool,
    out: *mut CTwoArmRunDecision,
) {
    if out.is_null() {
        return;
    }
    let d = select_preagg_arm_mode(
        multi,
        is_disjoint,
        has_pair,
        pair_a0,
        pair_a1,
        arm_idx,
        has_fold,
        has_hash,
        run_preagg,
    );
    // SAFETY: caller guarantees `out` is writable.
    unsafe {
        *out = CTwoArmRunDecision {
            mode: d.mode,
            defer: d.defer,
            allow_bail: d.allow_bail,
            bail_no_cube: d.bail_no_cube,
        };
    }
}

/// # Safety
/// `set_masks` must be valid for `nsets` elements.
pub(crate) unsafe fn sift_rs_two_key_in_all_sets(
    k: i32,
    set_masks: *const u32,
    nsets: i32,
) -> bool {
    // SAFETY: caller upholds pointer contract for `set_masks`.
    key_in_all_sets(k, unsafe { opt_slice(set_masks, nsets) })
}

/// # Safety
/// `p0_lookup_group_pay` and `p1_lookup_group_pay` must be valid for `n_lookup_pay` elements.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_two_pair_rollup_meta_ok(
    sub_ecol: i32,
    p0_mapped_raw_leaf: i32,
    p1_mapped_raw_leaf: i32,
    p0_dead_left_dim: i32,
    p1_dead_left_dim: i32,
    p0_mapping_entity_dim: i32,
    p1_mapping_entity_dim: i32,
    p0_lookup_dims: u32,
    p1_lookup_dims: u32,
    p0_lookup_group_pay: *const u32,
    p1_lookup_group_pay: *const u32,
    n_lookup_pay: i32,
    p0_elem_filter_union: u64,
    p0_n_spine_keys: i32,
    p1_n_spine_keys: i32,
    p0_has_month: bool,
    p1_has_month: bool,
    p0_month_shifted: bool,
    p1_month_shifted: bool,
    p0_month_unit: u32,
    p1_month_unit: u32,
    p0_month_date_rcol: i32,
    p1_month_date_rcol: i32,
    p0_month_iv_pay: i32,
    p1_month_iv_pay: i32,
) -> bool {
    // SAFETY: caller upholds pointer contracts.
    let g0 = unsafe { opt_slice(p0_lookup_group_pay, n_lookup_pay) };
    // SAFETY: caller upholds pointer contracts.
    let g1 = unsafe { opt_slice(p1_lookup_group_pay, n_lookup_pay) };
    pair_rollup_meta_ok(
        sub_ecol,
        p0_mapped_raw_leaf,
        p1_mapped_raw_leaf,
        p0_dead_left_dim,
        p1_dead_left_dim,
        p0_mapping_entity_dim,
        p1_mapping_entity_dim,
        p0_lookup_dims,
        p1_lookup_dims,
        g0,
        g1,
        p0_elem_filter_union,
        p0_n_spine_keys,
        p1_n_spine_keys,
        p0_has_month,
        p1_has_month,
        p0_month_shifted,
        p1_month_shifted,
        p0_month_unit,
        p1_month_unit,
        p0_month_date_rcol,
        p1_month_date_rcol,
        p0_month_iv_pay,
        p1_month_iv_pay,
    )
}

/// # Safety
/// `elem_map` must be valid for `ncols` elements.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_two_pair_rollup_agg_ok(
    a0_src: u32,
    a1_src: u32,
    a0_has_bin: bool,
    a1_has_bin: bool,
    a0_ecol: i32,
    a1_ecol: i32,
    bin_eq: bool,
    elem_map: *const i32,
    ncols: i32,
) -> bool {
    // SAFETY: caller upholds pointer contract for `elem_map`.
    pair_rollup_agg_ok(
        a0_src,
        a1_src,
        a0_has_bin,
        a1_has_bin,
        a0_ecol,
        a1_ecol,
        bin_eq,
        unsafe { opt_slice(elem_map, ncols) },
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn sift_rs_two_arms_scan_meta_compat(
    a_nsources: i32,
    b_nsources: i32,
    a_has_star: bool,
    b_has_star: bool,
    a_has_marker: bool,
    b_has_marker: bool,
    a_has_route: bool,
    b_has_route: bool,
    a_route_keys_null: bool,
    b_route_keys_null: bool,
    routes_same: bool,
    a_route_has_next: bool,
    b_route_has_next: bool,
    a_route_summary_oid: u32,
    b_route_summary_oid: u32,
    a_route_ord: u32,
    b_route_ord: u32,
    a_route_once: bool,
    b_route_once: bool,
    has_multi_fn: bool,
    a_has_router: bool,
    b_has_router: bool,
    a_has_ext: bool,
    b_has_ext: bool,
    a_index_oid: u32,
    b_index_oid: u32,
    a_heap_oid: u32,
    b_heap_oid: u32,
    a_group_leaf: i32,
    b_group_leaf: i32,
    a_elem_fn: u32,
    b_elem_fn: u32,
) -> bool {
    arms_scan_meta_compat(
        a_nsources,
        b_nsources,
        a_has_star,
        b_has_star,
        a_has_marker,
        b_has_marker,
        a_has_route,
        b_has_route,
        a_route_keys_null,
        b_route_keys_null,
        routes_same,
        a_route_has_next,
        b_route_has_next,
        a_route_summary_oid,
        b_route_summary_oid,
        a_route_ord,
        b_route_ord,
        a_route_once,
        b_route_once,
        has_multi_fn,
        a_has_router,
        b_has_router,
        a_has_ext,
        b_has_ext,
        a_index_oid,
        b_index_oid,
        a_heap_oid,
        b_heap_oid,
        a_group_leaf,
        b_group_leaf,
        a_elem_fn,
        b_elem_fn,
    )
}
