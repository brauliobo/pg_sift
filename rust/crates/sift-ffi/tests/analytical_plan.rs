use core::cmp::Ordering;

use sift_cost::plan_cost::{
    RowsIndexWalkCostArgs, SIFT_ROWS_DERIVED, SIFT_ROWS_STAR, SIFT_ROWS_TEXT, SIFT_ROWS_TOTALS,
    part_prune_start_share, rows_index_walk_cost, rows_limit_skip_check, rows_served_asks,
    topk_limit_plus_offset, topk_path_force_skip,
};
use sift_plan_ir::scan_quals::{
    BT_EQUAL, BT_GREATER, BT_LESS, COL_STRAT_LIKE, COL_STRAT_NE, COL_STRAT_NOT_LIKE, OID_DATE,
    OID_NUMERIC, OID_TIMESTAMP, SAGG_C_F64, SAGG_C_TEXT, SIFT_BQ_PG, SIFT_BQ_PGX, SIFT_BQ_STEP,
    SIFT_BQ_TEXT, SIFT_BQ_VX, SIFT_LIKE_CONTAINS, bq_apply_bool_mask, bq_clause_stage,
    bq_input_pos, bq_plan_stage, bq_propagate_step_mask, qual_eval_null_test,
    qual_like_exact_check, qual_narrow_i64_to_i32, qual_private_strategy, qual_promote_op_ok,
    qual_promote_saop_ok, source_take_rows_mask,
};
use sift_planner::analytical_plan::{
    DimCteUse, PG_CATALOG_NAMESPACE, SIFT_ADAPTIVE_LARGE, SIFT_ADAPTIVE_NONE, SIFT_ADAPTIVE_SMALL,
    adaptive_branch_from_alias, dim_cte_keep_shared, dim_cte_use_merge, invert_int_key_type,
    is_pg_count_agg, lineage_exact_key_type, part_prune_outcome,
};
use sift_planner::fusion_safety::{
    OID_BOOL, OID_FLOAT8, OID_JSONB, OID_TEXT, SAGG_AVG, SAGG_E_EACH, SAGG_E_RECORDSET,
    SAGG_E_UNNEST, SAGG_STDDEV_POP, SAGG_SUM, SAGG_V_CAST, SAGG_V_TEXT, SIFT_FUSE_PATHS_DONE,
    SIFT_FUSE_PATHS_EXACT_OK, SIFT_FUSE_PATHS_F8_BOUNDED, SIFT_FUSE_PATHS_FAIL,
    fuse_agg_overflow_risk, fuse_col_cast_ok, fuse_const_params_fixed_point, fuse_elem_cast_check,
    fuse_pack_path_flags, fuse_probe_flags_safe, fuse_safe_pct_directarg, fuse_sort_op_safe,
    jsonb_col_raising_read,
};
use sift_planner::hybrid_scan::{
    HybridBetterColIndexArgs, HybridParChunkBudgetArgs, HybridRuntimeRouteDecideArgs,
    HybridStringVerdict, INVALID_BLOCK_NUMBER, OID_INT4, OID_INT8, OID_UUID, OID_VARCHAR,
    SAGG_P_RADIX_GROUPED, SAGG_P_RADIX_UNGROUPED_DIST, SAGG_P_TWO_STAGE, SIFT_COL_CMP_EQ,
    SIFT_COL_CMP_GE, SIFT_COL_CMP_GT, SIFT_COL_CMP_ICONTAINS, SIFT_COL_CMP_IEQ,
    SIFT_COL_CMP_IPREFIX, SIFT_COL_CMP_LE, SIFT_COL_CMP_LT, SIFT_HYB_ADAPTIVE,
    SIFT_HYB_BM25_TO_COL, SIFT_HYB_COL_TO_BM25, SIFT_LIKE_EQUAL, SIFT_LIKE_PREFIX,
    SIFT_OFFMASK_WORDS, hybrid_ascii_lower, hybrid_better_col_index, hybrid_btree_op,
    hybrid_classify_string_lit, hybrid_col_var_bytes, hybrid_filter_type,
    hybrid_fold_partition_masks, hybrid_key_set_scale, hybrid_match_page_next,
    hybrid_next_rows_cap, hybrid_par_choose_strategy, hybrid_par_chunk_budget,
    hybrid_par_morsel_blocks, hybrid_par_nworkers, hybrid_par_plan_units, hybrid_par_total_cost,
    hybrid_point_type, hybrid_row_cmp, hybrid_runtime_route_decide, hybrid_type_usable,
    hybrid_vals_proj_bytes,
};
use sift_planner::sort_layout::{
    BSORT_MAX_BUDGET, BSORT_MIN_BUDGET, PackedRow, PackedRow128, bsort_bytes_cmp_slices,
    bsort_bytes_prefix_k0, bsort_clamp_budget, bsort_log2_depth, bsort_merge_plan,
    bsort_should_prune_bound, bsort_slice_range, maxalign, maxalign_down, rank_bit_width_u32,
    rank_bit_width_u64, rank_encode_i32, rank_encode_i64, rank_encode_u64, rank_hash_bytes,
    rank_hash_u64, rank_lsd_radix_sort_64, rank_lsd_radix_sort_128, rank_mask_byval,
    rank_pack64_push, rank_pack128_push, rank_should_demote,
};

