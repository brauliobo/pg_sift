//! Unit tests for safe Rust engines in `sift-f2-agg`.

use sift_abi::sorted::sort_dedup;
use sift_f2_agg::scope::exec::{
    BOUND_EMPTY, BOUND_FALLBACK, BOUND_OK, BT_GREATER, BT_LESS, BT_LESS_EQUAL, FoldCellsArgs, GRAIN_MONTH,
    GRAIN_QUARTER, GRAIN_YEAR, LcAggDescC, LcCellC, LcFilterDescC, ListCubeExecTable, SLC_FLT_EQ, SLC_FLT_IS_NULL,
    TopRowC, bin_band_agg_mask, bin_band_rows, bucket_end, bucket_start, eval_date_col_bound, eval_inf_bound,
    eval_tz_to_ts_dst, intersect_sorted_keys, lc_bucket_of, lc_dict_find, quarter_end, quarter_of_month,
    subset_sorted_i64, topk_month_rows_above, topk_reach_max_req, topn_merge_kway, topn_sort_rows, week_day,
};
use sift_f2_agg::scope::window_membership::{
    ScopeSpanC, SelectDimLevelArgs, bucket_months_range, check_int_fk_range, dist_window_split, map_dim_dist_days,
    map_dim_dist_months, merge_minmax, select_dim_level, union_window_spans, whole_month_range, window_to_span,
};
use sift_f2_agg::two_scope::{
    COL_CMP_EQ, COL_CMP_GE, COL_CMP_IN, COL_CMP_LE, COL_CMP_LT, DaySpan, DimFilterMatch, DimGroupRecord, DimSetSpec,
    DimTest, Inexact, SAGG_AVG, SAGG_COUNT, SAGG_MAX, SAGG_SUM, SIFT_SCOPE_DIM_DICT_NULL, SIFT_SCOPE_DIM_DICT_UNSEEN,
    SIFT_SCOPE_DIM_NULL, STWO_AGG_BIN_COUNT, STWO_AGG_ELEM_CNT_STAR, STWO_AGG_FACT_AVG, ScopeMonthWindowC,
    TwoScopeAccPlanC, TwoScopeCollectedGroup, TwoScopeDimCollector, TwoScopeDimFilter, TwoScopeGrouping, USECS_PER_DAY,
    build_one_group_acc, dim_set_match, intersect_day_spans, merge_day_spans, month_bounds_for_ent_month,
    parse_date_pred_spans, window_from_days,
};
use sift_f2_agg::unnest::exec::{
    SCMP_EQ, SCMP_GT, SCMP_LE, SCMP_NE, SIFT_ELEM_KIND_JNULL, XTestConj, XTestEngine, XTestExecPlan, XTestPart,
    active_elem_range, coalesce_active_spans_based, complement_chunk_bits, count_active_bits, drop_failed_mask,
    find_map_dict_code, mask_and_any, merge_heap_mask, or_jnull_chunk, split_heap_mask, two_stream_date_bounds,
    two_stream_trunc_unit_supported, unnest_any_parents_based, unnest_any_parents_pair_based,
};
use sift_f2_agg::unnest::two_stream_exec::{
    BOOLOID, DATEOID, DictResolveTodoArgs, INT4OID, INT8OID, build_rollup_dag, dict_resolve_todo, dict_scatter_keep,
    fill_dense_mask, gather_dict_fixed, is_outer_fixed_type, is_outer_int_type, par_arm_cap, spine_ht_insert,
    spine_ht_probe,
};
use sift_f2_cube::shape::{SIFT_SCOPE_DIMS_CAP, SIFT_SCOPE_NO_MONTH, SIFT_SCOPE_RDIMS_CAP};
use sift_vec::VEC_WORDS;

