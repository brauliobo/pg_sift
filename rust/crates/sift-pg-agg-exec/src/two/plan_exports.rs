use core::ffi::{CStr, c_char};
use core::slice;
use sift_agg_two::exec_plan::{
    DisjointCell, FindPerGranPairArgs, PairRollupAggOkArgs, PairRollupMetaOkArgs,
    SelectPreaggArmModeArgs, build_preagg_arm_order, compute_dim_offsets, find_per_gran_pair,
    key_in_all_sets, pair_rollup_agg_ok, pair_rollup_meta_ok, select_preagg_arm_mode,
    solve_disjoint_arms, two_arm_stored_cells,
};
use sift_agg_two::plan_cost::{
    CombineArmAndDimCostsArgs, FinalizeTwoPathCostArgs, IsNumericGenAggArgs, TwoArmCostEntry,
    TwoArmCostSummary, TwoDimCostEntry, TwoFoldCostInput, accumulate_two_arm_costs,
    build_grouping_set_mask, combine_arm_and_dim_costs, compute_fold_cost, finalize_two_path_cost,
    format_agg_label, is_numeric_gen_agg, join_dims_within_budget, reduce_cell_read,
    resolve_vars_side, vars_in_step_rels,
};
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
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CTwoArmRunDecision {
    pub mode: u8,
    pub defer: bool,
    pub allow_bail: bool,
    pub bail_no_cube: bool,
}
#[inline]
pub unsafe fn opt_slice<'a, T>(ptr: *const T, len: i32) -> &'a [T] {
    if ptr.is_null() || len <= 0 {
        &[]
    } else {
        unsafe { slice::from_raw_parts(ptr, len as usize) }
    }
}
#[inline]
pub unsafe fn opt_slice_mut<'a, T>(ptr: *mut T, len: i32) -> &'a mut [T] {
    if ptr.is_null() || len <= 0 {
        &mut []
    } else {
        unsafe { slice::from_raw_parts_mut(ptr, len as usize) }
    }
}
pub fn sift_rs_two_build_set_mask(key_indices: &[i32], mask_out: &mut u32) -> bool {
    let Some(mask) = build_grouping_set_mask(key_indices) else {
        return false;
    };
    *mask_out = mask;
    true
}
#[derive(Debug)]
pub struct SiftRsTwoIsNumericGenAggArgs {
    pub in_pg_catalog: bool,
    pub name: *const c_char,
    pub has_order: bool,
    pub is_normal_kind: bool,
    pub is_variadic: bool,
    pub nargs: i32,
    pub arg_is_row: bool,
    pub has_distinct: bool,
}
pub unsafe fn sift_rs_two_is_numeric_gen_agg(
    SiftRsTwoIsNumericGenAggArgs {
        in_pg_catalog,
        name,
        has_order,
        is_normal_kind,
        is_variadic,
        nargs,
        arg_is_row,
        has_distinct,
    }: SiftRsTwoIsNumericGenAggArgs,
) -> bool {
    let bytes = if name.is_null() {
        &[][..]
    } else {
        unsafe { CStr::from_ptr(name) }.to_bytes()
    };
    is_numeric_gen_agg(IsNumericGenAggArgs {
        in_pg_catalog,
        name: bytes,
        has_order,
        is_normal_kind,
        is_variadic,
        nargs,
        arg_is_row,
        has_distinct,
    })
}
pub fn sift_rs_two_accum_arm_costs(arms: &[TwoArmCostEntry], out: &mut TwoArmCostSummary) {
    let s = accumulate_two_arm_costs(arms);
    *out = s;
}
#[derive(Debug)]
pub struct SiftRsTwoCombineArmDimCostsArgs<'a0, 'a1, 'a2, 'a3> {
    pub rs_sum: &'a0 TwoArmCostSummary,
    pub use_stored: bool,
    pub arms_stream: bool,
    pub shared_savings: f64,
    pub dim_cache_cost: f64,
    pub dims: *const TwoDimCostEntry,
    pub ndims: i32,
    pub input_rows: f64,
    pub cpu_tuple_cost: f64,
    pub cpu_operator_cost: f64,
    pub startup_out: &'a1 mut f64,
    pub cells_out: &'a2 mut f64,
    pub fold_cells_out: &'a3 mut f64,
}
pub unsafe fn sift_rs_two_combine_arm_dim_costs(
    SiftRsTwoCombineArmDimCostsArgs {
        rs_sum,
        use_stored,
        arms_stream,
        shared_savings,
        dim_cache_cost,
        dims,
        ndims,
        input_rows,
        cpu_tuple_cost,
        cpu_operator_cost,
        startup_out,
        cells_out,
        fold_cells_out,
    }: SiftRsTwoCombineArmDimCostsArgs<'_, '_, '_, '_>,
) {
    let dslice = unsafe { opt_slice(dims, ndims) };
    let (st, c, fc) = combine_arm_and_dim_costs(CombineArmAndDimCostsArgs {
        sum: rs_sum,
        use_stored,
        arms_stream,
        shared_savings,
        dim_cache_cost,
        dims: dslice,
        input_rows,
        cpu_tuple_cost,
        cpu_operator_cost,
    });
    *startup_out = st;
    *cells_out = c;
    *fold_cells_out = fc;
}
#[derive(Debug)]
pub struct SiftRsTwoFoldCostArgs {
    pub join_startup: f64,
    pub join_per_tuple: f64,
    pub test_startup: f64,
    pub test_per_tuple: f64,
    pub has_having: bool,
    pub having_sel: f64,
    pub cells: f64,
    pub groups: f64,
    pub spill_cost: f64,
}
pub fn sift_rs_two_fold_cost(
    SiftRsTwoFoldCostArgs {
        join_startup,
        join_per_tuple,
        test_startup,
        test_per_tuple,
        has_having,
        having_sel,
        cells,
        groups,
        spill_cost,
    }: SiftRsTwoFoldCostArgs,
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
#[derive(Debug)]
pub struct SiftRsTwoFinalizePathCostArgs<'a0, 'a1> {
    pub startup_before_fold: f64,
    pub cells: f64,
    pub fold_cells: f64,
    pub fold_extra_cost: f64,
    pub nkeys: i32,
    pub naggs: i32,
    pub sorted: bool,
    pub groups: f64,
    pub cpu_operator_cost: f64,
    pub cpu_tuple_cost: f64,
    pub startup_out: &'a0 mut f64,
    pub total_out: &'a1 mut f64,
    pub groups_est_out: *mut u32,
}
pub unsafe fn sift_rs_two_finalize_path_cost(
    SiftRsTwoFinalizePathCostArgs {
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
        startup_out,
        total_out,
        groups_est_out,
    }: SiftRsTwoFinalizePathCostArgs<'_, '_>,
) {
    let fin = finalize_two_path_cost(FinalizeTwoPathCostArgs {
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
    });
    *startup_out = fin.startup;
    *total_out = fin.total;
    unsafe { sift_pg_base::guard::write_opt(groups_est_out, fin.groups_est) };
}
pub fn sift_rs_two_reduce_cell_read(arms: &[u8]) -> u8 {
    reduce_cell_read(arms)
}
#[derive(Debug)]
pub struct SiftRsTwoFormatAggLabelArgs {
    pub is_aggref: bool,
    pub aggstar: bool,
    pub has_distinct: bool,
    pub cell_read: u8,
    pub is_int8: bool,
    pub fn_name: *const c_char,
    pub buf: *mut c_char,
    pub buf_len: usize,
}
pub unsafe fn sift_rs_two_format_agg_label(
    SiftRsTwoFormatAggLabelArgs {
        is_aggref,
        aggstar,
        has_distinct,
        cell_read,
        is_int8,
        fn_name,
        buf,
        buf_len,
    }: SiftRsTwoFormatAggLabelArgs,
) {
    unsafe {
        if buf.is_null() || buf_len == 0 {
            return;
        }
        let name_opt = if fn_name.is_null() {
            None
        } else {
            CStr::from_ptr(fn_name).to_str().ok()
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
        let dst = slice::from_raw_parts_mut(buf.cast::<u8>(), buf_len);
        dst[..n].copy_from_slice(&bytes[..n]);
        dst[n] = 0;
    }
}
pub fn sift_rs_two_resolve_vars_side(var_sides: &[i32]) -> i32 {
    resolve_vars_side(var_sides)
}
pub fn sift_rs_two_vars_in_step_rels(var_sides: &[i32], dim_idx: i32) -> bool {
    vars_in_step_rels(var_sides, dim_idx)
}
pub fn sift_rs_two_join_dims_within_budget(
    rs: &[f64],
    ws: &[i32],
    na: &[i32],
    hash_budget: f64,
) -> bool {
    join_dims_within_budget(rs, ws, na, hash_budget)
}
pub unsafe fn sift_rs_two_solve_disjoint_arms(
    narms: i32,
    nkeys: i32,
    allow_null_disjoint: bool,
    cells: *const CTwoDisjointCell,
    text_bytes_eq: *const bool,
    out_disjoint: *mut bool,
) {
    unsafe {
        if narms <= 0 || out_disjoint.is_null() {
            return;
        }
        let na = narms as usize;
        let out = opt_slice_mut(out_disjoint, narms);
        if na <= 1 || nkeys <= 0 || cells.is_null() || text_bytes_eq.is_null() {
            out.fill(false);
            return;
        }
        let nk = nkeys as usize;
        let total = na.saturating_mul(nk);
        let (raw_cells, tbe) = (
            slice::from_raw_parts(cells, total),
            slice::from_raw_parts(text_bytes_eq, nk),
        );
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
                        slice::from_raw_parts(c.text_ptr, c.text_len as usize)
                    };
                    DisjointCell::TextConst(s)
                }
                _ => DisjointCell::Unknown,
            };
            rs_cells.push(dc);
        }
        solve_disjoint_arms(na, nk, allow_null_disjoint, &rs_cells, &types, tbe, out);
    }
}
#[derive(Debug)]
pub struct SiftRsTwoFindPerGranPairArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7, 'a8> {
    pub x0: i32,
    pub x1: i32,
    pub common_mask: u32,
    pub k0_kinds: &'a0 [u8],
    pub k0_idx: &'a1 [i32],
    pub k0_null: &'a2 [bool],
    pub k1_kinds: &'a3 [u8],
    pub k1_idx: &'a4 [i32],
    pub k1_null: &'a5 [bool],
    pub a0_out: &'a6 mut i32,
    pub a1_out: &'a7 mut i32,
    pub sub_ecol_out: &'a8 mut i32,
}
pub fn sift_rs_two_find_per_gran_pair(
    SiftRsTwoFindPerGranPairArgs {
        x0,
        x1,
        common_mask,
        k0_kinds,
        k0_idx,
        k0_null,
        k1_kinds,
        k1_idx,
        k1_null,
        a0_out,
        a1_out,
        sub_ecol_out,
    }: SiftRsTwoFindPerGranPairArgs<'_, '_, '_, '_, '_, '_, '_, '_, '_>,
) -> bool {
    let res = find_per_gran_pair(FindPerGranPairArgs {
        x0,
        x1,
        common_mask,
        k0_kinds,
        k0_idx,
        k0_null,
        k1_kinds,
        k1_idx,
        k1_null,
    });
    let Some((a0, a1, ecol)) = res else {
        return false;
    };
    *a0_out = a0;
    *a1_out = a1;
    *sub_ecol_out = ecol;
    true
}
pub unsafe fn sift_rs_two_arm_stored_cells(
    arm_rows: f64,
    stored: f64,
    gran_rows: f64,
    stored_cells_out: &mut f64,
    fold_cells_out: &mut f64,
) {
    let (sc, fc) = two_arm_stored_cells(arm_rows, stored, gran_rows);
    *stored_cells_out = sc;
    unsafe { sift_pg_base::guard::write_opt(fold_cells_out, fc) };
}
pub unsafe fn sift_rs_two_compute_dim_offsets(
    ncols: *const i32,
    ndims: i32,
    offs_out: *mut i32,
) -> i32 {
    unsafe { compute_dim_offsets(opt_slice(ncols, ndims), opt_slice_mut(offs_out, ndims)) }
}
pub unsafe fn sift_rs_two_build_arm_order(
    narms: i32,
    has_pair: bool,
    pair_a0: i32,
    pair_a1: i32,
    order_out: *mut i32,
) -> i32 {
    let dst = unsafe { opt_slice_mut(order_out, narms) };
    build_preagg_arm_order(narms.max(0) as usize, has_pair, pair_a0, pair_a1, dst) as i32
}
#[derive(Debug)]
pub struct SiftRsTwoSelectArmModeArgs<'a0> {
    pub multi: bool,
    pub is_disjoint: bool,
    pub has_pair: bool,
    pub pair_a0: i32,
    pub pair_a1: i32,
    pub arm_idx: i32,
    pub has_fold: bool,
    pub has_hash: bool,
    pub run_preagg: bool,
    pub out: &'a0 mut CTwoArmRunDecision,
}
pub fn sift_rs_two_select_arm_mode(
    SiftRsTwoSelectArmModeArgs {
        multi,
        is_disjoint,
        has_pair,
        pair_a0,
        pair_a1,
        arm_idx,
        has_fold,
        has_hash,
        run_preagg,
        out,
    }: SiftRsTwoSelectArmModeArgs<'_>,
) {
    let d = select_preagg_arm_mode(SelectPreaggArmModeArgs {
        multi,
        is_disjoint,
        has_pair,
        pair_a0,
        pair_a1,
        arm_idx,
        has_fold,
        has_hash,
        run_preagg,
    });
    *out = CTwoArmRunDecision {
        mode: d.mode,
        defer: d.defer,
        allow_bail: d.allow_bail,
        bail_no_cube: d.bail_no_cube,
    };
}
pub unsafe fn sift_rs_two_key_in_all_sets(k: i32, set_masks: *const u32, nsets: i32) -> bool {
    key_in_all_sets(k, unsafe { opt_slice(set_masks, nsets) })
}
#[derive(Debug)]
pub struct SiftRsTwoPairRollupMetaOkArgs<'a0, 'a1> {
    pub sub_ecol: i32,
    pub p0_mapped_raw_leaf: i32,
    pub p1_mapped_raw_leaf: i32,
    pub p0_dead_left_dim: i32,
    pub p1_dead_left_dim: i32,
    pub p0_mapping_entity_dim: i32,
    pub p1_mapping_entity_dim: i32,
    pub p0_lookup_dims: u32,
    pub p1_lookup_dims: u32,
    pub g0: &'a0 [u32],
    pub g1: &'a1 [u32],
    pub p0_elem_filter_union: u64,
    pub p0_n_spine_keys: i32,
    pub p1_n_spine_keys: i32,
    pub p0_has_month: bool,
    pub p1_has_month: bool,
    pub p0_month_shifted: bool,
    pub p1_month_shifted: bool,
    pub p0_month_unit: u32,
    pub p1_month_unit: u32,
    pub p0_month_date_rcol: i32,
    pub p1_month_date_rcol: i32,
    pub p0_month_iv_pay: i32,
    pub p1_month_iv_pay: i32,
}
pub fn sift_rs_two_pair_rollup_meta_ok(
    SiftRsTwoPairRollupMetaOkArgs {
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
    }: SiftRsTwoPairRollupMetaOkArgs<'_, '_>,
) -> bool {
    pair_rollup_meta_ok(PairRollupMetaOkArgs {
        sub_ecol,
        p0_mapped_raw_leaf,
        p1_mapped_raw_leaf,
        p0_dead_left_dim,
        p1_dead_left_dim,
        p0_mapping_entity_dim,
        p1_mapping_entity_dim,
        p0_lookup_dims,
        p1_lookup_dims,
        p0_lookup_group_pay: g0,
        p1_lookup_group_pay: g1,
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
    })
}
#[derive(Debug)]
pub struct SiftRsTwoPairRollupAggOkArgs<'a0> {
    pub a0_src: u32,
    pub a1_src: u32,
    pub a0_has_bin: bool,
    pub a1_has_bin: bool,
    pub a0_ecol: i32,
    pub a1_ecol: i32,
    pub bin_eq: bool,
    pub elem_map: &'a0 [i32],
}
pub fn sift_rs_two_pair_rollup_agg_ok(
    SiftRsTwoPairRollupAggOkArgs {
        a0_src,
        a1_src,
        a0_has_bin,
        a1_has_bin,
        a0_ecol,
        a1_ecol,
        bin_eq,
        elem_map,
    }: SiftRsTwoPairRollupAggOkArgs<'_>,
) -> bool {
    pair_rollup_agg_ok(PairRollupAggOkArgs {
        a0_src,
        a1_src,
        a0_has_bin,
        a1_has_bin,
        a0_ecol,
        a1_ecol,
        bin_eq,
        elem_map,
    })
}