#[test]
fn bsort_math_and_radix_order() {
    assert_eq!(maxalign(0), 0);
    assert_eq!(maxalign(1), 8);
    assert_eq!(maxalign(9), 16);
    assert_eq!(maxalign_down(15), 8);
    assert_eq!(bsort_clamp_budget(1024), BSORT_MIN_BUDGET);
    assert_eq!(bsort_clamp_budget(u64::MAX), BSORT_MAX_BUDGET);
    assert_eq!(bsort_log2_depth(1), 2);
    assert_eq!(bsort_log2_depth(1024), 22);

    let a = b"abcdefgh_1";
    let b = b"abcdefgh_2";
    let ka = bsort_bytes_prefix_k0(a);
    let kb = bsort_bytes_prefix_k0(b);
    assert_eq!(ka, kb);
    assert_eq!(bsort_bytes_cmp_slices(a, ka, b, kb), -1);
    assert_eq!(bsort_bytes_cmp_slices(b, kb, a, ka), 1);
    assert_eq!(bsort_bytes_cmp_slices(a, ka, a, ka), 0);

    let plan = bsort_merge_plan(4 * 1024 * 1024, 128 * 1024, 128, 72);
    assert!(plan.fan >= 2 && plan.fan <= 256);
    assert!(plan.input_buffer >= 8 && plan.input_buffer <= 4096);
    assert_eq!(bsort_slice_range(100, 1, 4), (25, 50));
    assert!(bsort_should_prune_bound(100, 0, 200));
    assert!(!bsort_should_prune_bound(100, 1, 200));

    assert!(rank_encode_i32(i32::MIN, false) < rank_encode_i32(0, false));
    assert!(rank_encode_i32(0, false) < rank_encode_i32(i32::MAX, false));
    assert!(rank_encode_i32(i32::MAX, true) < rank_encode_i32(i32::MIN, true));
    assert!(rank_encode_i64(i64::MIN, false) < rank_encode_i64(i64::MAX, false));
    assert_eq!(rank_encode_u64(2, 0xFFFF_0005, false), 5);
    assert_eq!(rank_mask_byval(1, 0x1234), 0x34);
    assert_eq!(rank_bit_width_u32(0), 0);
    assert_eq!(rank_bit_width_u32(15), 4);
    assert_eq!(rank_bit_width_u64(1 << 40), 41);

    let mut k64 = 0u64;
    rank_pack64_push(&mut k64, 1, 1);
    rank_pack64_push(&mut k64, 4, 0b1010);
    assert_eq!(k64, 0b1_1010);

    let mut hi = 0u64;
    let mut lo = 0u64;
    rank_pack128_push(&mut hi, &mut lo, 64, 0xDEAD_BEEF);
    rank_pack128_push(&mut hi, &mut lo, 64, 0xCAFE_BABE);
    assert_eq!((hi, lo), (0xDEAD_BEEF, 0xCAFE_BABE));
    assert!(rank_should_demote(-1, 51, 100));
    assert!(!rank_should_demote(-1, 50, 100));
    assert_ne!(rank_hash_u64(42), rank_hash_u64(43));
    assert_eq!(rank_hash_bytes(b"hello"), rank_hash_bytes(b"hello"));

    // LSD 64-bit radix sort stability and ordering across > 64 rows.
    let mut rows64: Vec<PackedRow> = (0..300u32)
        .map(|r| PackedRow {
            key: u64::from((300 - r) % 37),
            row: r,
        })
        .collect();
    rank_lsd_radix_sort_64(&mut rows64);
    for w in rows64.windows(2) {
        assert!((w[0].key, w[0].row) <= (w[1].key, w[1].row));
    }

    // LSD 128-bit radix sort stability and ordering across > 64 rows.
    let mut rows128: Vec<PackedRow128> = (0..200u32)
        .map(|r| PackedRow128 {
            hi: u64::from((200 - r) % 11),
            lo: u64::from((r * 7) % 19),
            row: r,
        })
        .collect();
    rank_lsd_radix_sort_128(&mut rows128);
    for w in rows128.windows(2) {
        assert!((w[0].hi, w[0].lo, w[0].row) <= (w[1].hi, w[1].lo, w[1].row));
    }
}

