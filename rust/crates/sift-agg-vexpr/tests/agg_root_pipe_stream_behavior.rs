//! Unit tests for safe root aggregate modules:
//! `pipe_ops`, `stream_ops`, `gpu_ops`, `dim_cache_ops`, `jsonb_check_ops`,
//! `lateral_keys_ops`, `jsonb_exact_ops`, `lateral_memo_ops`, `approx_ops`,
//! `jsonb_order_ops`, `col_scan_ops`, and `exists_raise_ops`.

use sift_agg_vexpr::approx_ops::{
    APPROX_HASH_GENERIC, APPROX_HASH_I16, APPROX_HASH_I32, APPROX_HASH_I64, APPROX_HASH_TEXT,
    APPROX_HASH_UUID, OID_DATE, OID_INT2, OID_INT4, OID_INT8, OID_TEXT, OID_UUID,
    approx_i64_uses_i32_hash, approx_sketch_eligible, approx_vec_eligible,
    classify_approx_hash_kind,
};
use sift_agg_vexpr::col_scan_ops::{
    col_scan_fetch_cost, col_scan_path_costs, col_scan_rel_eligible, index_key_pos,
};
use sift_agg_vexpr::datum_ops::{
    agg_result_vec_type, agg_type_is_generic, agg_type_is_native, agg_vec_type_of,
    bound_interval_for_cmp, bound_types_compatible, is_bound_type, next_dict_epoch,
};
use sift_agg_vexpr::dim_cache_ops::{
    DimCacheEntry, DimCacheRegistry, DimShapeId, format_multi_identity_prefix,
    format_plain_identity,
};
use sift_agg_vexpr::gpu_ops::{
    CpuGranule, GPU_MODE_OFF, GPU_MODE_ON, GpuDomain, TopkItemInput, bin_shift_base,
    build_device_topk, cmp_op_from_strategy, compare_vec_type, dedup_covered_gens, device_shape_ok,
    domain_of, in_list_domain_ok, lookup_cpu_granule, partition_covered_rows, slot_of_leaf,
    topn_forced,
};
use sift_agg_vexpr::jsonb_check_ops::{is_numeric_cast_type, jsonb_srf_want_type};
use sift_agg_vexpr::jsonb_exact_ops::{
    ConstSnap, const_is_nonzero_float_or_null, const_is_small_nonneg_int, const_is_zero,
    is_bounded_float_arith_oid, is_exact_jsonb_srf, srf_group_path_matches,
};
use sift_agg_vexpr::lateral_memo_ops::{
    DimMemoEntry, KeyedMemoEntry, LatDimPlanSnap, LatKeyedPlanSnap, LateralMemoRegistry,
};
use sift_agg_vexpr::pipe_ops::{
    JMODE_FULL_EQUI, JMODE_INNER_EQUI, JMODE_LEFT_EQUI, JMODE_RIGHT_EQUI, PIPE_JOINED_DIM,
    PIPE_SERIES_DIM, VecColRef, collect_unmatched_rows, compute_resid_below, compute_slot_layout,
    count_active, fill_active_mask, filter_by_hit, gather_pre_match_rows, lookup_vec_col,
    lookup_vec_fclause, mark_kept_extract, mask_any_active, pay_vec_type, semi_once_filter,
    semi_pass_dim,
};
use sift_agg_vexpr::stream_ops::{
    OID_FLOAT8, OID_NUMERIC, SAGG_AVG, SAGG_COUNT_STAR, SAGG_MIN, SAGG_SUM, SVEC_F64, SVEC_I32,
    SVEC_I64, SVEC_NUM64, StreamAggSpec, StreamDatumPlan, StreamSpecState, StreamValSpec,
    classify_stream_agg, compute_stream_costs, date_trunc_fixed_bin, fill_stream_batch_sel,
    plan_stream_datum, stream_is_parallel_safe, stream_result_type,
};

