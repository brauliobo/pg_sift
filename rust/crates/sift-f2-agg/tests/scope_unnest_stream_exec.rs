//! Unit tests for F2 pure safe Rust execution kernels (`scope::merge_lookup`, `unnest::parallel_streams`).

use sift_f2_agg::scope::merge_lookup::{
    SAGG_AVG, SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, SAGG_MAX, SAGG_MIN, SAGG_SUM,
    SCOPE_COL_DIM, SCOPE_COL_LOOKUP, SCOPE_FCLAUSE_ARR_FLAG, SCOPE_FCLAUSE_DIM_EQ_INT,
    SCOPE_FCLAUSE_DIM_EQ_STR, SCOPE_FCLAUSE_DIM_NULL, SCOPE_FCLAUSE_DIST_NOTNULL,
    SDFLT_ARR_FLAG_HAS, SDFLT_EQ_INT, SDFLT_EQ_STR, SDFLT_IS_NULL, SDFLT_JOIN_KEYS,
    SIFT_SCOPE_DIM_DICT_NULL, SIFT_SCOPE_DIM_DICT_UNSEEN, SIFT_SCOPE_DIM_NULL, SIFT_SDIM_DICT,
    ScopeAggAccState, ScopeAggPlanItem, ScopeLeafMergeView, check_dim_slots_present,
    eval_dim_fclause_cell, eval_dim_filter_cell, lookup_table_array_bytes, merge_slot_leaf_view,
    plan_scope_merge_shape, plan_scope_open_measures, scope_col_decode, scube_f8_add,
    sorted_has_i64,
};
use sift_f2_agg::unnest::parallel_streams::{
    ApplyTwoCovDatesArgs, ArmGranSet, ParThreadsFitArgs, active_elem_span, apply_two_cov_dates,
    copy_bits_shifted, copy_valid_bits, hash_words_key, intersect_skip_gens, outer_key_hash_words,
    par_threads_fit, two_stream_par_budget, words_equal_mask,
};
use sift_f2_cube::shape::{SIFT_SCOPE_DIMS_CAP, SIFT_SLA_BINS, SIFT_SLA_FLOAT, SIFT_SLA_SKIP};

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
    let fit = par_threads_fit(ParThreadsFitArgs {
        nthreads: 4,
        work_mem_kb: 256 * 1024,
        nk: 2,
        nsum: 2,
        strs_mask: 0b1,
        col_widths: &[8, 8],
        elem_widths: &[16],
        eused: 1,
        un_par_slot_size: 1024,
    });
    assert!(fit.is_some());
    let (nt, sb, sinkb) = fit.unwrap_or((0, 0, 0));
    assert!((2..=4).contains(&nt));
    assert!(sb > sinkb && sinkb > 0);
    assert!(
        par_threads_fit(ParThreadsFitArgs {
            nthreads: 1,
            work_mem_kb: 256 * 1024,
            nk: 1,
            nsum: 1,
            strs_mask: 0,
            col_widths: &[8],
            elem_widths: &[8],
            eused: 1,
            un_par_slot_size: 1024
        })
        .is_none()
    );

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
    let rem = apply_two_cov_dates(ApplyTwoCovDatesArgs {
        mask: &mut mask,
        words: 1,
        is_i32: true,
        dates_i32: &dates,
        dates_i64: &[],
        date_valid: None,
        day_lo: &[120i32],
        day_hi: &[210i32],
    });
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