#[test]
fn hybrid_core_decisions_and_masks() {
    assert!(hybrid_type_usable(OID_INT4));
    assert!(hybrid_type_usable(OID_UUID));
    assert!(!hybrid_type_usable(OID_NUMERIC));
    assert!(hybrid_filter_type(OID_NUMERIC));
    assert!(hybrid_point_type(OID_NUMERIC));
    assert!(!hybrid_point_type(OID_UUID));

    assert_eq!(hybrid_btree_op(1), SIFT_COL_CMP_LT);
    assert_eq!(hybrid_btree_op(2), SIFT_COL_CMP_LE);
    assert_eq!(hybrid_btree_op(3), SIFT_COL_CMP_EQ);
    assert_eq!(hybrid_btree_op(4), SIFT_COL_CMP_GE);
    assert_eq!(hybrid_btree_op(5), SIFT_COL_CMP_GT);

    let mut buf = [0u8; 5];
    hybrid_ascii_lower(b"HeLLo", &mut buf);
    assert_eq!(&buf, b"hello");
    assert_eq!(
        hybrid_classify_string_lit(false, true, SIFT_LIKE_PREFIX, b"abc"),
        HybridStringVerdict::Pred {
            col_op: SIFT_COL_CMP_IPREFIX,
            nvals: 2,
        }
    );
    assert_eq!(
        hybrid_classify_string_lit(true, false, SIFT_LIKE_EQUAL, b"abc"),
        HybridStringVerdict::Pred {
            col_op: SIFT_COL_CMP_IEQ,
            nvals: 2,
        }
    );
    assert_eq!(
        hybrid_classify_string_lit(true, false, SIFT_LIKE_EQUAL, b"Abc"),
        HybridStringVerdict::Unsat
    );
    assert_eq!(
        hybrid_classify_string_lit(false, true, SIFT_LIKE_CONTAINS, b"abc"),
        HybridStringVerdict::Pred {
            col_op: SIFT_COL_CMP_ICONTAINS,
            nvals: 1,
        }
    );
    assert_eq!(
        hybrid_classify_string_lit(false, true, SIFT_LIKE_PREFIX, &[0xC3, 0xA9]),
        HybridStringVerdict::ToHeap
    );

    assert_eq!(hybrid_col_var_bytes(OID_VARCHAR, 10), 32);
    assert_eq!(hybrid_next_rows_cap(0, 65536, 32), 64);
    assert!(hybrid_vals_proj_bytes(1000, 0, 64, 4, 8, 8192) > 1000);
    assert_eq!(hybrid_row_cmp(2.0, 10, 1.0, 5), Ordering::Less);
    assert_eq!(hybrid_row_cmp(1.0, 5, 1.0, 10), Ordering::Less);

    let mut om = [0u64; SIFT_OFFMASK_WORDS];
    om[0] = (1u64 << 0) | (1u64 << 3);
    om[2] = 1u64 << 1;
    let mut word = 0i32;
    assert_eq!(
        hybrid_match_page_next(&mut om, 7, &mut word),
        Some((7u64 << 16) | 1)
    );
    assert_eq!(
        hybrid_match_page_next(&mut om, 7, &mut word),
        Some((7u64 << 16) | 4)
    );
    assert_eq!(
        hybrid_match_page_next(&mut om, 7, &mut word),
        Some((7u64 << 16) | 130)
    );
    assert_eq!(hybrid_match_page_next(&mut om, 7, &mut word), None);

    let mut lo = [0u64; 2];
    let mut mo = [0u64; 2];
    hybrid_fold_partition_masks(&[0b1101, 0b10], Some(&[0b0100, 0]), false, &mut lo, &mut mo);
    assert_eq!(lo, [0b1001, 0b10]);
    assert_eq!(mo, [0b0100, 0]);

    let (step, units) = hybrid_par_plan_units(1000, 4, 256);
    assert!(step >= 1 && units >= 1);
    assert_eq!(
        hybrid_par_morsel_blocks(units - 1, 1, units, step).1,
        INVALID_BLOCK_NUMBER
    );
    assert!(
        hybrid_par_chunk_budget(HybridParChunkBudgetArgs {
            groups_est: 100.0,
            naggs: 2,
            rec_hdr_sz: 16,
            acc_sz: 24,
            nparticipants: 4,
            radix_nparts: 8,
            radix_chunk_sz: 4096,
            hash_limit: 1_000_000,
            pool_max: 500_000
        }) > 0.0
    );
    assert_eq!(
        hybrid_par_choose_strategy(1, 0, 0, 1.0, 100),
        SAGG_P_RADIX_UNGROUPED_DIST
    );
    assert_eq!(
        hybrid_par_choose_strategy(0, 1, 0, 50.0, 100),
        SAGG_P_TWO_STAGE
    );
    assert_eq!(
        hybrid_par_choose_strategy(0, 1, 0, 500.0, 100),
        SAGG_P_RADIX_GROUPED
    );
    assert_eq!(hybrid_par_nworkers(true, 4, 1.0), 4);
    assert!(hybrid_par_total_cost(1000.0, 4000.0, 2.0, 0.01, 0.1, 10.0) > 3000.0);
    assert_eq!(hybrid_key_set_scale(1000.0, 5, 100, 10.0), 0.5);

    let r0 = hybrid_runtime_route_decide(HybridRuntimeRouteDecideArgs {
        has_plan: true,
        plan_docs: 0.0,
        is_table: false,
        has_store_quals: true,
        surv_granules: 10.0,
        adaptive: true,
        cur_dir: SIFT_HYB_ADAPTIVE,
        picked_dir: SIFT_HYB_COL_TO_BM25,
    });
    assert!(!r0.proceed && r0.empty && r0.new_dir == SIFT_HYB_BM25_TO_COL);
    let r1 = hybrid_runtime_route_decide(HybridRuntimeRouteDecideArgs {
        has_plan: true,
        plan_docs: 50.0,
        is_table: false,
        has_store_quals: false,
        surv_granules: 10.0,
        adaptive: false,
        cur_dir: SIFT_HYB_COL_TO_BM25,
        picked_dir: SIFT_HYB_COL_TO_BM25,
    });
    assert!(r1.proceed && r1.new_dir == SIFT_HYB_BM25_TO_COL);
    assert!(hybrid_better_col_index(HybridBetterColIndexArgs {
        agg: true,
        covers: true,
        pushed: 1,
        held: 3,
        lead: true,
        ncols: 4,
        best_covers: false,
        best_pushed: 2,
        best_held: 2,
        best_lead: true,
        best_cols: 4
    }));
}