#[test]
fn a_dimension_filter_matches_the_values_of_its_set() {
    let set = DimSetSpec { vals: vec![2, 5, 10].into(), has_null: false, missing: false, empty: false };
    assert_eq!(dim_set_match(&set, false, false, 5), DimFilterMatch::Match);
    assert_eq!(dim_set_match(&set, false, false, 6), DimFilterMatch::NoMatch);
    assert_eq!(dim_set_match(&set, true, false, 6), DimFilterMatch::Match);
}

#[test]
fn the_average_of_a_group_counts_its_rows() {
    let plan = TwoScopeAccPlanC { agg_src: STWO_AGG_FACT_AVG, agg_kind: SAGG_AVG, bin_mask: 0, enum_idx: -1 };
    let group = TwoScopeCollectedGroup { cnt: 4, avg_sum_f: 12.0, ..Default::default() };
    let acc = build_one_group_acc(plan, &group);
    assert_eq!(acc.n & ((1i64 << 48) - 1), 4);
}

#[test]
fn two_scope_day_spans_and_windows() {
    let mut sp =
        [DaySpan { lo: 10, hi: 20 }, DaySpan { lo: 5, hi: 9 }, DaySpan { lo: 25, hi: 22 }, DaySpan { lo: 30, hi: 35 }];
    let n = merge_day_spans(&mut sp);
    assert_eq!(n, 2);
    assert_eq!(sp[0], DaySpan { lo: 5, hi: 20 });
    assert_eq!(sp[1], DaySpan { lo: 30, hi: 35 });

    let isect = intersect_day_spans(&sp[..n], &[DaySpan { lo: 15, hi: 32 }], 16).expect("intersect");
    assert_eq!(isect, vec![DaySpan { lo: 15, hi: 20 }, DaySpan { lo: 30, hi: 32 }]);

    let parsed = parse_date_pred_spans(COL_CMP_IN, &[10, 12, 11], i64::MIN, i64::MAX, 16).expect("parse IN");
    assert_eq!(parsed, vec![DaySpan { lo: 10, hi: 12 }]);
    assert!(parse_date_pred_spans(COL_CMP_EQ, &[i64::MIN], i64::MIN, i64::MAX, 16).is_none());

    let w = window_from_days(DaySpan { lo: 0, hi: 30 }, USECS_PER_DAY);
    assert!(w.ranged && !w.empty && w.has_lo && !w.hi_max);
    assert_eq!((w.first, w.last), (0, 0));
    assert_eq!(month_bounds_for_ent_month(&[DaySpan { lo: 0, hi: 30 }]), Some((0, 0)));
    assert_eq!(
        month_bounds_for_ent_month(&[DaySpan { lo: i64::MIN, hi: i64::MAX }]),
        Some((SIFT_SCOPE_NO_MONTH, SIFT_SCOPE_NO_MONTH))
    );
}

fn record(keys: &[i64], value: f64) -> DimGroupRecord<'_> {
    let bits = value.to_bits() as i64;
    let mut enum_sums = [0; 12];
    enum_sums[1] = 7;
    DimGroupRecord {
        keys,
        cnt: 3,
        avg_nn: 2,
        avg_sum_f: value,
        cnt_sum: 5,
        enum_sums,
        bins: Some([1, 0, 2, 0, 0]),
        minmax: Some((bits, bits)),
    }
}

fn filter(dim: usize, is_str: bool, test: DimTest) -> TwoScopeDimFilter {
    TwoScopeDimFilter { dim, is_str, test }
}