#[test]
fn pipe_masks_slots_and_vec_lookup() {
    let mut mask = [0u64; 16];
    fill_active_mask(&mut mask, 70);
    assert_eq!(count_active(&mask, 70), (70, true));
    assert!(mask_any_active(&mask, &mask, 70));

    let row_ids: Vec<i64> = (0..70).map(|i| (i / 2) as i64).collect();
    let mut seen = [0u64; 16];
    let (active, all) = semi_once_filter(&mut mask, 70, &row_ids, &mut seen);
    assert_eq!(active, 35);
    assert!(!all);

    let dim_rows = [10u32, 20, 30, 40];
    let mut out_match = [99u32; 4];
    mark_kept_extract(&[0b1010], &dim_rows, &mut out_match);
    assert_eq!(out_match, [0, 20, 0, 40]);

    let mut unmatched = Vec::new();
    collect_unmatched_rows(&[0b1111], 4, &[1, 0, 1, 0], &mut unmatched);
    assert_eq!(unmatched, vec![1, 3]);

    let mut fmask = [0b1111u64; 16];
    assert_eq!(
        filter_by_hit(&mut fmask, 4, &[1, 0, 1, 0], true),
        (2, false)
    );
    assert_eq!(fmask[0], 0b0101);

    let mut g_out = [0u32; 4];
    gather_pre_match_rows(
        &[0b1011],
        4,
        &[2, 0, 1, 3],
        &[100, 200, 300, 400],
        &mut g_out,
    );
    assert_eq!(g_out, [300, 100, 0, 400]);

    let layout = compute_slot_layout(3, true, &[2, 1], 2, true, false, 2);
    assert_eq!(layout.pay_slot[PIPE_SERIES_DIM], 3);
    assert_eq!(layout.pay_slot[0], 4);
    assert_eq!(layout.pay_slot[1], 6);
    assert_eq!(layout.pay_slot[PIPE_JOINED_DIM], 7);
    assert_eq!(layout.nslots, 9);
    assert_eq!(layout.stop_dim, 2);

    let rb = compute_resid_below(2, &[JMODE_INNER_EQUI, JMODE_LEFT_EQUI], &[0, 1, 2]);
    assert_eq!(&rb[..2], &[1, 2]);
    let rb_pres = compute_resid_below(2, &[JMODE_INNER_EQUI, JMODE_RIGHT_EQUI], &[0, 1]);
    assert_eq!(&rb_pres[..2], &[0, 0]);

    assert_eq!(semi_pass_dim(2, Some(JMODE_FULL_EQUI), 2), 1);
    assert_eq!(semi_pass_dim(2, Some(JMODE_INNER_EQUI), 2), 2);
    assert_eq!(pay_vec_type(false, 0), 10);
    assert_eq!(pay_vec_type(true, 3), 3);
    assert_eq!(pay_vec_type(true, 5), 7);

    assert_eq!(lookup_vec_col(2, 5, &[4, 5], &[1, 0], 1), VecColRef::Arg(1));
    assert_eq!(
        lookup_vec_col(2, 5, &[4, 5], &[1, 0], 3),
        VecColRef::Arg2(1)
    );
    assert_eq!(
        lookup_vec_col(2, 5, &[4, 5], &[1, 0], 4),
        VecColRef::XCol(0, 0)
    );
    assert_eq!(
        lookup_vec_col(2, 5, &[4, 5], &[1, 0], 6),
        VecColRef::Filter(1)
    );
    assert_eq!(lookup_vec_fclause(2, 5, &[4, 5], &[1, 0], &[1, 2], 3), 2);
    assert_eq!(lookup_vec_fclause(2, 5, &[4, 5], &[1, 0], &[1, 2], 4), 1);
    assert_eq!(lookup_vec_fclause(2, 5, &[4, 5], &[1, 0], &[1, 2], 5), 0);
}

