//! Unit tests for safe root aggregate modules:
//! `pipe_ops`, `stream_ops`, `gpu_ops`, `dim_cache_ops`, `jsonb_check_ops`,
//! `lateral_keys_ops`, `jsonb_exact_ops`, `lateral_memo_ops`, `approx_ops`,
//! `jsonb_order_ops`, `col_scan_ops`, and `exists_raise_ops`.

use sift_agg_vexpr::approx::APPROX_HASH_GENERIC;
use sift_agg_vexpr::approx::APPROX_HASH_I16;
use sift_agg_vexpr::approx::APPROX_HASH_I32;
use sift_agg_vexpr::approx::APPROX_HASH_I64;
use sift_agg_vexpr::approx::APPROX_HASH_TEXT;
use sift_agg_vexpr::approx::APPROX_HASH_UUID;
use sift_agg_vexpr::approx::OID_DATE;
use sift_agg_vexpr::approx::OID_INT2;
use sift_agg_vexpr::approx::OID_INT4;
use sift_agg_vexpr::approx::OID_INT8;
use sift_agg_vexpr::approx::OID_TEXT;
use sift_agg_vexpr::approx::OID_UUID;
use sift_agg_vexpr::approx::approx_i64_uses_i32_hash;
use sift_agg_vexpr::approx::approx_vec_eligible;
use sift_agg_vexpr::approx::classify_approx_hash_kind;
use sift_agg_vexpr::approx::{ApproxSketchEligibleArgs, approx_sketch_eligible};
use sift_agg_vexpr::col_scan::col_scan_fetch_cost;
use sift_agg_vexpr::col_scan::{ColScanPathCostsArgs, col_scan_path_costs};
use sift_agg_vexpr::col_scan::{ColScanRelEligibleArgs, col_scan_rel_eligible};
use sift_agg_vexpr::datum::agg_result_vec_type;
use sift_agg_vexpr::datum::agg_type_is_generic;
use sift_agg_vexpr::datum::agg_type_is_native;
use sift_agg_vexpr::datum::agg_vec_type_of;
use sift_agg_vexpr::datum::bound_interval_for_cmp;
use sift_agg_vexpr::datum::bound_types_compatible;
use sift_agg_vexpr::datum::is_bound_type;
use sift_agg_vexpr::datum::next_dict_epoch;
use sift_agg_vexpr::dim_cache::DimCacheEntry;
use sift_agg_vexpr::dim_cache::DimCacheRegistry;
use sift_agg_vexpr::dim_cache::DimShapeId;
use sift_agg_vexpr::dim_cache::format_multi_identity_prefix;
use sift_agg_vexpr::dim_cache::format_plain_identity;
use sift_agg_vexpr::gpu::CpuGranule;
use sift_agg_vexpr::gpu::GPU_MODE_OFF;
use sift_agg_vexpr::gpu::GPU_MODE_ON;
use sift_agg_vexpr::gpu::GpuDomain;
use sift_agg_vexpr::gpu::TopkItemInput;
use sift_agg_vexpr::gpu::bin_shift_base;
use sift_agg_vexpr::gpu::build_device_topk;
use sift_agg_vexpr::gpu::cmp_op_from_strategy;
use sift_agg_vexpr::gpu::compare_vec_type;
use sift_agg_vexpr::gpu::dedup_covered_gens;
use sift_agg_vexpr::gpu::domain_of;
use sift_agg_vexpr::gpu::in_list_domain_ok;
use sift_agg_vexpr::gpu::lookup_cpu_granule;
use sift_agg_vexpr::gpu::partition_covered_rows;
use sift_agg_vexpr::gpu::slot_of_leaf;
use sift_agg_vexpr::gpu::topn_forced;
use sift_agg_vexpr::gpu::{DeviceShapeOkArgs, device_shape_ok};
use sift_agg_vexpr::jsonb_check::is_numeric_cast_type;
use sift_agg_vexpr::jsonb_check::jsonb_srf_want_type;
use sift_agg_vexpr::jsonb_exact::ConstSnap;
use sift_agg_vexpr::jsonb_exact::const_is_nonzero_float_or_null;
use sift_agg_vexpr::jsonb_exact::const_is_small_nonneg_int;
use sift_agg_vexpr::jsonb_exact::const_is_zero;
use sift_agg_vexpr::jsonb_exact::is_bounded_float_arith_oid;
use sift_agg_vexpr::jsonb_exact::is_exact_jsonb_srf;
use sift_agg_vexpr::jsonb_exact::srf_group_path_matches;
use sift_agg_vexpr::lateral_memo::DimMemoEntry;
use sift_agg_vexpr::lateral_memo::KeyedMemoEntry;
use sift_agg_vexpr::lateral_memo::LatDimPlanSnap;
use sift_agg_vexpr::lateral_memo::LatKeyedPlanSnap;
use sift_agg_vexpr::lateral_memo::LateralMemoRegistry;
use sift_agg_vexpr::pipe::JMODE_FULL_EQUI;
use sift_agg_vexpr::pipe::JMODE_INNER_EQUI;
use sift_agg_vexpr::pipe::JMODE_LEFT_EQUI;
use sift_agg_vexpr::pipe::JMODE_RIGHT_EQUI;
use sift_agg_vexpr::pipe::PIPE_JOINED_DIM;
use sift_agg_vexpr::pipe::PIPE_SERIES_DIM;
use sift_agg_vexpr::pipe::collect_unmatched_rows;
use sift_agg_vexpr::pipe::compute_resid_below;
use sift_agg_vexpr::pipe::compute_slot_layout;
use sift_agg_vexpr::pipe::count_active;
use sift_agg_vexpr::pipe::fill_active_mask;
use sift_agg_vexpr::pipe::filter_by_hit;
use sift_agg_vexpr::pipe::gather_pre_match_rows;
use sift_agg_vexpr::pipe::mark_kept_extract;
use sift_agg_vexpr::pipe::mask_any_active;
use sift_agg_vexpr::pipe::pay_vec_type;
use sift_agg_vexpr::pipe::semi_once_filter;
use sift_agg_vexpr::pipe::semi_pass_dim;
use sift_agg_vexpr::stream::OID_FLOAT8;
use sift_agg_vexpr::stream::OID_NUMERIC;
use sift_agg_vexpr::stream::SAGG_AVG;
use sift_agg_vexpr::stream::SAGG_COUNT_STAR;
use sift_agg_vexpr::stream::SAGG_MIN;
use sift_agg_vexpr::stream::SAGG_SUM;
use sift_agg_vexpr::stream::SVEC_F64;
use sift_agg_vexpr::stream::SVEC_I32;
use sift_agg_vexpr::stream::SVEC_I64;
use sift_agg_vexpr::stream::SVEC_NUM64;
use sift_agg_vexpr::stream::StreamAggSpec;
use sift_agg_vexpr::stream::StreamDatumPlan;
use sift_agg_vexpr::stream::StreamSpecState;
use sift_agg_vexpr::stream::StreamValSpec;
use sift_agg_vexpr::stream::classify_stream_agg;
use sift_agg_vexpr::stream::compute_stream_costs;
use sift_agg_vexpr::stream::date_trunc_fixed_bin;
use sift_agg_vexpr::stream::fill_stream_batch_sel;
use sift_agg_vexpr::stream::stream_is_parallel_safe;
use sift_agg_vexpr::stream::stream_result_type;
use sift_agg_vexpr::stream::{PlanStreamDatumArgs, plan_stream_datum};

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
        plan_stream_datum(PlanStreamDatumArgs {
            kind: SAGG_SUM as i32,
            restype: OID_FLOAT8,
            is_f64: true,
            has_val: true,
            group_rows: 10,
            v_n: 5,
            v_n_nan: 0,
            v_sum_lo: 0,
            v_sum_hi: 0,
            v_min: 0,
            v_max: 0,
            v_fsum: 12.5,
            v_fsum_overflow: false,
            v_fmin: 1.0,
            v_fmax: 5.0
        }),
        StreamDatumPlan::Float8(12.5)
    );
    assert_eq!(
        plan_stream_datum(PlanStreamDatumArgs {
            kind: SAGG_SUM as i32,
            restype: OID_FLOAT8,
            is_f64: true,
            has_val: true,
            group_rows: 10,
            v_n: 5,
            v_n_nan: 0,
            v_sum_lo: 0,
            v_sum_hi: 0,
            v_min: 0,
            v_max: 0,
            v_fsum: 0.0,
            v_fsum_overflow: true,
            v_fmin: 1.0,
            v_fmax: 5.0
        }),
        StreamDatumPlan::OverflowFloat8
    );
    assert_eq!(
        plan_stream_datum(PlanStreamDatumArgs {
            kind: SAGG_SUM as i32,
            restype: OID_INT8,
            is_f64: false,
            has_val: true,
            group_rows: 10,
            v_n: 5,
            v_n_nan: 0,
            v_sum_lo: 5,
            v_sum_hi: 1,
            v_min: 0,
            v_max: 0,
            v_fsum: 0.0,
            v_fsum_overflow: false,
            v_fmin: 0.0,
            v_fmax: 0.0
        }),
        StreamDatumPlan::OverflowBigint
    );
    assert_eq!(
        plan_stream_datum(PlanStreamDatumArgs {
            kind: SAGG_MIN as i32,
            restype: OID_NUMERIC,
            is_f64: false,
            has_val: true,
            group_rows: 10,
            v_n: 3,
            v_n_nan: 2,
            v_sum_lo: 0,
            v_sum_hi: 0,
            v_min: 10,
            v_max: 20,
            v_fsum: 0.0,
            v_fsum_overflow: false,
            v_fmin: 0.0,
            v_fmax: 0.0
        }),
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
    assert!(device_shape_ok(DeviceShapeOkArgs {
        gpu_mode: GPU_MODE_ON,
        nderive: 0,
        has_vqual: false,
        nsets: 0,
        nfuncs: 0,
        naggs: 1,
        has_jsonqual: false,
        all_keys_plain: true,
        all_aggs_plain: true
    }));
    assert!(!device_shape_ok(DeviceShapeOkArgs {
        gpu_mode: GPU_MODE_OFF,
        nderive: 0,
        has_vqual: false,
        nsets: 0,
        nfuncs: 0,
        naggs: 1,
        has_jsonqual: false,
        all_keys_plain: true,
        all_aggs_plain: true
    }));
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
