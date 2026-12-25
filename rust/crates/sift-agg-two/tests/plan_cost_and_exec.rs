//! Unit tests for `sift_agg_two::{plan_cost, exec_plan}`.

use sift_abi::agg::{
    SAGG_ARG_MAX, SAGG_C_BOOL, SAGG_C_F64, SAGG_C_I32, SAGG_C_I64, SAGG_COUNT_DISTINCT,
    SAGG_COUNT_STAR, SAGG_SUM,
};
use sift_abi::pg::{BOOLOID, INT4OID, INT8OID, NUMERICOID, TEXTOID};
use sift_agg_two::exec_plan::{
    ARM_RUN_DISJOINT, ARM_RUN_OVERLAP, ARM_RUN_PAIR, ARM_RUN_SKIP, DisjointCell,
    STWO_AGG_BIN_COUNT, STWO_AGG_FACT_COUNT, STWO_KEY_CONST, STWO_KEY_ELEM, arms_scan_meta_compat,
    build_preagg_arm_order, compute_dim_offsets, find_per_gran_pair, key_in_all_sets,
    need_combined_dim_slot, pair_rollup_agg_ok, pair_rollup_meta_ok, preagg_arm_state_ok,
    preagg_dims_supported, select_preagg_arm_mode, solve_disjoint_arms, stream_fallback_eligible,
    two_arm_stored_cells,
};
use sift_agg_two::plan_cost::{
    AGG_ACT_GEN, AGG_ACT_NATIVE, AGG_ACT_NATIVE_FUSE_DIST, AGG_ACT_REJECT, ARM_CELL_AGGREF,
    ARM_CELL_GROUPED, ARM_CELL_MISSING, ARM_CELL_NULL_CONST, ARM_CELL_OTHER, ARM_CELL_ROW_ID,
    ARM_READ_RAW, ARM_READ_STORED, ARM_SHAPE_NOT_AGG, ARM_SHAPE_OFFSET_FENCE, ARM_SHAPE_OK,
    ARM_SHAPE_UNORDERED_LIMIT, CELL_READ_EXPR, CELL_READ_INNER, CELL_READ_KEY, CELL_READ_ROW,
    DIM_KIND_ANTI, DIM_KIND_INNER, DIM_KIND_LEFT, DIM_KIND_SEMI, DIM_KIND_SPINE_LEFT,
    JOIN_TAG_ANTI, JOIN_TAG_INNER, JOIN_TAG_LEFT, JOIN_TAG_RIGHT, JOIN_TAG_RIGHT_ANTI,
    JOIN_TAG_RIGHT_SEMI, JOIN_TAG_SEMI, SORT_CLEAR, SORT_KEEP_GROUP, SORT_USE_QUERY,
    TwoArmCostEntry, TwoDimCostEntry, TwoFoldCostInput, accumulate_two_arm_costs,
    build_grouping_set_mask, check_arm_query_shape, classify_join_dim_kind, classify_two_agg_arg,
    combine_arm_and_dim_costs, compute_fold_cost, dist_fuse_class_ok, finalize_two_path_cost,
    format_agg_label, is_numeric_gen_agg, join_dims_within_budget, plan_sort_decision,
    reduce_cell_read, remap_dim_var, resolve_vars_side, two_agg_kind_shape_ok, vars_in_step_rels,
};

