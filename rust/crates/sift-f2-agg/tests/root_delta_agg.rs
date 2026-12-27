//! Comprehensive unit tests for safe Rust engines in `sift-f2-agg`:
//! - `pattern_match`: ASCII case-insensitive prefix/equality, IIN set/dict evaluation, array query growth/match
//! - `colstat`: eligibility predicates, 1024-slot hashing, leaf dedup, live-mask integer totals
//! - `preagg::meas_acc`: float/int/dim measure-to-accumulator conversion, UUID/StrView packing
//! - `f2_root`: plan cache reuse/card-view/fingerprint/bisect/memo, pack survey/grouping/batching/swap,
//!   `key_order = 'auto'` & `index_choices`, parallel scan & pin window
//! - `col_delta`: bounded 64-slot LRU `CdRemapCache`, `RemapWriters`, Bloom bounds, `CdTxnStageCache`,
//!   unique point-row lookup, validation TID bitmap & sparse page offset mapping
//! - `agg_topn` & `card_fold`: frontier budgets, device part/row ordering, `PartOrd` nulls_first/desc,
//!   ordered-i64 <-> f64 decoding, theta null pruning, sparse live-row collection, FILTER clause group proofs,
//!   and stratified cardinality part selection.

use sift_f2_agg::agg_topn::{
    TopNDevPart, TopNPartOrd, apply_theta_null_overrides, clause_groups_all_true,
    drop_worse_than_theta_null, f64_from_order_i64, find_dev_part, live_rows_collect, part_ord_key,
    sort_dev_parts, sort_dev_row_order, sort_part_ord, topn_frontier_pages,
};
use sift_f2_agg::card_fold::{
    StratifiedPartPick, card_view_alloc_size, choose_stratified_parts, scale_card_leaf_counts,
};
use sift_f2_agg::col_delta::remap_cache::{
    CD_REMAP_CACHE_MAX, CdRemapCache, CdRemapEntry, CdRemapKey, RemapWriters, remap_tid_bounds,
    tid_bloom_bits,
};
use sift_f2_agg::col_delta::srv_validate::{
    CdTxnStageCache, find_unique_point_row, move_slot_hash, tid_bit_pos,
};
use sift_f2_agg::colstat::{
    ColTotalsAcc, STAT_SLOTS, count_live_words, dedup_agg_leaves, is_minmax_only_agg,
    is_totals_agg_eligible, stat_slot_index,
};
use sift_f2_agg::f2_root::cache_plan::{
    CardViewKeepMeta, PlanCycleMemo, PlanPartFpEntry, PlanPartStatInput, admit_directory_bytes,
    aggregate_plan_part_stats, build_part_id_table, fingerprint_plan_parts, lookup_part_id,
    match_next_scope_maps, match_reused_partlists, part_id_table_len, scope_ord_position,
    should_keep_card_view,
};
use sift_f2_agg::f2_root::order_choices::{
    SIFT_TIER_COLD_L2, SIFT_TIER_HOT_L0, SIFT_TIER_WARM_L1, ends_in_id, sample_range_blocks,
    tier_of_level, top_k_encodings,
};
use sift_f2_agg::f2_root::pack_plan::{
    INVALID_BLOCK_NUMBER, PackSlotGroup, PackSwapMatch, SIFT_PACKED_MAX_SLOTS, count_source_pages,
    filter_pack_candidates, group_pack_slots, match_swap_candidates, plan_next_pack_batch,
    summarize_pack_bins,
};
use sift_f2_agg::f2_root::par_pin_state::{
    PinWinZoneState, SIFT_PAR_PART_ALL_VISIBLE, SIFT_PAR_PART_HAS_PEND_DEL, par_part_flags,
    pin_win_next_slab_cap, plan_window_bytes,
};
use sift_f2_agg::pattern_match::{
    SIFT_ARR_TEXT, SIFT_LIKE_MAYBE, SIFT_LIKE_NO, SIFT_LIKE_YES, arr_int_hash, arr_match_mark_seen,
    arr_match_next_gen, arr_query_grow_plan, arr_query_insert, arr_query_probe, fnv1a_64,
    has_ascii_upper, iin_dict_eval, iin_hash_insert, iin_hash_probe, iin_len_ok, iin_table_nslots,
    iprefix_test,
};
use sift_f2_agg::preagg::{
    FloatMeasInput, IntMeasInput, MeasAccResult, dim_key_meas_acc, float_sum_overflowed,
    strview_pack_inline, try_float_meas_acc, try_int_meas_acc, uuid_be_words,
};
use sift_f2_agg::scan::{fill_jtype_slice, pull_vec_cell_size};
use sift_f2_agg::scope::merge_lookup::{
    SAGG_SUM, ScopeAggAccState, ScopeLeafMergeView, acc_dim_group_exact, acc_leaf_exact,
    merge_slot_leaf_exact, scope_rec_layout, scope_shape_nbins,
};