#[test]
fn two_scope_groups_and_members() {
    let filters = [filter(2, false, DimTest::Int(COL_CMP_GE, 10))];
    let grouping =
        TwoScopeGrouping { out_dims: 0b01, text_dims: 0b01, filters: &filters, period_row: 4, month_bucket: -2 };
    let slots = [0, -1, 1, -1, -1, -1, -1, -1];
    let mut found = TwoScopeDimCollector::new(grouping, 4);
    for (keys, value) in [([1, 10], 1.5), ([1, 11], -2.0), ([1, 9], 100.0), ([2, 10], 4.0)] {
        assert_eq!(found.add_record(&record(&keys, value), &slots), Ok(()));
    }
    assert_eq!(found.groups.len(), 2);
    let g = &found.groups[0];
    assert_eq!((g.period_row, g.month_bucket, g.dim_keys[0], g.dim_keys[2], g.cnt), (4, -2, 1, 0, 4));
    assert_eq!((g.avg_sum_f, g.cnt_sum, g.enum_sums[1], g.bin_n), (-0.5, 10, 14, [2, 0, 4, 0, 0]));
    assert_eq!(g.minmax, Some(((-2.0f64).to_bits() as i64, 1.5f64.to_bits() as i64)));

    let acc = |agg_src, agg_kind, bin_mask, enum_idx| {
        let acc = build_one_group_acc(TwoScopeAccPlanC { agg_src, agg_kind, bin_mask, enum_idx }, g);
        (acc.n, acc.v0)
    };
    assert_eq!(acc(STWO_AGG_FACT_AVG, SAGG_AVG, 0, -1).0 & ((1 << 48) - 1), 4);
    assert_eq!(acc(STWO_AGG_FACT_AVG, SAGG_MAX, 0, -1), (4, 1.5f64.to_bits()));
    assert_eq!(acc(STWO_AGG_ELEM_CNT_STAR, SAGG_SUM, 0, 1), (4, 14));
    assert_eq!(acc(STWO_AGG_ELEM_CNT_STAR, SAGG_SUM, 0, -1), (4, 10));
    assert_eq!(acc(STWO_AGG_BIN_COUNT, SAGG_SUM, 0b101, -1), (4, 6));
    assert_eq!(acc(STWO_AGG_BIN_COUNT, SAGG_COUNT, 0b100, -1), (4, 0));

    assert_eq!(found.probe_entity_group(&[1, 10], &slots, 1), Ok(Some(0)));
    assert_eq!(found.probe_entity_group(&[1, 11], &slots, 1), Ok(None));
    assert_eq!(found.probe_entity_group(&[2, 10], &slots, 1), Ok(Some(1)));
    assert_eq!(found.probe_entity_group(&[1, 11], &slots, 2), Ok(Some(0)));
    assert_eq!(found.probe_entity_group(&[3, 11], &slots, 2), Ok(None));
    assert_eq!(found.probe_entity_group(&[1, 9], &slots, 3), Ok(None));

    assert_eq!(found.add_record(&record(&[SIFT_SCOPE_DIM_DICT_UNSEEN, 10], 1.0), &slots), Err(Inexact));
    assert_eq!(found.add_record(&record(&[1], 1.0), &slots), Err(Inexact));
    assert_eq!(found.add_record(&record(&[1, 10], f64::INFINITY), &slots), Ok(()));
}