#[test]
fn stream_spec_datum_and_costs() {
    assert_eq!(
        classify_stream_agg("count", true),
        Some(SAGG_COUNT_STAR as i32)
    );
    assert_eq!(classify_stream_agg("sum", false), Some(SAGG_SUM as i32));
    assert_eq!(classify_stream_agg("bogus", false), None);

    assert_eq!(
        stream_result_type(SAGG_SUM as i32, OID_INT4, SVEC_I32),
        OID_INT8
    );
    assert_eq!(
        stream_result_type(SAGG_SUM as i32, OID_INT8, SVEC_I64),
        OID_NUMERIC
    );
    assert_eq!(
        stream_result_type(SAGG_AVG as i32, OID_FLOAT8, SVEC_F64),
        OID_FLOAT8
    );
    assert_eq!(
        stream_result_type(SAGG_SUM as i32, OID_NUMERIC, SVEC_NUM64),
        OID_NUMERIC
    );
    assert_eq!(date_trunc_fixed_bin("hour"), Some((3_600_000_000, 0)));
    assert_eq!(date_trunc_fixed_bin("month"), None);

    let mut st = StreamSpecState::default();
    assert!(st.add_key(0, SVEC_I32, OID_INT4, None));
    assert!(st.add_key(1, SVEC_I64, 1114, Some((60_000_000, 0))));
    assert!(st.bins_valid());
    assert!(st.add_agg_count_star(OID_INT8, 0, -1));
    assert!(st.add_agg_unary(SAGG_SUM as i32, OID_FLOAT8, 2, SVEC_F64, OID_FLOAT8, 0, 0));
    assert!(st.add_agg_unary(SAGG_AVG as i32, OID_FLOAT8, 2, SVEC_F64, OID_FLOAT8, 0, 0));
    assert_eq!(st.vals.len(), 1);
    assert_eq!(st.aggs.len(), 3);

    assert_eq!(
        plan_stream_datum(
            SAGG_SUM as i32,
            OID_FLOAT8,
            true,
            true,
            10,
            5,
            0,
            0,
            0,
            0,
            0,
            12.5,
            false,
            1.0,
            5.0
        ),
        StreamDatumPlan::Float8(12.5)
    );
    assert_eq!(
        plan_stream_datum(
            SAGG_SUM as i32,
            OID_FLOAT8,
            true,
            true,
            10,
            5,
            0,
            0,
            0,
            0,
            0,
            0.0,
            true,
            1.0,
            5.0
        ),
        StreamDatumPlan::OverflowFloat8
    );
    assert_eq!(
        plan_stream_datum(
            SAGG_SUM as i32,
            OID_INT8,
            false,
            true,
            10,
            5,
            0,
            5,
            1,
            0,
            0,
            0.0,
            false,
            0.0,
            0.0
        ),
        StreamDatumPlan::OverflowBigint
    );
    assert_eq!(
        plan_stream_datum(
            SAGG_MIN as i32,
            OID_NUMERIC,
            false,
            true,
            10,
            3,
            2,
            0,
            0,
            10,
            20,
            0.0,
            false,
            0.0,
            0.0
        ),
        StreamDatumPlan::NumericMinMax(10)
    );

    let mut dst = [0u64; 16];
    assert_eq!(fill_stream_batch_sel(&mut dst, None, 10), (10, true));
    let (startup, total) = compute_stream_costs(1000.0, 2000.0, 0.01, 5.0, 0.0025, 0.01);
    assert!(startup > 0.0 && total > startup);

    let aggs = [StreamAggSpec {
        kind: SAGG_SUM as i32,
        restype: OID_FLOAT8,
        val: 0,
    }];
    let vals = [StreamValSpec {
        slot: 2,
        filter: -1,
        typid: OID_FLOAT8,
        scale: 0,
        is_f64: true,
    }];
    assert!(!stream_is_parallel_safe(true, true, &aggs, &vals));
    assert!(stream_is_parallel_safe(true, false, &aggs, &vals));
}