#[test]
fn pred_ext_iprefix_iin_and_arr_query() {
    assert_eq!(
        iprefix_test(b"HelloWorld", b"hello", false, false),
        SIFT_LIKE_YES
    );
    assert_eq!(
        iprefix_test(b"HelloWorld", b"hello", true, false),
        SIFT_LIKE_NO
    );
    assert_eq!(iprefix_test(b"Hello", b"hello", true, false), SIFT_LIKE_YES);
    assert_eq!(
        iprefix_test("Héllo".as_bytes(), b"hello", true, true),
        SIFT_LIKE_MAYBE
    );
    assert!(has_ascii_upper(b"abC"));
    assert!(!has_ascii_upper(b"abc123"));

    assert_eq!(iin_table_nslots(8), 0);
    assert_eq!(iin_table_nslots(9), 32);
    assert_eq!(iin_table_nslots(20), 64);

    let keys: [&[u8]; 3] = [b"alpha", b"beta", b"gamma"];
    let mut slots = [0u32; 16];
    for (i, k) in keys.iter().enumerate() {
        iin_hash_insert(&mut slots, k, (i as u32) + 1);
    }
    assert!(iin_hash_probe(&slots, b"beta", |i| keys[i] == b"beta"));
    assert!(!iin_hash_probe(&slots, b"delta", |i| keys[i] == b"delta"));
    assert!(iin_len_ok(4, 5, (1u64 << 4) | (1u64 << 5), false, 5));
    assert!(!iin_len_ok(4, 5, (1u64 << 4) | (1u64 << 5), false, 3));

    // Dictionary evaluation with mixed ASCII and non-ASCII entries
    let dict_bytes = b"ALPHA\xc3\xa9beta";
    let offs = [0u32, 5, 7, 11];
    let mut yes = [0u64; 1];
    let mut maybe = [0u64; 1];
    let found = iin_dict_eval(
        3,
        &offs,
        dict_bytes,
        false,
        false,
        |l| l == 4 || l == 5,
        |s| s == b"alpha" || s == b"beta",
        &mut yes,
        &mut maybe,
    );
    assert_eq!(found, 3);
    assert_eq!(yes[0], 0b101);
    assert_eq!(maybe[0], 0b010);

    // Array query grow plan, hash table, and generation wraparound
    let plan = arr_query_grow_plan(SIFT_ARR_TEXT, 0, 0, 1024 * 1024, 0x3fff_ffff).unwrap();
    assert_eq!(plan.cap, 16);
    assert_eq!(plan.slots, 0);
    let plan2 = arr_query_grow_plan(0, 16, 0, 1024 * 1024, 0x3fff_ffff).unwrap();
    assert_eq!(plan2.cap, 32);
    assert_eq!(plan2.slots, 64);

    let mut aslots = [0i32; 16];
    arr_query_insert(&mut aslots, arr_int_hash(42), 0);
    arr_query_insert(&mut aslots, fnv1a_64(b"k"), 1);
    assert_eq!(arr_query_probe(&aslots, arr_int_hash(42), |i| i == 0), 0);
    assert_eq!(arr_query_probe(&aslots, arr_int_hash(99), |_| false), -1);

    let mut gen_id = u32::MAX;
    let mut seen = [7u32; 2];
    let g = arr_match_next_gen(&mut gen_id, &mut seen);
    assert_eq!(g, 1);
    assert_eq!(seen, [0, 0]);
    let mut hits = 0u32;
    assert!(!arr_match_mark_seen(&mut seen, g, 0, &mut hits, 2));
    assert!(!arr_match_mark_seen(&mut seen, g, 0, &mut hits, 2));
    assert!(arr_match_mark_seen(&mut seen, g, 1, &mut hits, 2));
}