#[test]
fn two_scope_filters() {
    let slots = [0, -1, -1, -1, -1, -1, -1, -1];
    let kept = |is_str: bool, test: DimTest, v: i64| {
        let filters = [filter(0, is_str, test)];
        let grouping =
            TwoScopeGrouping { out_dims: 0, text_dims: 0, filters: &filters, period_row: 0, month_bucket: 0 };
        let mut found = TwoScopeDimCollector::new(grouping, 1);
        found.add_record(&record(&[v], 1.0), &slots).map(|()| !found.groups.is_empty())
    };
    let set = |vals: &[i64], missing: bool| {
        DimTest::In(DimSetSpec { vals: vals.to_vec().into(), has_null: false, missing, empty: vals.is_empty() })
    };
    for (is_str, test, v, want) in [
        (false, DimTest::Null, SIFT_SCOPE_DIM_NULL, Ok(true)),
        (false, DimTest::NotNull, SIFT_SCOPE_DIM_NULL, Ok(false)),
        (false, DimTest::Int(COL_CMP_LT, 5), SIFT_SCOPE_DIM_NULL, Ok(false)),
        (false, DimTest::Int(COL_CMP_LT, 5), 4, Ok(true)),
        (false, DimTest::Int(COL_CMP_EQ, 5), 4, Ok(false)),
        (true, DimTest::Null, SIFT_SCOPE_DIM_DICT_NULL, Ok(true)),
        (true, DimTest::Text(Some(3)), 3, Ok(true)),
        (true, DimTest::Text(Some(3)), SIFT_SCOPE_DIM_DICT_UNSEEN, Ok(false)),
        (true, DimTest::Text(None), SIFT_SCOPE_DIM_DICT_UNSEEN, Err(Inexact)),
        (true, DimTest::Text(None), SIFT_SCOPE_DIM_DICT_NULL, Ok(false)),
        (true, set(&[1, 3], false), 3, Ok(true)),
        (true, set(&[1, 3], false), 2, Ok(false)),
        (true, set(&[1, 3], true), SIFT_SCOPE_DIM_DICT_UNSEEN, Err(Inexact)),
        (true, set(&[1, 3], true), SIFT_SCOPE_DIM_DICT_NULL, Ok(false)),
        (false, set(&[], false), 3, Ok(false)),
    ] {
        assert_eq!(kept(is_str, test.clone(), v), want, "{is_str} {test:?} {v}");
    }
}

