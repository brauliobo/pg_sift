//! Unit tests for `sift_agg_two::{plan_cost, exec_plan}`.

use sift_abi::agg::{
    SAGG_ARG_MAX, SAGG_C_BOOL, SAGG_C_F64, SAGG_C_I32, SAGG_C_I64, SAGG_COUNT_DISTINCT,
    SAGG_COUNT_STAR, SAGG_SUM,
};
use sift_abi::pg::{BOOLOID, INT4OID, INT8OID, NUMERICOID, TEXTOID};
use sift_agg_two::exec_plan::{
    ARM_RUN_DISJOINT, ARM_RUN_OVERLAP, ARM_RUN_PAIR, ARM_RUN_SKIP, ArmsScanMetaCompatArgs,
    DisjointCell, FindPerGranPairArgs, PairRollupAggOkArgs, PairRollupMetaOkArgs,
    PreaggArmStateOkArgs, STWO_AGG_BIN_COUNT, STWO_AGG_FACT_COUNT, STWO_KEY_CONST, STWO_KEY_ELEM,
    SelectPreaggArmModeArgs, arms_scan_meta_compat, build_preagg_arm_order, compute_dim_offsets,
    find_per_gran_pair, key_in_all_sets, need_combined_dim_slot, pair_rollup_agg_ok,
    pair_rollup_meta_ok, preagg_arm_state_ok, preagg_dims_supported, select_preagg_arm_mode,
    solve_disjoint_arms, stream_fallback_eligible, two_arm_stored_cells,
};
use sift_agg_two::plan_cost::{
    AGG_ACT_GEN, AGG_ACT_NATIVE, AGG_ACT_NATIVE_FUSE_DIST, AGG_ACT_REJECT, ARM_CELL_AGGREF,
    ARM_CELL_GROUPED, ARM_CELL_MISSING, ARM_CELL_NULL_CONST, ARM_CELL_ROW_ID, ARM_READ_STORED,
    ARM_SHAPE_NOT_AGG, ARM_SHAPE_OFFSET_FENCE, ARM_SHAPE_OK, ARM_SHAPE_UNORDERED_LIMIT,
    CELL_READ_EXPR, CELL_READ_INNER, CELL_READ_KEY, CELL_READ_ROW, CheckArmQueryShapeArgs,
    CombineArmAndDimCostsArgs, DIM_KIND_ANTI, DIM_KIND_INNER, DIM_KIND_LEFT, DIM_KIND_SEMI,
    DIM_KIND_SPINE_LEFT, FinalizeTwoPathCostArgs, IsNumericGenAggArgs, JOIN_TAG_ANTI,
    JOIN_TAG_INNER, JOIN_TAG_LEFT, JOIN_TAG_RIGHT, JOIN_TAG_RIGHT_ANTI, JOIN_TAG_RIGHT_SEMI,
    JOIN_TAG_SEMI, SORT_CLEAR, SORT_KEEP_GROUP, SORT_USE_QUERY, TwoArmCostEntry, TwoDimCostEntry,
    TwoFoldCostInput, accumulate_two_arm_costs, build_grouping_set_mask, check_arm_query_shape,
    classify_join_dim_kind, classify_two_agg_arg, combine_arm_and_dim_costs, compute_fold_cost,
    dist_fuse_class_ok, finalize_two_path_cost, format_agg_label, is_numeric_gen_agg,
    join_dims_within_budget, plan_sort_decision, reduce_cell_read, resolve_vars_side,
    two_agg_kind_shape_ok, vars_in_step_rels,
};