#[test]
fn gpu_dim_cache_and_lateral_memo_registries() {
    assert_eq!(domain_of(OID_INT4), GpuDomain::Int);
    assert_eq!(cmp_op_from_strategy(3, 0), 0);
    assert_eq!(cmp_op_from_strategy(0, 3), 1);
    assert_eq!(compare_vec_type(OID_INT4, OID_INT8, 2), Some(SVEC_I64));
    assert!(in_list_domain_ok(OID_INT4, OID_INT8, 0));
    assert!(!in_list_domain_ok(OID_FLOAT8, OID_FLOAT8, 0));
    assert!(device_shape_ok(
        GPU_MODE_ON,
        0,
        false,
        0,
        0,
        1,
        false,
        true,
        true
    ));
    assert!(!device_shape_ok(
        GPU_MODE_OFF,
        0,
        false,
        0,
        0,
        1,
        false,
        true,
        true
    ));
    assert!(topn_forced(GPU_MODE_ON, 1, false, OID_INT8));
    assert!(bin_shift_base(false, 60_000_000, 0).is_some());
    assert!(bin_shift_base(true, 60_000_000, 0).is_none());

    let mut leaves = [-1i32; 4];
    let mut ncols = 0usize;
    assert_eq!(slot_of_leaf(&mut leaves, &mut ncols, 5), Some(0));
    assert_eq!(slot_of_leaf(&mut leaves, &mut ncols, 5), Some(0));
    assert_eq!(slot_of_leaf(&mut leaves, &mut ncols, 9), Some(1));

    let tk = build_device_topk(
        false,
        10,
        1,
        1,
        1,
        &[TopkItemInput {
            pos: 1,
            agg_kind: 0,
            key_is_text: false,
            collid_valid_c: false,
            ordering_ok: true,
            cmptype: 5,
            nulls_first: false,
        }],
    );
    assert_eq!(tk.k, 10);
    assert_eq!(tk.ncomp, 1);
    assert!(tk.cover);

    let mut gens = vec![5, 2, 5, 1, 2];
    dedup_covered_gens(&mut gens);
    assert_eq!(gens, vec![1, 2, 5]);

    let (skip, partial) = partition_covered_rows(vec![
        CpuGranule {
            gen_id: 2,
            granule: 1,
            mask_ptr: 0x1000,
        },
        CpuGranule {
            gen_id: 2,
            granule: 0,
            mask_ptr: 0,
        },
        CpuGranule {
            gen_id: 1,
            granule: 0,
            mask_ptr: 0,
        },
    ]);
    assert_eq!(skip, vec![1]);
    assert_eq!(lookup_cpu_granule(&partial, 2, 0), Some(0));
    assert_eq!(lookup_cpu_granule(&partial, 2, 1), Some(0x1000));
    assert_eq!(lookup_cpu_granule(&partial, 1, 0), None);

    // DimCacheRegistry lifecycle
    let mut reg = DimCacheRegistry::new();
    reg.publish(DimCacheEntry {
        ent_ptr: 0x10,
        cx_ptr: 0x100,
        key: "k1".into(),
        used: 1,
        pins: 0,
        dead: false,
        stale: false,
        hashes: vec![(42, 43)],
    });
    assert_eq!(reg.find_live("k1"), Some(0x10));
    assert_eq!(reg.pin(0x10, 5), Some(1));
    assert_eq!(reg.oldest_unpinned_used(), u64::MAX);
    let (dead, drops) = reg.retire_by_key("k1");
    assert_eq!(dead, vec![0x10]);
    assert!(drops.is_empty());
    assert_eq!(reg.unpin(0x10, true, 6), (Some(0x100), 0));
    assert!(reg.is_empty());

    let sh = DimShapeId {
        mode: 1,
        nkeys: 1,
        npay: 1,
        ..DimShapeId::default()
    };
    assert!(
        format_plain_identity(1, 2, 3, &sh, &[(0, "v1")], &[(1, 8, "v2")], "f")
            .starts_with("1:2:3:1:1:1:")
    );
    assert!(
        format_multi_identity_prefix(2, &sh, &[(0, 1)], &[(1, 8, 2)]).starts_with("m:2:1:1:1:")
    );

    // LateralMemoRegistry lifecycle
    let mut lm = LateralMemoRegistry::new();
    lm.push_dim(
        0xA,
        0xB,
        DimMemoEntry {
            dq: 1,
            ix_oid: 2,
            attrs: 3,
            unread: false,
            ranked: false,
            ok: true,
            plan: LatDimPlanSnap { sub: 4, subpath: 5 },
        },
    );
    lm.push_keyed(
        0xA,
        0xB,
        KeyedMemoEntry {
            kq: 10,
            attrs: 11,
            cte_roots: vec![12],
            ok: true,
            plan: LatKeyedPlanSnap {
                planned: 13,
                final_path: 14,
                outerjoinpath: 15,
                run_cost: 2.5,
            },
        },
    );
    assert_eq!(lm.dims_of(0xA).len(), 1);
    assert_eq!(lm.keyed_of(0xA).len(), 1);
    lm.note_dim_plan();
    lm.note_keyed_hit();
    assert_eq!(lm.take_stats(true), (1, 0, 0, 1));
    assert_eq!(lm.take_stats(false), (0, 0, 0, 0));
    lm.remove_glob(0xA);
    assert!(lm.dims_of(0xA).is_empty());
}