#[test]
fn scope_core_and_ext_engines() {
    assert_eq!(bin_band_rows(&[1, 2, 3, 4, 5], 6, 0x25), 1 + 3 + 6);
    assert_eq!(bin_band_agg_mask(0x3F, 0, -1, true), 0x1F);
    assert_eq!(bin_band_agg_mask(0x3F, 6, -1, false), 0x05);

    let mut v = [9, 1, 5, 1, 9, 2];
    let u = sort_dedup(&mut v);
    assert_eq!(&v[..u], &[1, 2, 5, 9]);
    assert!(subset_sorted_i64(&[1, 5], &[1, 2, 5, 9]));
    assert!(!subset_sorted_i64(&[1, 6], &[1, 2, 5, 9]));

    let (out_k, out_i) = intersect_sorted_keys(&[1, 4, 7], &[2, 4, 6, 7], true);
    assert_eq!(out_k, [4, 7]);
    assert_eq!(out_i, [1, 3]);

    assert_eq!(topk_reach_max_req(10), 2560);
    assert_eq!(topk_month_rows_above(10, 9, 100, 50, true, 0, 200), 50);

    assert_eq!(quarter_of_month(-1), -1);
    assert_eq!(quarter_of_month(3), 1);
    assert_eq!(bucket_start(GRAIN_QUARTER, 0), 0);
    assert_eq!(bucket_end(GRAIN_QUARTER, 0), quarter_end(0));
    assert_eq!(week_day(0), -5);
    assert_eq!(eval_inf_bound(true, false, BT_LESS, false).0, BOUND_EMPTY);
    assert_eq!(eval_inf_bound(false, true, BT_LESS_EQUAL, true), (BOUND_OK, i64::MAX, true));
    assert_eq!(eval_date_col_bound(true, 10, BT_GREATER), (BOUND_OK, 11 * USECS_PER_DAY));
    assert_eq!(eval_tz_to_ts_dst(100, 2, 95, 0, 10, BT_GREATER, false).0, BOUND_FALLBACK);

    // List cube table
    let offs = [0u32, 3, 6];
    let data = b"catdog";
    assert_eq!(lc_dict_find(&offs, data, b"dog"), 1);
    assert_eq!(lc_dict_find(&offs, data, b"fox"), -2);
    assert_eq!(lc_bucket_of(-1, GRAIN_YEAR), -1);
    let mut lc = ListCubeExecTable::new(2);
    let cells = [
        LcCellC {
            group_idx: 0,
            pad: [0; 3],
            month: 1,
            str_id: [1, -1, -1],
            elem_count: 4,
            val_count: [4, 0],
            val_sum: [10.0, 0.0],
            val_min: [1.0, 0.0],
            val_max: [4.0, 0.0],
        },
        LcCellC {
            group_idx: 0,
            pad: [0; 3],
            month: 2,
            str_id: [1, -1, -1],
            elem_count: 2,
            val_count: [2, 0],
            val_sum: [8.0, 0.0],
            val_min: [3.0, 0.0],
            val_max: [5.0, 0.0],
        },
    ];
    let flts = [
        LcFilterDescC { str_idx: 0, op: SLC_FLT_EQ, is_where: true, target_id: 1 },
        LcFilterDescC { str_idx: 1, op: SLC_FLT_IS_NULL, is_where: false, target_id: -1 },
    ];
    let aggs = [LcAggDescC { kind: 0, attno: 0, fclause: 0 }, LcAggDescC { kind: 2, attno: 0, fclause: 2 }];
    lc.fold_cells(FoldCellsArgs {
        scope_key: 42,
        cells: &cells,
        lc_group_idx: 0,
        ranged: false,
        first_month: 0,
        last_month: 0,
        by_key: true,
        by_month: true,
        grain: GRAIN_QUARTER,
        group_strs: &[0],
        filters: &flts,
        agg_descs: &aggs,
    });
    assert_eq!(lc.keys.len(), 1);
    assert_eq!(lc.aggs[0].cnt, 6);
    assert_eq!(lc.aggs[1].sum + lc.aggs[1].comp, 18.0);
    assert_eq!((lc.aggs[1].mn, lc.aggs[1].mx), (1.0, 5.0));

    // Top-N k-way merge with dedup
    let mut s0 = [
        TopRowC { time: 10, tie: 1, key: 1, seq: 0, ring_gidx: 1, ring_row_ord: 2, ..TopRowC::default() },
        TopRowC { time: 30, tie: 2, key: 1, seq: 1, ring_gidx: 1, ring_row_ord: 5, ..TopRowC::default() },
    ];
    let mut s1 = [
        TopRowC { time: 30, tie: 2, key: 2, seq: 0, ring_gidx: 1, ring_row_ord: 5, ..TopRowC::default() },
        TopRowC { time: 20, tie: 0, key: 2, seq: 1, ring_gidx: 2, ring_row_ord: 1, ..TopRowC::default() },
    ];
    topn_sort_rows(&mut s0, false);
    topn_sort_rows(&mut s1, false);
    let merged = topn_merge_kway(&[&s0, &s1], 3, false, true);
    assert_eq!(merged.len(), 3);
    assert_eq!(merged.iter().map(|r| r.time).collect::<Vec<_>>(), vec![30, 20, 10]);

    // Scope ext
    assert_eq!(bucket_months_range(GRAIN_YEAR, 2025), Some((300, 311)));
    let w_all = ScopeMonthWindowC::default();
    assert_eq!(window_to_span(&w_all), ScopeSpanC::ALL);
    assert_eq!(union_window_spans(&[w_all]), ScopeSpanC::ALL);
    assert!(whole_month_range(&w_all));
    let dp = dist_window_split(true, Some(&w_all), GRAIN_QUARTER, 1).expect("split");
    assert!(dp.has_whole && dp.whole_lo == 3 && dp.whole_hi == 5 && dp.nedges == 0);
    assert_eq!(map_dim_dist_months(true, Some(&w_all), GRAIN_MONTH, 7), Some((7, 7)));
    assert_eq!(map_dim_dist_days(true, None, GRAIN_MONTH, 0), Some((0, 30)));
    let mut mn = 10i64;
    let mut mx = 10i64;
    merge_minmax(&mut mn, &mut mx, 3, 25, false, false);
    assert_eq!((mn, mx), (3, 25));
    let mut m32 = [5, 1, 5, 2];
    assert_eq!(sift_abi::sorted::sort_dedup(&mut m32), 3);
    assert!(check_int_fk_range(32000, 2));
    assert!(!check_int_fk_range(40000, 2));

    let sel = select_dim_level(SelectDimLevelArgs {
        use_rollup: -1,
        dim_mask: 0b101,
        ndims: 3,
        nrollups: 1,
        rollup_nds: &[2],
        rollup_dims: &[[0, 2, 0, 0, 0, 0]; 1],
        rollup_overflow: &[false],
        dim_overflow: &[false; SIFT_SCOPE_DIMS_CAP],
    })
    .expect("rollup");
    assert!(sel.is_rollup && sel.idx == 0 && sel.nk == 2);
    assert_eq!(sel.dim_slot[0], 0);
    assert_eq!(sel.dim_slot[2], 1);
    let _ = (COL_CMP_LE, COL_CMP_LT, SIFT_SCOPE_RDIMS_CAP);
}