#[test]
fn arm_query_shape_and_agg_classification() {
    assert_eq!(
        check_arm_query_shape(CheckArmQueryShapeArgs {
            has_group_clause: true,
            has_aggs: false,
            has_grouping_sets: false,
            has_distinct: false,
            has_window_funcs: false,
            has_target_srfs: false,
            has_set_ops: false,
            has_limit_count: false,
            has_offset_zero_fence: false,
            has_sort_clause: false
        }),
        ARM_SHAPE_OK
    );
    assert_eq!(
        check_arm_query_shape(CheckArmQueryShapeArgs {
            has_group_clause: false,
            has_aggs: false,
            has_grouping_sets: false,
            has_distinct: false,
            has_window_funcs: false,
            has_target_srfs: false,
            has_set_ops: false,
            has_limit_count: false,
            has_offset_zero_fence: false,
            has_sort_clause: false
        }),
        ARM_SHAPE_NOT_AGG
    );
    assert_eq!(
        check_arm_query_shape(CheckArmQueryShapeArgs {
            has_group_clause: true,
            has_aggs: true,
            has_grouping_sets: false,
            has_distinct: false,
            has_window_funcs: false,
            has_target_srfs: false,
            has_set_ops: false,
            has_limit_count: false,
            has_offset_zero_fence: true,
            has_sort_clause: false
        }),
        ARM_SHAPE_OFFSET_FENCE
    );
    assert_eq!(
        check_arm_query_shape(CheckArmQueryShapeArgs {
            has_group_clause: true,
            has_aggs: true,
            has_grouping_sets: false,
            has_distinct: false,
            has_window_funcs: false,
            has_target_srfs: false,
            has_set_ops: false,
            has_limit_count: true,
            has_offset_zero_fence: false,
            has_sort_clause: false
        }),
        ARM_SHAPE_UNORDERED_LIMIT
    );
    assert_eq!(
        check_arm_query_shape(CheckArmQueryShapeArgs {
            has_group_clause: true,
            has_aggs: true,
            has_grouping_sets: false,
            has_distinct: false,
            has_window_funcs: false,
            has_target_srfs: false,
            has_set_ops: false,
            has_limit_count: true,
            has_offset_zero_fence: false,
            has_sort_clause: true
        }),
        ARM_SHAPE_OK
    );

    assert_eq!(build_grouping_set_mask(&[0, 2, 5]), Some(0b100101));
    assert_eq!(build_grouping_set_mask(&[0, -1]), None);
    assert_eq!(build_grouping_set_mask(&[32]), None);

    assert!(is_numeric_gen_agg(IsNumericGenAggArgs {
        in_pg_catalog: true,
        name: b"stddev",
        has_order: false,
        is_normal_kind: true,
        is_variadic: false,
        nargs: 1,
        arg_is_row: false,
        has_distinct: false
    }));
    assert!(is_numeric_gen_agg(IsNumericGenAggArgs {
        in_pg_catalog: true,
        name: b"min",
        has_order: false,
        is_normal_kind: true,
        is_variadic: false,
        nargs: 1,
        arg_is_row: false,
        has_distinct: true
    }));
    assert!(!is_numeric_gen_agg(IsNumericGenAggArgs {
        in_pg_catalog: true,
        name: b"min",
        has_order: false,
        is_normal_kind: true,
        is_variadic: false,
        nargs: 1,
        arg_is_row: false,
        has_distinct: false
    }));
    assert!(!is_numeric_gen_agg(IsNumericGenAggArgs {
        in_pg_catalog: false,
        name: b"stddev",
        has_order: false,
        is_normal_kind: true,
        is_variadic: false,
        nargs: 1,
        arg_is_row: false,
        has_distinct: false
    }));

    assert!(two_agg_kind_shape_ok(SAGG_COUNT_STAR, 0, false));
    assert!(!two_agg_kind_shape_ok(SAGG_ARG_MAX, 1, false));
    assert!(!two_agg_kind_shape_ok(SAGG_SUM, 1, true));

    assert_eq!(
        classify_two_agg_arg(true, SAGG_SUM, NUMERICOID, true, true, false),
        AGG_ACT_GEN
    );
    assert_eq!(
        classify_two_agg_arg(true, SAGG_SUM, TEXTOID, true, true, false),
        AGG_ACT_REJECT
    );
    assert_eq!(
        classify_two_agg_arg(false, SAGG_SUM, NUMERICOID, true, true, false),
        AGG_ACT_GEN
    );
    assert_eq!(
        classify_two_agg_arg(false, SAGG_COUNT_DISTINCT, NUMERICOID, true, true, false),
        AGG_ACT_NATIVE_FUSE_DIST
    );
    assert_eq!(
        classify_two_agg_arg(false, SAGG_SUM, INT4OID, true, true, true),
        AGG_ACT_NATIVE
    );
}