#[test]
fn arm_query_shape_and_agg_classification() {
    assert_eq!(
        check_arm_query_shape(
            true, false, false, false, false, false, false, false, false, false
        ),
        ARM_SHAPE_OK
    );
    assert_eq!(
        check_arm_query_shape(
            false, false, false, false, false, false, false, false, false, false
        ),
        ARM_SHAPE_NOT_AGG
    );
    assert_eq!(
        check_arm_query_shape(
            true, true, false, false, false, false, false, false, true, false
        ),
        ARM_SHAPE_OFFSET_FENCE
    );
    assert_eq!(
        check_arm_query_shape(
            true, true, false, false, false, false, false, true, false, false
        ),
        ARM_SHAPE_UNORDERED_LIMIT
    );
    assert_eq!(
        check_arm_query_shape(
            true, true, false, false, false, false, false, true, false, true
        ),
        ARM_SHAPE_OK
    );

    assert_eq!(build_grouping_set_mask(&[0, 2, 5]), Some(0b100101));
    assert_eq!(build_grouping_set_mask(&[0, -1]), None);
    assert_eq!(build_grouping_set_mask(&[32]), None);

    assert!(is_numeric_gen_agg(
        true, b"stddev", false, true, false, 1, false, false
    ));
    assert!(is_numeric_gen_agg(
        true, b"min", false, true, false, 1, false, true
    ));
    assert!(!is_numeric_gen_agg(
        true, b"min", false, true, false, 1, false, false
    ));
    assert!(!is_numeric_gen_agg(
        false, b"stddev", false, true, false, 1, false, false
    ));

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
fn path_cost_accumulation_and_finalization() {
    let arms = [
        TwoArmCostEntry {
            read: ARM_READ_STORED,
            path_rows: 100.0,
            rel_rows: 100.0,
            arm_cost: 50.0,
            arm_fold: 10.0,
            raw_arm_cost: 200.0,
            raw_arm_fold: 100.0,
            sum_oid: 777,
            sum_read: 15.0,
        },
        TwoArmCostEntry {
            read: ARM_READ_STORED,
            path_rows: 150.0,
            rel_rows: 150.0,
            arm_cost: 60.0,
            arm_fold: 12.0,
            raw_arm_cost: 250.0,
            raw_arm_fold: 150.0,
            sum_oid: 777,
            sum_read: 15.0,
        },
        TwoArmCostEntry {
            read: ARM_READ_RAW,
            path_rows: 50.0,
            rel_rows: 50.0,
            arm_cost: 40.0,
            arm_fold: 50.0,
            raw_arm_cost: 40.0,
            raw_arm_fold: 50.0,
            sum_oid: 0,
            sum_read: 0.0,
        },
    ];
    let sum = accumulate_two_arm_costs(&arms);
    assert!((sum.cells - 300.0).abs() < 1e-9);
    assert!((sum.dup_summary_read - 15.0).abs() < 1e-9);
    assert!((sum.startup - 150.0).abs() < 1e-9);
    assert!((sum.richest - 60.0).abs() < 1e-9);

    let dims = [TwoDimCostEntry {
        total_cost: 10.0,
        rows: 20.0,
        npairs: 1,
        _pad: 0,
    }];
    let (st_before, cells, fold_cells) =
        combine_arm_and_dim_costs(&sum, true, false, 5.0, 2.0, &dims, 600.0, 0.01, 0.0025);
    // (150 - 15 - 5) + 2 + 10 + (20 + 72) * 0.0025 = 142.23
    assert!((st_before - 142.23).abs() < 1e-9);
    assert!((cells - 600.0).abs() < 1e-9);
    assert!((fold_cells - 144.0).abs() < 1e-9);

    let fc = compute_fold_cost(&TwoFoldCostInput {
        join_startup: 1.0,
        join_per_tuple: 0.01,
        test_startup: 0.5,
        test_per_tuple: 0.02,
        has_having: true,
        having_sel: 0.5,
        cells: 100.0,
        groups: 20.0,
        spill_cost: 3.0,
    });
    // groups = min(20 / 0.5, 100) = 40; 1 + 0.5 + 100*0.01 + 40*0.02 + 3 = 6.3
    assert!((fc - 6.3).abs() < 1e-9);

    let fin = finalize_two_path_cost(
        st_before, cells, fold_cells, fc, 2, 3, true, 16.0, 0.0025, 0.01,
    );
    assert_eq!(fin.groups_est, 16);
    assert!(fin.total > fin.startup);
}

#[test]
fn labels_sort_and_spine_classification() {
    assert_eq!(
        reduce_cell_read(&[ARM_CELL_NULL_CONST, ARM_CELL_ROW_ID]),
        CELL_READ_ROW
    );
    assert_eq!(reduce_cell_read(&[ARM_CELL_NULL_CONST]), CELL_READ_KEY);
    assert_eq!(
        reduce_cell_read(&[ARM_CELL_ROW_ID, ARM_CELL_GROUPED]),
        CELL_READ_KEY
    );
    assert_eq!(
        reduce_cell_read(&[ARM_CELL_GROUPED, ARM_CELL_AGGREF]),
        CELL_READ_INNER
    );
    assert_eq!(
        reduce_cell_read(&[ARM_CELL_MISSING, ARM_CELL_AGGREF]),
        CELL_READ_EXPR
    );
    assert_eq!(reduce_cell_read(&[ARM_CELL_OTHER]), CELL_READ_EXPR);

    assert_eq!(
        format_agg_label(false, false, false, CELL_READ_ROW, false, None),
        "grouping()"
    );
    assert_eq!(
        format_agg_label(true, true, false, CELL_READ_ROW, false, Some("count")),
        "count(*)"
    );
    assert_eq!(
        format_agg_label(true, false, true, CELL_READ_ROW, false, Some("count")),
        "count(DISTINCT row)"
    );
    assert_eq!(
        format_agg_label(true, false, true, CELL_READ_KEY, false, Some("count")),
        "count(DISTINCT key)"
    );
    assert_eq!(
        format_agg_label(true, false, false, CELL_READ_INNER, true, Some("sum")),
        "sum(inner int8)"
    );

    assert_eq!(
        plan_sort_decision(false, true, true, 2, false, false),
        SORT_USE_QUERY
    );
    assert_eq!(
        plan_sort_decision(false, true, false, 2, false, false),
        SORT_CLEAR
    );
    assert_eq!(
        plan_sort_decision(false, true, false, 2, true, false),
        SORT_KEEP_GROUP
    );
    assert!(dist_fuse_class_ok(SAGG_C_I32));
    assert!(dist_fuse_class_ok(SAGG_C_I64));
    assert!(dist_fuse_class_ok(SAGG_C_BOOL));
    assert!(!dist_fuse_class_ok(SAGG_C_F64));

    assert_eq!(
        classify_join_dim_kind(JOIN_TAG_INNER, true, false, false, true),
        DIM_KIND_INNER
    );
    assert_eq!(
        classify_join_dim_kind(JOIN_TAG_INNER, true, false, true, true),
        DIM_KIND_SEMI
    );
    assert_eq!(
        classify_join_dim_kind(JOIN_TAG_LEFT, true, false, false, false),
        DIM_KIND_LEFT
    );
    assert_eq!(
        classify_join_dim_kind(JOIN_TAG_LEFT, false, true, false, true),
        DIM_KIND_SPINE_LEFT
    );
    assert_eq!(
        classify_join_dim_kind(JOIN_TAG_LEFT, false, true, false, false),
        -1
    );
    assert_eq!(
        classify_join_dim_kind(JOIN_TAG_RIGHT, true, false, false, true),
        DIM_KIND_SPINE_LEFT
    );
    assert_eq!(
        classify_join_dim_kind(JOIN_TAG_SEMI, true, false, false, false),
        DIM_KIND_SEMI
    );
    assert_eq!(
        classify_join_dim_kind(JOIN_TAG_RIGHT_SEMI, false, true, false, false),
        DIM_KIND_SEMI
    );
    assert_eq!(
        classify_join_dim_kind(JOIN_TAG_ANTI, true, false, false, false),
        DIM_KIND_ANTI
    );
    assert_eq!(
        classify_join_dim_kind(JOIN_TAG_RIGHT_ANTI, false, true, false, false),
        DIM_KIND_ANTI
    );

    assert_eq!(resolve_vars_side(&[]), 0);
    assert_eq!(resolve_vars_side(&[2, 2]), 2);
    assert_eq!(resolve_vars_side(&[0, 1]), -1);
    assert_eq!(resolve_vars_side(&[-2]), -1);
    assert!(vars_in_step_rels(&[0, 1, 2], 1));
    assert!(!vars_in_step_rels(&[0, 3], 1));
    assert!(join_dims_within_budget(
        &[100.0, 50.0],
        &[32, 16],
        &[4, 3],
        100_000.0
    ));
    assert!(!join_dims_within_budget(&[10_000.0], &[64], &[4], 1000.0));

    assert_eq!(
        remap_dim_var(1, 1, true, 10, 3, 65001, 65000),
        Some((65001, 3))
    );
    assert_eq!(
        remap_dim_var(0, 1, true, 10, 3, 65001, 65000),
        Some((65000, 13))
    );
    assert_eq!(remap_dim_var(2, 1, true, 10, 3, 65001, 65000), None);
    assert_eq!(
        remap_dim_var(1, -1, false, 10, 3, 65001, 65000),
        Some((65001, 13))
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
    let pair = find_per_gran_pair(
        0,
        1,
        0b11,
        &[STWO_KEY_CONST, STWO_KEY_ELEM],
        &[0, 4],
        &[false, false],
        &[STWO_KEY_CONST, STWO_KEY_CONST],
        &[0, 1],
        &[false, true],
    );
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

    assert!(preagg_arm_state_ok(
        1, false, false, false, true, true, true, 0, false, false, 0, 1
    ));
    assert!(!preagg_arm_state_ok(
        -1, false, false, false, true, true, true, 0, false, false, 0, 1
    ));

    let mut ord = [0i32; 4];
    assert_eq!(build_preagg_arm_order(4, true, 2, 0, &mut ord), 4);
    assert_eq!(ord, [2, 0, 1, 3]);

    let d_pair = select_preagg_arm_mode(true, false, true, 2, 0, 2, false, false, true);
    assert_eq!(d_pair.mode, ARM_RUN_PAIR);
    assert!(d_pair.bail_no_cube);
    let d_ov = select_preagg_arm_mode(true, false, false, -1, -1, 1, false, false, true);
    assert_eq!(d_ov.mode, ARM_RUN_OVERLAP);
    assert!(d_ov.allow_bail);
    let d_disj = select_preagg_arm_mode(false, true, false, -1, -1, 0, false, false, true);
    assert_eq!(d_disj.mode, ARM_RUN_DISJOINT);
    assert!(d_disj.allow_bail);
    let d_skip = select_preagg_arm_mode(true, true, false, -1, -1, 0, false, false, false);
    assert_eq!(d_skip.mode, ARM_RUN_SKIP);

    assert!(key_in_all_sets(1, &[0b111, 0b010]));
    assert!(!key_in_all_sets(0, &[0b111, 0b010]));

    assert!(pair_rollup_meta_ok(
        2, -1, -1, -1, -1, -1, -1, 0, 0, &[0; 4], &[0; 4], 0b0011, 1, 1, false, false, false,
        false, 0, 0, -1, -1, -1, -1
    ));
    assert!(!pair_rollup_meta_ok(
        1, -1, -1, -1, -1, -1, -1, 0, 0, &[0; 4], &[0; 4], 0b0011, 1, 1, false, false, false,
        false, 0, 0, -1, -1, -1, -1
    ));
    assert!(pair_rollup_agg_ok(
        STWO_AGG_FACT_COUNT,
        STWO_AGG_FACT_COUNT,
        false,
        false,
        0,
        0,
        false,
        &[0, 1]
    ));
    assert!(pair_rollup_agg_ok(
        STWO_AGG_BIN_COUNT,
        STWO_AGG_BIN_COUNT,
        true,
        true,
        0,
        2,
        true,
        &[2, 1]
    ));
    assert!(!pair_rollup_agg_ok(
        STWO_AGG_BIN_COUNT,
        STWO_AGG_BIN_COUNT,
        true,
        true,
        0,
        1,
        true,
        &[2, 1]
    ));

    assert!(arms_scan_meta_compat(
        1, 1, false, false, false, false, false, false, true, true, true, false, false, 0, 0, 0, 0,
        false, false, true, false, false, true, true, 100, 100, 200, 200, 3, 3, 1, 1
    ));
}