#[test]
fn unnest_xtest_bitmasks_and_two_stream() {
    let mut held = [0b1111u64];
    let failed = [0b0110u64];
    let raised = [0b0010u64];
    let mut bs = [0b1111u64];
    let mut heap = [0u64];
    let act = drop_failed_mask(&mut held, &failed, &raised, &mut bs, &mut heap, 4);
    assert_eq!(act, 3);
    assert_eq!(held[0], 0b1101);
    assert_eq!(bs[0], 0b1011);
    assert_eq!(heap[0], 0b0010);
    assert_eq!(count_active_bits(&bs, 4), 3);
    let mut h_out = [0u64];
    assert_eq!(split_heap_mask(&mut bs, &heap, &mut h_out, 4), 2);
    assert_eq!(merge_heap_mask(&mut bs, &h_out, 4), 3);
    assert!(mask_and_any(&mut bs, &[0b0001], 1));

    let (lo, hi) = two_stream_date_bounds(-1000, 1000, 1, 2, 0);
    assert_eq!((lo, hi), (-1000 + 68, 1000 - 68));
    assert!(two_stream_trunc_unit_supported(b"Month"));
    assert!(!two_stream_trunc_unit_supported(b"century"));
    assert_eq!(find_map_dict_code(&[5, 7, 9], &[0b111], 0, 3, 7), (true, 1));
    assert_eq!(active_elem_range(&[0b101], None, &[0, 3, 5, 9], 3), Some((0, 9)));

    // XTestConj dict & i64 + unnest_any
    let mut cj = XTestConj {
        vcol: 0,
        kcol: None,
        op: SCMP_EQ as u32,
        is_text: true,
        str_val: b"foo".to_vec(),
        i64_val: 0,
        dict_gen: 0,
        nmatch: 0,
        match_code: 0,
        lut: Vec::new(),
    };
    cj.prepare_dict(2, &[0, 3, 6], b"foobar", 7);
    assert_eq!((cj.nmatch, cj.match_code), (1, 0));
    let mut bits = [0u64; 1];
    cj.eval_dict_chunk(&[0, 1, 0], 2, None, &mut bits);
    assert_eq!(bits[0], 0b101);
    let cj_i = XTestConj {
        vcol: 0,
        kcol: None,
        op: SCMP_GT as u32,
        is_text: false,
        str_val: Vec::new(),
        i64_val: 10,
        dict_gen: 0,
        nmatch: 0,
        match_code: 0,
        lut: Vec::new(),
    };
    cj_i.eval_i64_chunk(&[5, 15, 20], None, &mut bits);
    assert_eq!(bits[0], 0b110);
    or_jnull_chunk(&[SIFT_ELEM_KIND_JNULL, 1, 0], None, &mut bits);
    assert_eq!(bits[0], 0b111);
    let _ = SCMP_NE;

    let mut spans = Vec::new();
    coalesce_active_spans_based(&[0, 2, 2, 70], 0, 3, 70, &[0b101], None, &mut spans);
    assert_eq!(spans, vec![(0, 70)]);
    let mut yes = [0u64; VEC_WORDS];
    let mut known = [0u64; VEC_WORDS];
    unnest_any_parents_based(&[0, 2, 4], 0, 2, &[0b1000], &[0b11], None, &mut yes, &mut known);
    assert_eq!((yes[0], known[0]), (0b10, 0b11));

    // Two-stream spine, rollup DAG, dict scatter & gather
    assert!(is_outer_int_type(INT4OID) && is_outer_int_type(INT8OID));
    assert!(is_outer_fixed_type(DATEOID) && is_outer_fixed_type(BOOLOID));
    let mut ht = [0u32; 16];
    let jkeys = [10i64, 20, 30, 40];
    let jval = [0b11u32, 0b11];
    spine_ht_insert(&mut ht, 15, &jkeys[0..2], jval[0], 0);
    spine_ht_insert(&mut ht, 15, &jkeys[2..4], jval[1], 1);
    assert_eq!(spine_ht_probe(&ht, 15, &jkeys, &jval, 2, &[30, 40], 0b11), 1);
    assert_eq!(spine_ht_probe(&ht, 15, &jkeys, &jval, 2, &[99, 40], 0b11), -1);

    let dag = build_rollup_dag(&[0b111, 0b011, 0b001], &[0, 0, 0]);
    assert_eq!(dag.nroots, 1);
    assert_eq!(dag.roots[0], 0);
    assert_eq!(dag.nchildren, 2);
    assert_eq!(dag.rollup_parent[1], 0);
    assert_eq!(dag.rollup_parent[2], 1);

    let mut bkeep = [0u64; 1];
    dict_scatter_keep(&[0, 1, 2, 0], None, 3, &[0b0101], 0, 4, &mut bkeep);
    assert_eq!(bkeep[0], 0b1101);

    let mut codes_out = [0u32; 3];
    let mut e0v = [0u64; VEC_WORDS];
    let mut seen = [0u8; 4];
    let mut todo = [0u32; 4];
    let (ntodo, all_ok) = dict_resolve_todo(DictResolveTodoArgs {
        eidx: &[0, 1, u32::MAX],
        codes: &[2, 2],
        valid0: None,
        dict_n: 3,
        codes_out: &mut codes_out,
        e0_valid: Some(&mut e0v),
        seen: &mut seen,
        todo: &mut todo,
    });
    assert_eq!((ntodo, all_ok), (2, false));
    assert_eq!(&todo[..2], &[2, 3]);

    let mut out_data = [0u8; 16];
    let mut out_v = [0u64; VEC_WORDS];
    let av = gather_dict_fixed(&[1, 0, 0, 0, 9, 0, 0, 0], Some(&[0b11]), &[1, 0], 4, &mut out_data, &mut out_v);
    assert!(av && out_data[0] == 9 && out_data[4] == 1);
    let mut dm = [0u64; VEC_WORDS];
    fill_dense_mask(&mut dm, 5);
    assert_eq!(dm[0], 0b1_1111);
    assert!(par_arm_cap(1_000_000, 4, 64, 512) == 512);
}