#[test]
fn jsonb_approx_and_col_scan_helpers() {
    assert_eq!(jsonb_srf_want_type(3219), Some("array"));
    assert_eq!(jsonb_srf_want_type(3208), Some("object"));
    assert_eq!(jsonb_srf_want_type(1234), None);
    assert!(is_numeric_cast_type(OID_FLOAT8));
    assert!(!is_numeric_cast_type(OID_INT4));

    assert!(is_exact_jsonb_srf(3491));
    assert!(is_bounded_float_arith_oid(218));
    assert!(srf_group_path_matches("doc.*", None));
    assert!(srf_group_path_matches("doc.items[]", Some("items")));
    assert!(!srf_group_path_matches("doc.other[]", Some("items")));
    assert!(const_is_zero(&ConstSnap {
        is_null: false,
        typid: OID_INT4,
        int_val: 0,
        f64_val: 0.0,
        is_empty_text_array: false
    }));
    assert!(const_is_small_nonneg_int(&ConstSnap {
        is_null: false,
        typid: OID_INT8,
        int_val: 42,
        f64_val: 0.0,
        is_empty_text_array: false
    }));
    assert!(!const_is_nonzero_float_or_null(&ConstSnap {
        is_null: false,
        typid: OID_FLOAT8,
        int_val: 0,
        f64_val: 0.0,
        is_empty_text_array: false
    }));

    assert_eq!(classify_approx_hash_kind(OID_INT2, true), APPROX_HASH_I16);
    assert_eq!(classify_approx_hash_kind(OID_DATE, true), APPROX_HASH_I32);
    assert_eq!(classify_approx_hash_kind(OID_INT8, true), APPROX_HASH_I64);
    assert_eq!(classify_approx_hash_kind(OID_TEXT, true), APPROX_HASH_TEXT);
    assert_eq!(
        classify_approx_hash_kind(OID_TEXT, false),
        APPROX_HASH_GENERIC
    );
    assert_eq!(classify_approx_hash_kind(OID_UUID, true), APPROX_HASH_UUID);
    assert!(approx_i64_uses_i32_hash(OID_DATE));
    assert!(!approx_i64_uses_i32_hash(OID_INT8));
    assert!(approx_sketch_eligible(
        16, 0, 0, 0, 0, 0, 1, false, false, true, true, true
    ));
    assert!(approx_vec_eligible(
        true, false, 1, true, false, OID_INT4, true
    ));

    assert!(col_scan_rel_eligible(
        true, true, true, false, true, true, true, false, false, false, true, false
    ));
    assert_eq!(index_key_pos(&[3, 1, 7], 7), Some(2));
    assert_eq!(index_key_pos(&[3, 1, 7], 0), None);
    let fc = col_scan_fetch_cost(100.0, 50.0, 0.1, 0.5, 4.0, 0.0025);
    let (st, tot) = col_scan_path_costs(
        false, 1.0, 20.0, 0.0, 0.01, 0.0, 0.0025, 0.01, 50.0, 100.0, fc,
    );
    assert!(tot > st && fc > 0.0);

    assert!(agg_type_is_native(OID_INT4, 1));
    assert!(!agg_type_is_native(OID_NUMERIC, 2));
    assert!(agg_type_is_generic(OID_NUMERIC, 2));
    assert_eq!(agg_vec_type_of(OID_INT4, 1), 1);
    assert_eq!(agg_vec_type_of(OID_NUMERIC, 2), 10);
    assert_eq!(agg_result_vec_type(3), 3);
    assert_eq!(next_dict_epoch(u32::MAX), (1, true));
    assert!(is_bound_type(OID_INT4));
    assert!(bound_types_compatible(OID_INT4, OID_INT8));
    assert_eq!(
        bound_interval_for_cmp(2, true, 10),
        Some((true, 11, false, 0))
    );
    assert_eq!(bound_interval_for_cmp(2, false, i64::MIN), None);
}