#[test]
fn disjoint_solver_pair_finder_and_exec_plan() {
    // 3 arms, 1 key: arm 0 = "alpha", arm 1 = "beta", arm 2 = NULL
    let cells = [
        DisjointCell::TextConst(b"alpha"),
        DisjointCell::TextConst(b"beta"),
        DisjointCell::NullConst,
    ];
    let types = [TEXTOID, TEXTOID, TEXTOID];
    let mut out = [false; 3];
    solve_disjoint_arms(3, 1, true, &cells, &types, &[true], &mut out);
    assert_eq!(out, [true, true, true]);

    // When allow_null_disjoint is false (spine-left NULL collision), arm 2 (NULL) is not disjoint
    // from arms 0 and 1, while arms 0 and 1 remain disjoint from 2 and from each other.
    solve_disjoint_arms(3, 1, false, &cells, &types, &[true], &mut out);
    assert_eq!(out, [true, true, false]);

    // Non-deterministic collation disables text const separation.
    solve_disjoint_arms(3, 1, true, &cells, &types, &[false], &mut out);
    assert_eq!(out, [false, false, true]);

    // Integer + Bool separation
    let ib_cells = [
        DisjointCell::IntConst(1),
        DisjointCell::BoolConst(true),
        DisjointCell::IntConst(2),
        DisjointCell::BoolConst(true),
    ];
    let ib_types = [INT8OID, BOOLOID, INT8OID, BOOLOID];
    let mut ib_out = [false; 2];
    solve_disjoint_arms(
        2,
        2,
        true,
        &ib_cells,
        &ib_types,
        &[false, false],
        &mut ib_out,
    );
    assert_eq!(ib_out, [true, true]);

    // find_per_gran_pair
    let pair = find_per_gran_pair(FindPerGranPairArgs {
        x0: 0,
        x1: 1,
        common_mask: 0b11,
        k0_kinds: &[STWO_KEY_CONST, STWO_KEY_ELEM],
        k0_idx: &[0, 4],
        k0_null: &[false, false],
        k1_kinds: &[STWO_KEY_CONST, STWO_KEY_CONST],
        k1_idx: &[0, 1],
        k1_null: &[false, true],
    });
    assert_eq!(pair, Some((0, 1, 4)));

    let (sc, fc) = two_arm_stored_cells(10_000.0, 0.8, 1000.0);
    assert!((sc - 8.0).abs() < 1e-9);
    assert!((fc - 2008.0).abs() < 1e-9);

    assert!(need_combined_dim_slot(2, DIM_KIND_INNER));
    assert!(!need_combined_dim_slot(1, DIM_KIND_INNER));
    assert!(need_combined_dim_slot(1, DIM_KIND_LEFT));

    let mut offs = [0i32; 3];
    assert_eq!(compute_dim_offsets(&[3, 5, 2], &mut offs), 10);
    assert_eq!(offs, [0, 3, 8]);

    assert!(preagg_dims_supported(0, 0, true, true));
    assert!(preagg_dims_supported(1, DIM_KIND_SPINE_LEFT, false, false));
    assert!(!preagg_dims_supported(1, DIM_KIND_LEFT, false, false));
    assert!(stream_fallback_eligible(1, DIM_KIND_INNER, false));
    assert!(!stream_fallback_eligible(1, DIM_KIND_LEFT, false));

    assert!(preagg_arm_state_ok(PreaggArmStateOkArgs {
        id_attno: 1,
        ran: false,
        arm_started: false,
        has_fallback: false,
        has_spec: true,
        has_ext: true,
        ext_unnest: true,
        par_strategy: 0,
        has_text_index: false,
        spec_rows: false,
        spec_topk: 0,
        nsources: 1
    }));
    assert!(!preagg_arm_state_ok(PreaggArmStateOkArgs {
        id_attno: -1,
        ran: false,
        arm_started: false,
        has_fallback: false,
        has_spec: true,
        has_ext: true,
        ext_unnest: true,
        par_strategy: 0,
        has_text_index: false,
        spec_rows: false,
        spec_topk: 0,
        nsources: 1
    }));

    let mut ord = [0i32; 4];
    assert_eq!(build_preagg_arm_order(4, true, 2, 0, &mut ord), 4);
    assert_eq!(ord, [2, 0, 1, 3]);

    let d_pair = select_preagg_arm_mode(SelectPreaggArmModeArgs {
        multi: true,
        is_disjoint: false,
        has_pair: true,
        pair_a0: 2,
        pair_a1: 0,
        arm_idx: 2,
        has_fold: false,
        has_hash: false,
        run_preagg: true,
    });
    assert_eq!(d_pair.mode, ARM_RUN_PAIR);
    assert!(d_pair.bail_no_cube);
    let d_ov = select_preagg_arm_mode(SelectPreaggArmModeArgs {
        multi: true,
        is_disjoint: false,
        has_pair: false,
        pair_a0: -1,
        pair_a1: -1,
        arm_idx: 1,
        has_fold: false,
        has_hash: false,
        run_preagg: true,
    });
    assert_eq!(d_ov.mode, ARM_RUN_OVERLAP);
    assert!(d_ov.allow_bail);
    let d_disj = select_preagg_arm_mode(SelectPreaggArmModeArgs {
        multi: false,
        is_disjoint: true,
        has_pair: false,
        pair_a0: -1,
        pair_a1: -1,
        arm_idx: 0,
        has_fold: false,
        has_hash: false,
        run_preagg: true,
    });
    assert_eq!(d_disj.mode, ARM_RUN_DISJOINT);
    assert!(d_disj.allow_bail);
    let d_skip = select_preagg_arm_mode(SelectPreaggArmModeArgs {
        multi: true,
        is_disjoint: true,
        has_pair: false,
        pair_a0: -1,
        pair_a1: -1,
        arm_idx: 0,
        has_fold: false,
        has_hash: false,
        run_preagg: false,
    });
    assert_eq!(d_skip.mode, ARM_RUN_SKIP);

    assert!(key_in_all_sets(1, &[0b111, 0b010]));
    assert!(!key_in_all_sets(0, &[0b111, 0b010]));

    assert!(pair_rollup_meta_ok(PairRollupMetaOkArgs {
        sub_ecol: 2,
        p0_mapped_raw_leaf: -1,
        p1_mapped_raw_leaf: -1,
        p0_dead_left_dim: -1,
        p1_dead_left_dim: -1,
        p0_mapping_entity_dim: -1,
        p1_mapping_entity_dim: -1,
        p0_lookup_dims: 0,
        p1_lookup_dims: 0,
        p0_lookup_group_pay: &[0; 4],
        p1_lookup_group_pay: &[0; 4],
        p0_elem_filter_union: 0b0011,
        p0_n_spine_keys: 1,
        p1_n_spine_keys: 1,
        p0_has_month: false,
        p1_has_month: false,
        p0_month_shifted: false,
        p1_month_shifted: false,
        p0_month_unit: 0,
        p1_month_unit: 0,
        p0_month_date_rcol: -1,
        p1_month_date_rcol: -1,
        p0_month_iv_pay: -1,
        p1_month_iv_pay: -1
    }));
    assert!(!pair_rollup_meta_ok(PairRollupMetaOkArgs {
        sub_ecol: 1,
        p0_mapped_raw_leaf: -1,
        p1_mapped_raw_leaf: -1,
        p0_dead_left_dim: -1,
        p1_dead_left_dim: -1,
        p0_mapping_entity_dim: -1,
        p1_mapping_entity_dim: -1,
        p0_lookup_dims: 0,
        p1_lookup_dims: 0,
        p0_lookup_group_pay: &[0; 4],
        p1_lookup_group_pay: &[0; 4],
        p0_elem_filter_union: 0b0011,
        p0_n_spine_keys: 1,
        p1_n_spine_keys: 1,
        p0_has_month: false,
        p1_has_month: false,
        p0_month_shifted: false,
        p1_month_shifted: false,
        p0_month_unit: 0,
        p1_month_unit: 0,
        p0_month_date_rcol: -1,
        p1_month_date_rcol: -1,
        p0_month_iv_pay: -1,
        p1_month_iv_pay: -1
    }));
    assert!(pair_rollup_agg_ok(PairRollupAggOkArgs {
        a0_src: STWO_AGG_FACT_COUNT,
        a1_src: STWO_AGG_FACT_COUNT,
        a0_has_bin: false,
        a1_has_bin: false,
        a0_ecol: 0,
        a1_ecol: 0,
        bin_eq: false,
        elem_map: &[0, 1]
    }));
    assert!(pair_rollup_agg_ok(PairRollupAggOkArgs {
        a0_src: STWO_AGG_BIN_COUNT,
        a1_src: STWO_AGG_BIN_COUNT,
        a0_has_bin: true,
        a1_has_bin: true,
        a0_ecol: 0,
        a1_ecol: 2,
        bin_eq: true,
        elem_map: &[2, 1]
    }));
    assert!(!pair_rollup_agg_ok(PairRollupAggOkArgs {
        a0_src: STWO_AGG_BIN_COUNT,
        a1_src: STWO_AGG_BIN_COUNT,
        a0_has_bin: true,
        a1_has_bin: true,
        a0_ecol: 0,
        a1_ecol: 1,
        bin_eq: true,
        elem_map: &[2, 1]
    }));

    assert!(arms_scan_meta_compat(ArmsScanMetaCompatArgs {
        a_nsources: 1,
        b_nsources: 1,
        a_has_star: false,
        b_has_star: false,
        a_has_marker: false,
        b_has_marker: false,
        a_has_route: false,
        b_has_route: false,
        a_route_keys_null: true,
        b_route_keys_null: true,
        routes_same: true,
        a_route_has_next: false,
        b_route_has_next: false,
        a_route_summary_oid: 0,
        b_route_summary_oid: 0,
        a_route_ord: 0,
        b_route_ord: 0,
        a_route_once: false,
        b_route_once: false,
        has_multi_fn: true,
        a_has_router: false,
        b_has_router: false,
        a_has_ext: true,
        b_has_ext: true,
        a_index_oid: 100,
        b_index_oid: 100,
        a_heap_oid: 200,
        b_heap_oid: 200,
        a_group_leaf: 3,
        b_group_leaf: 3,
        a_elem_fn: 1,
        b_elem_fn: 1
    }));
}