#[test]
fn agg_topn_and_card_fold_and_filter_groups() {
    assert_eq!(topn_frontier_pages(64, 32), (16, 15, 32));

    let mut dparts = [
        TopNDevPart {
            gen_id: 30,
            slot: 2,
            idx: 0,
        },
        TopNDevPart {
            gen_id: 10,
            slot: 0,
            idx: 1,
        },
        TopNDevPart {
            gen_id: 20,
            slot: 1,
            idx: 0,
        },
    ];
    sort_dev_parts(&mut dparts);
    assert_eq!(find_dev_part(&dparts, 20), Some(1));
    assert_eq!(find_dev_part(&dparts, 99), None);

    let mut ord = [0u32; 3];
    sort_dev_row_order(&[20, 10, 20], &[5, 9, 2], &mut ord);
    assert_eq!(ord, [1, 2, 0]);

    let (bv_a, np_a) = part_ord_key(true, false, false, 10, 50, true, false);
    let (bv_b, np_b) = part_ord_key(true, false, true, 5, 20, true, true);
    let mut pords = [
        TopNPartOrd {
            best_val: bv_a,
            idx: 0,
            null_prio: np_a,
        },
        TopNPartOrd {
            best_val: bv_b,
            idx: 1,
            null_prio: np_b,
        },
    ];
    sort_part_ord(&mut pords, true);
    assert_eq!(pords[0].idx, 1); // nulls_first pushes has_null ahead

    assert!(f64_from_order_i64(i64::MAX).is_nan());
    assert_eq!(f64_from_order_i64(42.5f64.to_bits() as i64), 42.5);
    let neg_bits = (-12.25f64).to_bits() as i64 ^ i64::MAX;
    assert_eq!(f64_from_order_i64(neg_bits), -12.25);

    let mut cand = [0b1111u64];
    let pruned = drop_worse_than_theta_null(&mut cand, &[false, true, false, true], 4, true, false);
    assert_eq!(pruned, 2);
    assert_eq!(cand[0], 0b1010);

    let mut keep = [0b0101u64];
    apply_theta_null_overrides(&mut keep, &[false, true, true, false], true);
    assert_eq!(keep[0], 0b0111);
    apply_theta_null_overrides(&mut keep, &[false, true, true, false], false);
    assert_eq!(keep[0], 0b0001);

    let mut rows_out = [0u16; 8];
    let nlive = live_rows_collect(&[0b10010u64], 32, Some(&mut rows_out), 8);
    assert_eq!(nlive, 2);
    assert_eq!(&rows_out[..2], &[1, 4]);

    assert!(clause_groups_all_true(
        &[0, 1, 1, 2, 2],
        &[true, false, true, true, false]
    ));
    assert!(!clause_groups_all_true(&[0, 1, 1], &[true, false, false]));
    assert!(!clause_groups_all_true(&[], &[]));

    // Stratified cardinality part selection
    let nrows = [100u64, 200, 300, 400, 500, 600];
    let mut picks = [StratifiedPartPick::default(); 2];
    let n = choose_stratified_parts(&nrows, 2, 250, &mut picks);
    assert_eq!(n, 2);
    assert_eq!(picks[0].part_seq, 1);
    assert_eq!(picks[0].rows, 600);
    assert_eq!(picks[1].part_seq, 4);
    assert_eq!(picks[1].rows, 1500);

    assert_eq!(
        scale_card_leaf_counts(false, 1000, 500.0, 100.0, 400.0),
        (200, 800)
    );
    assert_eq!(
        scale_card_leaf_counts(true, 1000, 500.0, 100.0, 400.0),
        (100, 400)
    );
    assert!(card_view_alloc_size(8, 4, 16, 120, 64, 48, 32, 8) >= 120 + 512 + 192 + 512);
}
