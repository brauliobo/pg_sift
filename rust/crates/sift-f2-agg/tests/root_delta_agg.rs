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
    CdTxnStageCache, RemapPageLoc, find_unique_point_row, move_slot_hash, remap_page_loc,
    tid_bit_pos,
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
    AutoOrderCand, SIFT_TIER_COLD_L2, SIFT_TIER_HOT_L0, SIFT_TIER_WARM_L1, encoding_label_str,
    ends_in_id, pick_auto_entity, pick_auto_time, sample_range_blocks, tier_of_level,
    top_k_encodings,
};
use sift_f2_agg::f2_root::pack_plan::{
    INVALID_BLOCK_NUMBER, PackSlotGroup, PackSwapMatch, SIFT_PACKED_MAX_SLOTS, count_source_pages,
    filter_pack_candidates, group_pack_slots, match_swap_candidates, plan_next_pack_batch,
    summarize_pack_bins,
};
use sift_f2_agg::f2_root::par_pin_state::{
    PinWinZoneState, SIFT_PAR_PART_ALL_VISIBLE, SIFT_PAR_PART_HAS_PEND_DEL, coalesce_routed_spans,
    par_part_flags, pin_win_next_slab_cap, plan_window_bytes, stream_charge_check,
};
use sift_f2_agg::pattern_match::{
    SIFT_ARR_TEXT, SIFT_LIKE_MAYBE, SIFT_LIKE_NO, SIFT_LIKE_YES, arr_int_hash, arr_match_mark_seen,
    arr_match_next_gen, arr_query_grow_plan, arr_query_insert, arr_query_probe, fnv1a_64,
    has_ascii_upper, iin_dict_eval, iin_hash_insert, iin_hash_probe, iin_len_ok, iin_table_nslots,
    iprefix_test,
};
use sift_f2_agg::preagg::{
    FloatMeasInput, IntMeasInput, MeasAccResult, SIFT_PM_HAS_NAN, SIFT_PM_HAS_NINF,
    SIFT_PM_HAS_NONNAN, SIFT_PM_HAS_PINF, SIFT_PM_SUM_NEG_ZERO, dim_key_meas_acc,
    float_sum_overflowed, strview_pack_inline, try_float_meas_acc, try_int_meas_acc, uuid_be_words,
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
fn colstat_and_preagg_meas_acc_and_scope_sink() {
    assert!(is_totals_agg_eligible(0, 0, 0, 0, 0, 0, 0)); // COUNT(*)
    assert!(is_totals_agg_eligible(2, 0, 0, 0, 0, 0, 23)); // SUM(int4)
    assert!(!is_totals_agg_eligible(2, 1, 0, 0, 0, 0, 23)); // FILTER
    assert!(is_minmax_only_agg(4, 0, 0, 0, 0, 20));
    assert!(!is_minmax_only_agg(4, 0, 0, 0, 3, 20)); // float class
    assert!(stat_slot_index(1234, 99, 3) < STAT_SLOTS);

    let mut leaf_out = [0i32; 4];
    let mut at_out = [0i32; 4];
    let nl = dedup_agg_leaves(&[-1, 5, 2, 5], &mut leaf_out, &mut at_out);
    assert_eq!(nl, 2);
    assert_eq!(&leaf_out[..2], &[5, 2]);
    assert_eq!(at_out, [-1, 0, 1, 0]);

    let mut tot = ColTotalsAcc::empty();
    let x = [10i64, -5, 20, 100];
    let isnull = [false, false, true, false];
    let live = [0b1011u64]; // rows 0, 1, 3 live; row 2 dead
    assert_eq!(count_live_words(&live, 4), 3);
    tot.accumulate_slice(&x, &isnull, &live, 0, 4);
    assert_eq!(tot.nn, 3);
    assert_eq!(tot.min, -5);
    assert_eq!(tot.max, 100);
    assert_eq!(ColTotalsAcc::to_acc_fields(Some(tot), 2, 4), (3, 105, 0));

    // Measure-to-acc float edge cases
    let ovf = FloatMeasInput {
        count_nonnull: 2,
        flags: 0,
        sum_hi: f64::INFINITY,
        sum_lo: 0.0,
        min_f: 1.0,
        max_f: 2.0,
    };
    assert!(float_sum_overflowed(2, true, ovf));
    assert_eq!(
        try_float_meas_acc(2, ovf, f64::NAN, f64::NAN),
        MeasAccResult::Overflow
    );
    let neg_zero = FloatMeasInput {
        count_nonnull: 1,
        flags: SIFT_PM_SUM_NEG_ZERO,
        sum_hi: 0.0,
        sum_lo: 0.0,
        min_f: -0.0,
        max_f: -0.0,
    };
    match try_float_meas_acc(2, neg_zero, f64::NAN, f64::NAN) {
        MeasAccResult::FloatSum { hi, lo, n } => {
            assert!(hi.is_sign_negative() && hi == 0.0);
            assert!(lo.is_sign_negative() && lo == 0.0);
            assert_eq!(n, 1);
        }
        other => panic!("unexpected: {other:?}"),
    }
    let inf_conflict = FloatMeasInput {
        count_nonnull: 2,
        flags: SIFT_PM_HAS_PINF | SIFT_PM_HAS_NINF,
        ..Default::default()
    };
    match try_float_meas_acc(2, inf_conflict, 1.0, f64::NAN) {
        MeasAccResult::FloatSum { hi, .. } => assert!(hi.is_nan()),
        other => panic!("unexpected: {other:?}"),
    }
    let nan_min = FloatMeasInput {
        count_nonnull: 1,
        flags: SIFT_PM_HAS_NAN | SIFT_PM_HAS_NONNAN,
        min_f: 3.5,
        max_f: 3.5,
        ..Default::default()
    };
    assert_eq!(
        try_float_meas_acc(4, nan_min, f64::NAN, f64::NAN),
        MeasAccResult::Direct {
            n: 1,
            v0: 3.5f64.to_bits(),
            v1: 0,
        }
    );
    assert_eq!(
        try_int_meas_acc(
            14,
            IntMeasInput {
                count_nonnull: 3,
                max_i: 1,
                ..Default::default()
            }
        ),
        MeasAccResult::Direct { n: 3, v0: 1, v1: 0 }
    );
    assert_eq!(
        dim_key_meas_acc(2, 7, 10, true),
        MeasAccResult::Direct {
            n: 10,
            v0: 70,
            v1: 0
        }
    );
    assert_eq!(
        uuid_be_words(&[0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 2]),
        [1, 2]
    );
    let (pfx, tail, inline) = strview_pack_inline(b"abcdef");
    assert!(inline);
    assert_eq!(&pfx, b"abcd");
    assert_eq!(&tail[..2], b"ef");
    assert!(!strview_pack_inline(b"0123456789abc").2);

    // Scope & sink_pull helpers
    assert_eq!(pull_vec_cell_size(0), 1); // SVEC_BOOL
    assert_eq!(pull_vec_cell_size(3), 8); // SVEC_F64
    assert_eq!(pull_vec_cell_size(8), 4); // SVEC_DICT32
    assert_eq!(pull_vec_cell_size(11), 32); // SVEC_NUM256
    let mut jvalid = [0u64; 1];
    let mut names = Vec::new();
    let all = fill_jtype_slice(
        &[1, 2, 0],
        &[0b011],
        false,
        0,
        3,
        1,
        &mut jvalid,
        |_, nm| {
            names.push(nm);
        },
    );
    assert!(!all);
    assert_eq!(names, vec![Some("string"), Some("number"), None]);
    assert_eq!(jvalid[0], 0b011);

    let mut st = ScopeAggAccState::default();
    assert!(acc_dim_group_exact(
        &mut st, SAGG_SUM, 0, false, false, 4, 4, 4, 0, 12.5, true, None, 0
    ));
    assert_eq!(st.cnt, 4);
    assert!((st.sum_f - 12.5).abs() < 1e-12);
    let mut st2 = ScopeAggAccState::default();
    assert!(acc_leaf_exact(
        &mut st2, SAGG_SUM, 0, false, false, 5, 0, 1, 1, 0, 2.5, 0, 0, &[0; 5], 0
    ));
    assert_eq!(st2.cnt, 4);
    let mut dst_lv = ScopeLeafMergeView::default();
    let mut nn = 0u64;
    let src_lv = ScopeLeafMergeView {
        sum_f: 3.0,
        zflags: 1,
        ..Default::default()
    };
    assert!(merge_slot_leaf_exact(
        &mut dst_lv,
        &mut nn,
        &src_lv,
        10,
        true
    ));
    assert!(merge_slot_leaf_exact(
        &mut dst_lv,
        &mut nn,
        &src_lv,
        10,
        false
    ));
    assert_eq!(nn, 20);
    assert_eq!(scope_shape_nbins(true, 0b101, 0b10), 3);
    let lay = scope_rec_layout(2, 3, true, true, 2, 24, 16, 40);
    assert_eq!(lay.cnt_off, 16);
    assert_eq!(lay.gm_off, 24);
    assert_eq!(lay.ge_off, Some(96));
    assert_eq!(lay.gb_off, Some(144));
    assert_eq!(lay.total_size, 224);
}

#[test]
fn f2_root_cache_pack_track_order_choices_and_par_pin() {
    // Plan cache part_id table & reuse
    let pids = [10u64, 20, 30];
    let gens = [100u64, 200, 300];
    let sz = part_id_table_len(pids.len());
    let mut ht = vec![0u32; sz];
    build_part_id_table(&pids, &mut ht);
    assert_eq!(lookup_part_id(&pids, &ht, (sz as u32) - 1, 20), Some(1));
    assert_eq!(lookup_part_id(&pids, &ht, (sz as u32) - 1, 99), None);

    let mut match_out = [0i32; 3];
    let mut reused = [false; 3];
    match_reused_partlists(
        &pids,
        &gens,
        Some((&ht, (sz as u32) - 1)),
        &[20, 30, 40],
        &[200, 301, 400],
        &mut match_out,
        &mut reused,
    );
    assert_eq!(match_out, [1, -1, -1]);
    assert_eq!(reused, [false, true, false]);

    // keep_card_view scope-refresh advance
    let km = CardViewKeepMeta {
        card_built: true,
        card_view_present: true,
        card_version: 10,
        card_live_rows: 1000,
        card_nparts: 4,
        old_manifest_version: 10,
        old_total_rows: 1000,
        old_total_dead: 0,
        old_total_bytes: 4096,
        new_manifest_version: 15,
        new_total_rows: 1000,
        new_total_dead: 0,
        new_total_bytes: 4096,
        old_npartitions: 1,
        new_npartitions: 1,
        new_nparts: 4,
    };
    let (keep, new_ver) = should_keep_card_view(&km, &[true], &[], &[]);
    assert!(keep);
    assert_eq!(new_ver, 15);

    let mut scope_idx = [0i32; 2];
    match_next_scope_maps(
        &[true, false, true],
        &[1, 2, 5],
        &[10, 20, 50],
        &[1, 5],
        &[10, 99],
        &mut scope_idx,
    );
    assert_eq!(scope_idx, [0, -1]);

    let (h, v, visited) = fingerprint_plan_parts(
        &[1],
        &[1],
        &[PlanPartFpEntry {
            part_gen: 7,
            header_blk: 3,
            min_xid: 5,
            dv_blk: 9,
            dv_gen: 11,
            flags: 2,
            ext_flags: 1,
        }],
    );
    assert_eq!(visited, 1);
    assert_ne!(h, 0);
    assert_ne!(v, 0);
    assert!(admit_directory_bytes(20, 2, &[1; 20], 128, 16, 32, 64, 48) > 2000);
    assert_eq!(scope_ord_position(&[2u16, 5, 9], 5, |&o| o).0, 1);
    assert_eq!(scope_ord_position(&[2u16, 5, 9], 6, |&o| o).0, -1);
    let st = aggregate_plan_part_stats(&[
        PlanPartStatInput {
            nparts: 3,
            uncomp_raw: 5,
            has_tail: true,
        },
        PlanPartStatInput {
            nparts: 4,
            uncomp_raw: 2,
            has_tail: false,
        },
    ]);
    assert_eq!(st.nparts, 7);
    assert_eq!(st.uncompacted, 5);
    assert_eq!(st.tails, 1);

    let mut memo = PlanCycleMemo::new();
    memo.put(1, (1, 2, 3), 10, 4, 99usize);
    assert_eq!(memo.get(1, (1, 2, 3), 10, 4), Some(99));
    assert_eq!(memo.get(2, (1, 2, 3), 10, 4), None);

    // Pack planning
    let mut keep_idx = [0i32; 4];
    let kept = filter_pack_candidates(
        &[10, 10, INVALID_BLOCK_NUMBER, 20],
        &[3000, 3000, 100, 500],
        8128,
        &mut keep_idx,
    );
    // Block 10 live = 272 + 3000 + 3000 > 4064 (dropped); block 20 (776) and standalone kept
    assert_eq!(kept, 2);
    assert_eq!(
        count_source_pages(&[5, 5, INVALID_BLOCK_NUMBER, INVALID_BLOCK_NUMBER]),
        3
    );

    let mut groups = [PackSlotGroup::default(); SIFT_PACKED_MAX_SLOTS];
    let ng = group_pack_slots(&[50, 10, 50, 30], &mut groups);
    assert_eq!(ng, 3);
    assert_eq!(groups[0].part_id, 10);
    assert_eq!(groups[1].part_id, 30);
    assert_eq!(groups[2].part_id, 50);
    assert_eq!(&groups[2].slots[..groups[2].n], &[0, 2]);

    let mut used = [0u32; 2];
    let mut cnts = [0i32; 2];
    summarize_pack_bins(&[100, 200, 300], &[0, 0, 1], 2, &mut used, &mut cnts);
    assert_eq!(cnts, [2, 1]);
    let (bins_used, slots_in_batch) = plan_next_pack_batch(
        &[INVALID_BLOCK_NUMBER, INVALID_BLOCK_NUMBER, 5],
        &[2, 1],
        0,
        0,
    );
    assert_eq!((bins_used, slots_in_batch), (1, 2));

    let mut matched = [PackSwapMatch::default(); 2];
    let nm = match_swap_candidates(
        &[100, 200],
        &[10, 20],
        &[INVALID_BLOCK_NUMBER, 99],
        &[0, 1],
        &[200, 100],
        &[20, 10],
        &mut matched,
    );
    assert_eq!(nm, 2);
    assert_eq!(matched[0].release_blk, 10);
    assert_eq!(matched[1].release_blk, INVALID_BLOCK_NUMBER);

    // Order & choices
    assert!(ends_in_id("hotel_id"));
    assert!(!ends_in_id("_id"));
    assert_eq!(sample_range_blocks(0, 4, 100, 40, 1000, 5000.0).0, 0);
    let mut ent = AutoOrderCand {
        is_entity: true,
        ..Default::default()
    };
    for v in 0..80 {
        ent.note(v % 10);
    }
    let mut tm = AutoOrderCand {
        is_time: true,
        ..Default::default()
    };
    for v in 0..80 {
        tm.note(v);
    }
    assert_eq!(pick_auto_entity(&[ent.clone(), tm.clone()], 80, false), 0);
    assert_eq!(pick_auto_time(&[ent, tm], 80, false), 1);
    assert_eq!(encoding_label_str(21), "fsst");
    assert_eq!(encoding_label_str(0), "unknown");
    assert_eq!(tier_of_level(0), SIFT_TIER_HOT_L0);
    assert_eq!(tier_of_level(1), SIFT_TIER_WARM_L1);
    assert_eq!(tier_of_level(5), SIFT_TIER_COLD_L2);
    let mut encs = [0u16; 2];
    let mut ecnts = [0u64; 2];
    let mut hist = [0u64; 27];
    hist[4] = 50;
    hist[21] = 100;
    hist[2] = 25;
    assert_eq!(top_k_encodings(&hist, 2, &mut encs, &mut ecnts), 2);
    assert_eq!(encs, [21, 4]);

    // Par & pin_win
    assert_eq!(plan_window_bytes(4, 8192, 512), 8 * 8192 + 512);
    let mut peak = 0;
    assert!(stream_charge_check(&mut peak, 100, 50, 200));
    assert!(!stream_charge_check(&mut peak, 200, 50, 200));
    let spans = coalesce_routed_spans(0, 6, |g| matches!(g, 1 | 2 | 4));
    assert_eq!(spans, vec![(1, 2), (4, 1)]);
    assert_eq!(
        par_part_flags(true, false, false, false),
        SIFT_PAR_PART_ALL_VISIBLE
    );
    assert_eq!(
        par_part_flags(true, false, true, false),
        SIFT_PAR_PART_HAS_PEND_DEL
    );
    let mut zs = PinWinZoneState::new();
    assert!(zs.note_zone(true, -5, 10));
    assert!(zs.note_zone(true, 0, 25));
    assert_eq!(zs.range(2), Some((-5, 25)));
    assert!(!zs.note_zone(false, 0, 0));
    assert_eq!(zs.range(3), None);
    assert_eq!(pin_win_next_slab_cap(64, 100), 128);
    assert_eq!(pin_win_next_slab_cap(64, 300), 300);
}

#[test]
fn col_delta_remap_cache_and_srv_validate() {
    let tids = [100u64, 200, 300];
    let (mn, mx, bloom) = remap_tid_bounds(&tids);
    assert_eq!((mn, mx), (100, 300));
    for t in tids {
        let bits = tid_bloom_bits(t);
        assert_eq!(bloom & bits, bits);
    }

    let mut w = RemapWriters::new();
    w.note(42, false, 2);
    w.note(42, false, 2);
    assert_eq!(w.xids.len(), 1);
    assert!(w.holds(|x| x != 42));
    assert!(!w.holds(|x| x == 42));
    w.note(43, true, 2);
    w.note(44, true, 2);
    assert!(w.untracked);
    assert!(!w.holds(|_| true));

    let mut cache = CdRemapCache::new();
    for i in 0..(CD_REMAP_CACHE_MAX + 5) {
        let key = CdRemapKey {
            spc_oid: 1,
            db_oid: 2,
            rel_number: 3,
            part_id: i as u64,
        };
        let mut wr = RemapWriters::new();
        wr.own = i % 2 == 0;
        let evicted = cache.store(CdRemapEntry {
            key,
            relhash: 77,
            own: wr.own,
            has_col_delta: true,
            manifest_gen: 1,
            cd_appends: 1,
            new_tid_min: mn,
            new_tid_max: mx,
            new_tid_bloom: bloom,
            cx_addr: 1000 + i,
            remap_addr: 2000 + i,
            writers: wr,
            bytes: 128,
            tick: i as u64,
        });
        if i >= CD_REMAP_CACHE_MAX {
            assert_eq!(evicted.len(), 1);
        }
    }
    assert_eq!(cache.len(), CD_REMAP_CACHE_MAX);
    let k_hit = CdRemapKey {
        spc_oid: 1,
        db_oid: 2,
        rel_number: 3,
        part_id: 65,
    };
    let hit = cache
        .find_current(k_hit, 1, 1, 999, |_| true)
        .expect("cache hit");
    assert!(hit.may_contain_tid(200));
    assert!(!hit.may_contain_tid(999));

    let dropped_abort = cache.on_xact_end(false);
    assert!(!dropped_abort.is_empty());
    let dropped_inval = cache.invalidate(77, |rh, hv| rh == hv);
    assert!(!dropped_inval.is_empty());
    assert!(cache.is_empty());

    // Per-txn stage cache & validation math
    let mut sc = CdTxnStageCache::new();
    sc.part_entry_mut(7).staged_bytes = 500;
    sc.part_entry_mut(7).staged_valid = true;
    sc.mark_staged_built();
    sc.insert_staged_move(900, 100);
    assert_eq!(sc.find_staged_move(900), Some(100));
    sc.invalidate_staged();
    assert!(!sc.part_entry_mut(7).staged_valid);
    assert!(!sc.is_staged_built());

    assert_eq!(
        find_unique_point_row(&[10, 20, 30], &[false, false, false], 20),
        1
    );
    assert_eq!(
        find_unique_point_row(&[10, 20, 20], &[false, false, false], 20),
        -1
    );
    assert_eq!(
        find_unique_point_row(&[10, 20, 20], &[false, true, false], 20),
        2
    );

    let tid = (3u64 << 16) | 5;
    let (byte_off, mask) = tid_bit_pos(tid, 291);
    let expected_bit = 3 * 291 + 4;
    assert_eq!(byte_off, expected_bit / 8);
    assert_eq!(mask, 1u8 << (expected_bit % 8));
    assert!(move_slot_hash(42, 7, 1023) < 1024);
    assert_eq!(
        remap_page_loc(100, 16384, 8192),
        RemapPageLoc::Resident(100)
    );
    assert_eq!(
        remap_page_loc(16384 + 8192 + 37, 16384, 8192),
        RemapPageLoc::Spill {
            file_offset: 8192,
            in_page_offset: 37,
        }
    );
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