#[test]
fn qual_fuse_and_plan_core_rules() {
    assert_eq!(qual_private_strategy(BT_EQUAL), COL_STRAT_NE);
    assert_eq!(qual_private_strategy(COL_STRAT_LIKE), COL_STRAT_NOT_LIKE);
    assert_eq!(qual_private_strategy(BT_LESS), 0);
    assert!(qual_eval_null_test(true, true));
    assert!(!qual_eval_null_test(true, false));
    assert!(qual_like_exact_check(SIFT_LIKE_CONTAINS, 3));
    assert!(!qual_like_exact_check(SIFT_LIKE_CONTAINS, 2));
    assert!(qual_promote_op_ok(BT_EQUAL, OID_INT8, 2, false));
    assert!(!qual_promote_op_ok(BT_GREATER, OID_TEXT, SAGG_C_TEXT, true));
    assert!(!qual_promote_saop_ok(
        true,
        true,
        OID_DATE,
        OID_TIMESTAMP,
        1,
        BT_EQUAL,
        false
    ));
    assert!(!qual_promote_saop_ok(
        true, true, OID_FLOAT8, OID_FLOAT8, SAGG_C_F64, BT_EQUAL, false
    ));

    assert_eq!(
        bq_plan_stage(true, false, false, false, false),
        SIFT_BQ_TEXT
    );
    assert_eq!(bq_plan_stage(false, true, true, false, false), SIFT_BQ_PGX);
    assert_eq!(bq_plan_stage(false, false, false, true, true), SIFT_BQ_STEP);
    assert_eq!(bq_clause_stage(false, false, false, true), SIFT_BQ_VX);
    assert_eq!(bq_clause_stage(false, false, false, false), SIFT_BQ_PG);
    assert_eq!(bq_input_pos(false, 3, &[10, 20, 30], 20), 1);
    assert_eq!(bq_input_pos(true, 4, &[], 3), 2);

    let mut mask = [0b1011u64];
    let left = bq_apply_bool_mask(&mut mask, 4, &[false, true, false, false], &[1, 1, 0, 1]);
    assert_eq!((left, mask[0]), (2, 0b1001));

    let mut smask = [0b1111u64];
    let sleft = bq_propagate_step_mask(&mut smask, 4, &[0, 0, 2, 2], &[0b0100]);
    assert_eq!((sleft, smask[0]), (2, 0b1100));

    let mut dst = [0u64; 2];
    assert_eq!(source_take_rows_mask(66, None, &mut dst), 66);
    assert_eq!(dst, [u64::MAX, 0b11]);

    let mut i32_out = [0i32; 3];
    qual_narrow_i64_to_i32(&[10, -5, 99], &mut i32_out);
    assert_eq!(i32_out, [10, -5, 99]);

    assert!(fuse_safe_pct_directarg(0.5));
    assert!(!fuse_safe_pct_directarg(1.5));
    assert!(!fuse_safe_pct_directarg(f64::NAN));
    assert_eq!(
        fuse_col_cast_ok(false, 1, 4, false, true, OID_FLOAT8),
        (true, Some(3))
    );
    assert_eq!(
        fuse_col_cast_ok(true, 0, 1, false, false, OID_INT4),
        (false, None)
    );

    let ep = fuse_elem_cast_check(
        SAGG_E_RECORDSET,
        2,
        SAGG_V_TEXT,
        &[0, 0],
        &[3, 4],
        &[OID_TEXT, OID_FLOAT8],
    );
    assert!(ep.ok && !ep.needs_uncond && ep.exact_leaves == vec![2, 4] && ep.f8_leaves == vec![4]);
    let ep2 = fuse_elem_cast_check(
        SAGG_E_EACH,
        1,
        SAGG_V_CAST,
        &[0, 0],
        &[1, 5],
        &[OID_TEXT, OID_FLOAT8],
    );
    assert!(ep2.ok && ep2.f8_leaves == vec![5]);
    let ep3 = fuse_elem_cast_check(SAGG_E_UNNEST, -1, 0, &[], &[], &[]);
    assert!(ep3.ok);

    assert!(fuse_agg_overflow_risk(
        false,
        OID_NUMERIC,
        SAGG_SUM,
        SAGG_SUM
    ));
    assert!(fuse_agg_overflow_risk(
        false,
        OID_NUMERIC,
        SAGG_AVG,
        SAGG_STDDEV_POP
    ));
    let fl = fuse_pack_path_flags(true, true, true, false, false);
    assert_eq!(
        fl,
        SIFT_FUSE_PATHS_DONE | SIFT_FUSE_PATHS_F8_BOUNDED | SIFT_FUSE_PATHS_EXACT_OK
    );
    assert!(fuse_probe_flags_safe(fl));
    assert!(!fuse_probe_flags_safe(fl | SIFT_FUSE_PATHS_FAIL));
    assert!(fuse_sort_op_safe(97, 65, OID_INT4, false));
    assert!(!fuse_sort_op_safe(20000, 65, OID_INT4, false));

    assert!(fuse_const_params_fixed_point(
        &[2],
        &[&[], &[1]],
        &[&[1], &[2]]
    ));
    assert!(!fuse_const_params_fixed_point(
        &[3],
        &[&[], &[1]],
        &[&[1], &[2]]
    ));
    assert_eq!(
        jsonb_col_raising_read(0, 5, false, false, false, OID_FLOAT8, -1),
        4
    );
    assert_eq!(
        jsonb_col_raising_read(1, 5, false, false, false, OID_BOOL, 100),
        -1
    );
    assert_eq!(
        jsonb_col_raising_read(1, 5, false, false, true, OID_BOOL, 100),
        100
    );
    assert_eq!(
        jsonb_col_raising_read(1, 5, false, false, false, OID_JSONB, 100),
        -1
    );

    assert!((part_prune_start_share(true, 4, true, false, 1.0, 0.33) - 0.25).abs() < 1e-9);
    assert!(part_prune_start_share(true, 4, true, true, 2.0, 0.33) > 0.4);
    assert_eq!(topk_limit_plus_offset(10, 5, 100), 15);
    assert_eq!(topk_limit_plus_offset(i64::MAX, 1, i64::MAX), 0);
    assert!(topk_path_force_skip(true, 200.0, 100.0));
    assert_eq!(
        rows_served_asks(1, 1, true, true),
        SIFT_ROWS_TOTALS | SIFT_ROWS_DERIVED | SIFT_ROWS_STAR | SIFT_ROWS_TEXT
    );
    let (fed, sc, walks) = rows_index_walk_cost(RowsIndexWalkCostArgs {
        walked: 50.0,
        tuples: 1000.0,
        rel_rows: 200.0,
        open_cost: 10.0,
        base_scan_cost: 500.0,
        heap_fetch_cost: 40.0,
        can_walk: true,
        open_part_ops: 100.0,
        cpu_op_cost: 0.01,
    });
    assert!(walks && (fed - 50.0).abs() < 1e-9 && (sc - 51.0).abs() < 1e-9);
    assert!(rows_limit_skip_check(
        500,
        u32::MAX,
        100,
        500.0,
        200.0,
        false
    ));

    let mut d = DimCteUse::default();
    dim_cte_use_merge(
        &mut d,
        &DimCteUse {
            copies: 2,
            has_target: true,
            has_other_scan: true,
            has_lateral: true,
            solo: false,
        },
        4,
    );
    assert!(dim_cte_keep_shared(&d));
    assert_eq!(
        adaptive_branch_from_alias("_sift_small"),
        SIFT_ADAPTIVE_SMALL
    );
    assert_eq!(
        adaptive_branch_from_alias("_sift_large"),
        SIFT_ADAPTIVE_LARGE
    );
    assert_eq!(adaptive_branch_from_alias("other"), SIFT_ADAPTIVE_NONE);
    assert!(lineage_exact_key_type(OID_UUID));
    assert!(invert_int_key_type(OID_INT8));
    assert!(is_pg_count_agg(
        0,
        true,
        false,
        false,
        PG_CATALOG_NAMESPACE,
        Some("count")
    ));
    assert_eq!(part_prune_outcome(0, 4, false), (true, 1, 3));
    assert_eq!(part_prune_outcome(2, 4, false), (false, 2, 2));
}
