//! Unit tests for F2 pure safe Rust execution kernels (`scope::merge_lookup`, `unnest::parallel_streams`).

use sift_f2_agg::scope::merge_lookup::{
    SAGG_AVG, SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, SAGG_MAX, SAGG_MIN, SAGG_SUM,
    SCOPE_COL_DIM, SCOPE_COL_LOOKUP, SCOPE_FCLAUSE_ARR_FLAG, SCOPE_FCLAUSE_DIM_EQ_INT,
    SCOPE_FCLAUSE_DIM_EQ_STR, SCOPE_FCLAUSE_DIM_NULL, SCOPE_FCLAUSE_DIST_NOTNULL,
    SDFLT_ARR_FLAG_HAS, SDFLT_EQ_INT, SDFLT_EQ_STR, SDFLT_IS_NULL, SDFLT_JOIN_KEYS,
    SIFT_SCOPE_DIM_DICT_NULL, SIFT_SCOPE_DIM_DICT_UNSEEN, SIFT_SCOPE_DIM_NULL, SIFT_SDIM_DICT,
    ScopeAggAccState, ScopeAggPlanItem, ScopeLeafMergeView, check_dim_slots_present,
    eval_dim_fclause_cell, eval_dim_filter_cell, lookup_table_array_bytes, merge_slot_leaf_view,
    pk_table_find, plan_scope_merge_shape, plan_scope_open_measures, scope_col_decode,
    scube_f8_add, sorted_has_i64,
};
use sift_f2_agg::unnest::parallel_streams::{
    ArmGranSet, active_elem_span, apply_two_cov_dates, copy_bits_shifted, copy_valid_bits,
    hash_words_key, intersect_skip_gens, outer_key_hash_words, par_threads_fit,
    two_stream_par_budget, words_equal_mask,
};
use sift_f2_cube::shape::{SIFT_SCOPE_DIMS_CAP, SIFT_SLA_BINS, SIFT_SLA_FLOAT, SIFT_SLA_SKIP};