#[test]
fn xtest_dedup_and_complement_pair_nulls() {
    let make_conj = |vcol: usize, kcol: Option<usize>, op: i32, text: Option<&[u8]>, ival: i64| XTestConj {
        vcol,
        kcol,
        op: op as u32,
        is_text: text.is_some(),
        str_val: text.map_or_else(Vec::new, |s| s.to_vec()),
        i64_val: ival,
        dict_gen: 0,
        nmatch: 0,
        match_code: 0,
        lut: Vec::new(),
    };

    let mut eng = XTestEngine::new(6);
    let specs = [
        (0, make_conj(0, Some(1), SCMP_NE, Some(b"beta"), 0)),
        (0, make_conj(0, None, SCMP_EQ, Some(b"beta"), 0)),
        (0, make_conj(0, Some(1), SCMP_NE, Some(b"beta"), 0)),
        (0, make_conj(2, None, SCMP_GT, None, 10)),
        (0, make_conj(2, None, SCMP_LE, None, 10)),
        (1, make_conj(0, None, SCMP_EQ, Some(b"beta"), 0)),
    ];
    for (k, (stream, cj)) in specs.into_iter().enumerate() {
        eng.items[k].active = true;
        eng.items[k].stream = stream;
        eng.items[k].parts = vec![XTestPart { conj: vec![cj] }];
    }
    eng.nactive = 6;
    eng.finalize_plans();
    assert_eq!(eng.items[0].plan, XTestExecPlan::EvalPair(1));
    assert_eq!(eng.items[1].plan, XTestExecPlan::PairedWith(0));
    assert_eq!(eng.items[2].plan, XTestExecPlan::CopyFrom(0));
    assert_eq!(eng.items[3].plan, XTestExecPlan::EvalPair(4));
    assert_eq!(eng.items[4].plan, XTestExecPlan::PairedWith(3));
    assert_eq!(eng.items[5].plan, XTestExecPlan::EvalSolo);

    // 5 elements across 6 parents (base = 64):
    //   p0: [e0="beta"]                        -> eq=1, ne=0
    //   p1: [e1="alpha", e2="beta"]            -> eq=1, ne=1
    //   p2: [e3=missing (valid=0, kind=0)]     -> eq=0, ne=0
    //   p3: [e4=jnull   (valid=0, kind=JNULL)] -> eq=0, ne=1
    //   p4: [] (empty array)                   -> eq=0, ne=0, known=1
    //   p5: SQL NULL doc (doc_valid=0)         -> eq=0, ne=0, known=0
    let mut cj_eq = make_conj(0, None, SCMP_EQ, Some(b"beta"), 0);
    cj_eq.prepare_dict(2, &[0, 5, 9], b"alphabeta", 1);
    let codes = [1u32, 0, 1, 0, 0];
    let vvalid = [0b00111u64];
    let kinds = [0i64, 0, 0, 0, SIFT_ELEM_KIND_JNULL];
    let mut bits_eq = [0u64; 1];
    let mut bits_ne = [0u64; 1];
    cj_eq.eval_dict_chunk(&codes, 2, Some(&vvalid), &mut bits_eq);
    complement_chunk_bits(&bits_eq, codes.len(), Some(&vvalid), &mut bits_ne);
    or_jnull_chunk(&kinds, None, &mut bits_ne);
    assert_eq!(bits_eq[0], 0b00101);
    assert_eq!(bits_ne[0], 0b10010);

    let offsets = [64u32, 65, 67, 68, 69, 69, 69];
    let held = [0b11_1111u64];
    let doc_valid = [0b01_1111u64];
    let mut spans = Vec::new();
    coalesce_active_spans_based(&offsets, 64, 6, 5, &held, Some(&doc_valid), &mut spans);
    assert_eq!(spans, vec![(0, 5)]);

    let (mut yes_eq, mut yes_ne, mut known_eq, mut known_ne) =
        ([0u64; VEC_WORDS], [0u64; VEC_WORDS], [0u64; VEC_WORDS], [0u64; VEC_WORDS]);
    unnest_any_parents_pair_based(
        &offsets,
        64,
        6,
        &bits_eq,
        &bits_ne,
        &held,
        Some(&doc_valid),
        &mut yes_eq,
        &mut yes_ne,
        &mut known_eq,
        &mut known_ne,
    );
    assert_eq!(yes_eq[0], 0b00_0011);
    assert_eq!(yes_ne[0], 0b00_1010);
    assert_eq!(known_eq[0], 0b01_1111);
    assert_eq!(known_ne[0], 0b01_1111);
}