#[test]
fn scope_r3_acc_filters_and_merge_planning_parity() {
    // 1. Scope merge shape planning
    let aggs = [
        ScopeAggPlanItem {
            kind: SAGG_COUNT_STAR,
            fclause: 0,
            attno: 0,
            is_map: false,
        },
        ScopeAggPlanItem {
            kind: SAGG_SUM,
            fclause: 0,
            attno: 2,
            is_map: false,
        },
        ScopeAggPlanItem {
            kind: SAGG_COUNT_DISTINCT,
            fclause: SCOPE_FCLAUSE_DIST_NOTNULL,
            attno: 4,
            is_map: false,
        },
    ];
    let mp = plan_scope_merge_shape(false, false, &[], &aggs);
    assert_eq!(mp.nmeas, 5);
    assert_eq!(mp.ndsets, 2);
    assert_eq!(mp.dset1_meas, 4);

    let (mm, want_bins) = plan_scope_open_measures(
        true,
        &[1, 3],
        0,
        -1,
        true,
        &[ScopeAggPlanItem {
            kind: SAGG_COUNT,
            fclause: 5,
            attno: 2,
            is_map: false,
        }],
    );
    assert!(want_bins);
    assert!(mm.test(1) && mm.test(3) && mm.test(2));

    // 2. ScopeAggAccState leaf & dim accumulation
    let mut acc = ScopeAggAccState::default();
    assert!(acc.accumulate_leaf(
        SAGG_SUM,
        0,
        false,
        false,
        10,
        0,
        2,
        0,
        100,
        0.0,
        5,
        20,
        &[1, 2, 3, 1, 1],
        0,
    ));
    assert_eq!(acc.cnt, 8);
    assert_eq!(acc.sum, 100);

    let mut bin_acc = ScopeAggAccState::default();
    assert!(bin_acc.accumulate_leaf(
        SAGG_COUNT,
        1 + (0b100101), // bins 0, 2 + nnull
        false,
        false,
        10,
        0,
        2,
        SIFT_SLA_BINS,
        0,
        0.0,
        0,
        0,
        &[1, 2, 3, 1, 1],
        0,
    ));
    assert_eq!(bin_acc.cnt, 1 + 3 + 2);

    let mut mm_acc = ScopeAggAccState::default();
    assert!(mm_acc.accumulate_dim_group(
        SAGG_MIN,
        0,
        false,
        false,
        5,
        0,
        5,
        0,
        0.0,
        false,
        Some((10, 50)),
        0,
    ));
    assert!(mm_acc.accumulate_dim_group(
        SAGG_MAX,
        0,
        false,
        false,
        3,
        0,
        3,
        0,
        0.0,
        false,
        Some((4, 80)),
        0,
    ));
    assert_eq!(mm_acc.min_bits, 4);
    assert_eq!(mm_acc.max_bits, 80);
    assert_eq!(mm_acc.cnt, 8);

    // 3. Dim filters & fclause evaluation
    assert_eq!(
        eval_dim_filter_cell(SDFLT_EQ_INT, false, 42, 0, 42, 0, false, &[], |_| false),
        Some(true)
    );
    assert_eq!(
        eval_dim_filter_cell(
            SDFLT_EQ_STR,
            false,
            0,
            SIFT_SDIM_DICT,
            SIFT_SCOPE_DIM_DICT_UNSEEN,
            0,
            true,
            &[],
            |_| false
        ),
        None
    );
    assert_eq!(
        eval_dim_filter_cell(
            SDFLT_JOIN_KEYS,
            false,
            0,
            0,
            7,
            0,
            false,
            &[1, 7, 9],
            |_| false
        ),
        Some(true)
    );
    assert_eq!(
        eval_dim_filter_cell(
            SDFLT_IS_NULL,
            false,
            0,
            0,
            SIFT_SCOPE_DIM_NULL,
            0,
            false,
            &[],
            |_| false
        ),
        Some(true)
    );
    assert_eq!(
        eval_dim_filter_cell(
            SDFLT_ARR_FLAG_HAS,
            false,
            0b100,
            0,
            0b101,
            0,
            false,
            &[],
            |_| false
        ),
        Some(true)
    );

    let mut ds = [-1i32; SIFT_SCOPE_DIMS_CAP];
    ds[0] = 0;
    ds[1] = 1;
    let kinds = [0, SIFT_SDIM_DICT, 0, 0, 0, 0, 0, 0];
    let fc_arr = SCOPE_FCLAUSE_ARR_FLAG | 2;
    assert_eq!(
        eval_dim_fclause_cell(fc_arr, false, &[0b100, 3], &ds, &kinds, 0, false, |_, _| {
            false
        }),
        Some(true)
    );
    let fc_int = SCOPE_FCLAUSE_DIM_EQ_INT;
    assert_eq!(
        eval_dim_fclause_cell(fc_int, true, &[99, 3], &ds, &kinds, 99, false, |_, _| false),
        Some(true)
    );
    let fc_str_null = SCOPE_FCLAUSE_DIM_NULL | 1;
    assert_eq!(
        eval_dim_fclause_cell(
            fc_str_null,
            true,
            &[99, SIFT_SCOPE_DIM_DICT_NULL],
            &ds,
            &kinds,
            0,
            false,
            |_, _| false
        ),
        Some(true)
    );
    let fc_str_unseen = SCOPE_FCLAUSE_DIM_EQ_STR | 1;
    assert_eq!(
        eval_dim_fclause_cell(
            fc_str_unseen,
            true,
            &[99, SIFT_SCOPE_DIM_DICT_UNSEEN],
            &ds,
            &kinds,
            0,
            true,
            |_, _| false
        ),
        None
    );

    assert!(check_dim_slots_present(&ds, &[0, 1], &[1], &[fc_int], true));
    assert!(!check_dim_slots_present(&ds, &[2], &[], &[], true));

    // 4. PK table probe, merge_slot_leaf, col decode, f8_add
    let mut pk_used = [0u8; 8];
    let mut pk_keys = [0i64; 8];
    let slot = (sift_f2_agg::scope::merge_lookup::fmix64(12345u64) as usize) & 7;
    pk_used[slot] = 1;
    pk_keys[slot] = 12345;
    assert_eq!(pk_table_find(&pk_used, &pk_keys, 7, 12345), Some(slot));
    assert_eq!(pk_table_find(&pk_used, &pk_keys, 7, 99999), None);

    assert_eq!(scope_col_decode(-6), Some((SCOPE_COL_DIM, 0)));
    assert_eq!(
        scope_col_decode(-6 - SCOPE_COL_LOOKUP - 8),
        Some((SCOPE_COL_LOOKUP, 1))
    );
    assert!(sorted_has_i64(&[2, 5, 8], 5));
    assert_eq!(lookup_table_array_bytes(16, 2, 3), 16 * (1 + 32 + 27));

    let mut f = 1.0f64;
    assert!(scube_f8_add(&mut f, 2.5));
    assert_eq!(f, 3.5);
    assert!(!scube_f8_add(&mut f, f64::INFINITY));

    let mut dst_leaf = ScopeLeafMergeView::default();
    let mut tnn = 0u64;
    let s1 = ScopeLeafMergeView {
        sum: 0,
        nnull: 1,
        min: (1.5f64).to_bits() as i64,
        max: (4.5f64).to_bits() as i64,
        sum_f: 6.0,
        bin_n: [1, 1, 0, 0, 0],
        zflags: SIFT_SLA_FLOAT | SIFT_SLA_BINS,
    };
    let s2 = ScopeLeafMergeView {
        sum: 0,
        nnull: 0,
        min: (0.5f64).to_bits() as i64,
        max: (9.5f64).to_bits() as i64,
        sum_f: f64::INFINITY,
        bin_n: [0, 1, 2, 0, 0],
        zflags: SIFT_SLA_FLOAT | SIFT_SLA_BINS,
    };
    assert!(merge_slot_leaf_view(&mut dst_leaf, &mut tnn, &s1, 3, true));
    assert_eq!(tnn, 2);
    assert!(merge_slot_leaf_view(&mut dst_leaf, &mut tnn, &s2, 3, false));
    assert_eq!(tnn, 5);
    assert_ne!(dst_leaf.zflags & SIFT_SLA_SKIP, 0);
    assert_eq!(dst_leaf.bin_n, [1, 2, 2, 0, 0]);
    let _ = SAGG_AVG;
}

#[test]
fn unnest_r3_bitops_par_budget_cov_mask_and_arm_gset_parity() {
    // 1. copy_bits_shifted & copy_valid_bits across word boundary
    let src = [0xFFFF_0000_AAAA_5555u64, 0x0000_00FF_1234_5678u64];
    let mut dst = [u64::MAX; 3];
    copy_bits_shifted(&mut dst, &src, 16, 68);
    assert_eq!(dst[0], 0x5678_FFFF_0000_AAAAu64);
    assert_eq!(dst[1], 0x4u64);
    assert_eq!(dst[2], 0u64);

    let mut vdst = [0u64; 3];
    copy_valid_bits(&mut vdst, None, true, 0, 70);
    assert_eq!(vdst[0], u64::MAX);
    assert_eq!(vdst[1], (1u64 << 6) - 1);
    assert_eq!(vdst[2], 0);

    // 2. par_threads_fit & two_stream_par_budget
    let fit = par_threads_fit(4, 256 * 1024, 2, 2, 0b1, &[8, 8], &[16], 1, 1024);
    assert!(fit.is_some());
    let (nt, sb, sinkb) = fit.unwrap_or((0, 0, 0));
    assert!((2..=4).contains(&nt));
    assert!(sb > sinkb && sinkb > 0);
    assert!(par_threads_fit(1, 256 * 1024, 1, 1, 0, &[8], &[8], 1, 1024).is_none());

    let ts = two_stream_par_budget(4, 64 << 20, 4096, 256 * 1024, 64 * 1024, 128 * 1024, 8);
    assert!(ts.is_some());
    let (slots, threads, use_partial) = ts.unwrap_or((0, 0, false));
    assert!(slots >= 2 && threads >= 2 && use_partial);

    // 3. Two-stream word key hashing & equality
    let ka = [10i64, 20, 30, 0];
    let kb = [10i64, 99, 30, 0];
    assert!(words_equal_mask(&ka, &kb, 0b0101));
    assert!(!words_equal_mask(&ka, &kb, 0b0111));
    assert_eq!(
        hash_words_key(&ka, 0b0101, 0b0101),
        hash_words_key(&kb, 0b0101, 0b0101)
    );
    assert_ne!(
        outer_key_hash_words(3, &ka, 0b0111),
        outer_key_hash_words(3, &kb, 0b0111)
    );

    // 4. apply_two_cov_dates
    let mut mask = [0b1111u64];
    let dates = [100i32, 150, 200, 250];
    let rem = apply_two_cov_dates(&mut mask, 1, true, &dates, &[], None, &[120i32], &[210i32]);
    assert!(rem);
    assert_eq!(mask[0], 0b1001u64);

    // 5. active_elem_span
    let offs = [0u32, 3, 3, 7, 10];
    let pmask = [0b0110u64];
    assert_eq!(active_elem_span(4, &offs, &pmask, None), Some((3, 7)));

    // 6. ArmGranSet & intersect_skip_gens
    let mut gs = ArmGranSet::default();
    for g in 0..100u32 {
        gs.insert(42, g);
    }
    assert!(gs.contains(42, 0) && gs.contains(42, 99) && !gs.contains(42, 100));
    let common = intersect_skip_gens(&[1, 3, 5, 9], &[&[2, 3, 5, 8], &[3, 5, 7, 9]]);
    assert_eq!(common, vec![3, 5]);
}
