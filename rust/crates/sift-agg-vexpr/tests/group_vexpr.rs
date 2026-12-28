//! Unit tests for safe Rust modules in `sift-agg-vexpr`:
//! `explain`, `dim_cache_keyed`, `group_ops`, `vexpr_plan`, and `exec_ops`.

use sift_agg_vexpr::dim_cache_keyed::{
    ApplyScopeInstallArgs, BuildScopeKeyArgs, CanPublishShmArgs, ConnStamp, KEYED_INLINE_CAP,
    KEYED_SCOPE_SETS, KEYED_SCOPE_WAYS, KeyedLocalCache, RelLoc, ScopeAttrDesc, ScopeSlot,
    ScopeUpsertPlan, apply_scope_install, build_scope_key, can_publish_shm, find_scope,
    is_custom_type_oid, pack_shm_probe_val, plan_scope_upsert, probe_key_hash,
    unpack_shm_probe_val,
};
use sift_agg_vexpr::exec::FoldStatsInput;
use sift_agg_vexpr::exec::MIN_ARM_BUDGET;
use sift_agg_vexpr::exec::arm_budget_share;
use sift_agg_vexpr::exec::compute_stat_deltas;
use sift_agg_vexpr::exec::effective_group_topk;
use sift_agg_vexpr::exec::exec_source_count;
use sift_agg_vexpr::exec::fusable_source_ok;
use sift_agg_vexpr::exec::partition_fused_arms;
use sift_agg_vexpr::exec::rank_star_arms;
use sift_agg_vexpr::exec::rows_skip_for_spec;
use sift_agg_vexpr::exec::{AggFusableOkArgs, agg_fusable_ok};
use sift_agg_vexpr::explain::{
    ExplainFlags, ExplainOp, ExplainStats, build_explain_ops, build_heap_checks_ops,
    explain_join_tag, explain_parallel_strategy, format_grouping_sets_text, format_size_text,
    format_topn_key_label, pct_of,
};
use sift_agg_vexpr::group::AGGW_NAN;
use sift_agg_vexpr::group::Acc;
use sift_agg_vexpr::group::AccOp;
use sift_agg_vexpr::group::FoldErr;
use sift_agg_vexpr::group::SAGG_AVG;
use sift_agg_vexpr::group::SAGG_COUNT;
use sift_agg_vexpr::group::SAGG_COUNT_STAR;
use sift_agg_vexpr::group::SAGG_MAX;
use sift_agg_vexpr::group::SAGG_MIN;
use sift_agg_vexpr::group::SAGG_SUM;
use sift_agg_vexpr::group::acc_combine;
use sift_agg_vexpr::group::acc_f64;
use sift_agg_vexpr::group::acc_set_f64;
use sift_agg_vexpr::group::acc_wide_add_i64;
use sift_agg_vexpr::group::acc_wide_add_i128;
use sift_agg_vexpr::group::acc_wide_add_i256;
use sift_agg_vexpr::group::acc_wide_combine;
use sift_agg_vexpr::group::all_keys_mask;
use sift_agg_vexpr::group::argacc_merge;
use sift_agg_vexpr::group::argacc_offer;
use sift_agg_vexpr::group::classify_acc_op;
use sift_agg_vexpr::group::count_nan_rows;
use sift_agg_vexpr::group::f8_add_checked;
use sift_agg_vexpr::group::f8_cmp;
use sift_agg_vexpr::group::f8_takes;
use sift_agg_vexpr::group::fold_nan;
use sift_agg_vexpr::group::fsum_add;
use sift_agg_vexpr::group::fsum_combine;
use sift_agg_vexpr::group::ord_u64_of_f64;
use sift_agg_vexpr::group::ord_u64_of_i64;
use sift_agg_vexpr::group::plan_code_epoch;
use sift_agg_vexpr::group::plan_wide_chunk;
use sift_agg_vexpr::group::presize_target;
use sift_agg_vexpr::group::row_is_valid;
use sift_agg_vexpr::group::spec_count_only;
use sift_agg_vexpr::group::wide_slice_cap;
use sift_agg_vexpr::vexpr_plan::{
    BinaryPlan, FuncPlan, SPK_F64, SPK_INT, SPK_NUM, SPK_WIDE, SVEC_DATUM, SVEC_F64, SVEC_I32,
    SVEC_I64, SVEC_NUM64, SVEC_NUM128, SVX_ADD, SVX_DATE_TRUNC, SVX_EXTRACT, SVX_MOD,
    VEXPR_FLAG_FLOAT4, VEXPR_FLAG_INT2, VexprDomain, cmp_op_of, decode_const_datum, domain_of,
    f4_bits_to_f64, input_attno, input_col, plan_any_set, plan_binary, plan_calendar, plan_func,
    plan_unary_neg, plan_value_vec, pow10_for_scale, prep_filter_mask,
};
use sift_vec::VEC_WORDS;

#[test]
fn explain_helpers_and_full_render() {
    assert_eq!(explain_join_tag(2), " (left)");
    assert_eq!(explain_join_tag(12), " (left)");
    assert_eq!(explain_join_tag(3), " (semi)");
    assert_eq!(explain_join_tag(4), " (anti)");
    assert_eq!(explain_join_tag(6), " (preserved)");
    assert_eq!(explain_join_tag(7), " (full)");
    assert_eq!(explain_join_tag(11), " (unmatched)");
    assert_eq!(explain_join_tag(1), "");

    assert_eq!(explain_parallel_strategy(0), Some("Serial execution"));
    assert_eq!(
        explain_parallel_strategy(1),
        Some("Partial aggregation and merge")
    );
    assert_eq!(explain_parallel_strategy(4), Some("Local Top-N and merge"));
    assert_eq!(explain_parallel_strategy(99), None);

    assert_eq!(format_size_text(512), "512 bytes");
    assert_eq!(format_size_text(2048), "2 kB");
    assert_eq!(format_size_text(2 * 1024 * 1024), "2.0 MB");
    assert_eq!(pct_of(1, 4), 25.0);
    assert_eq!(pct_of(1, 0), 0.0);

    assert_eq!(
        format_grouping_sets_text(&["a", "b"], &[0b11, 0b01, 0]),
        "(a, b), (a), ()"
    );
    assert_eq!(
        format_topn_key_label("col", Some("\"C\""), true, false),
        "col COLLATE \"C\" DESC NULLS LAST"
    );
    assert_eq!(format_topn_key_label("col", None, false, false), "col");

    let why = [0, 2, 0, 5, 0, 1];
    let hc_text = build_heap_checks_ops(true, 10, 3, &why);
    assert_eq!(
        hc_text,
        vec![ExplainOp::PropText {
            prop: "Heap Checks".to_owned(),
            val: "10 heap blocks, 3 dead; not_all_visible_vm=2, vm_fence_failed=5, col_delta=1"
                .to_owned()
        }]
    );
    let hc_json = build_heap_checks_ops(false, 10, 3, &why);
    assert_eq!(hc_json.len(), 7);

    let st = ExplainStats {
        parts_scanned: 2,
        l0_slabs_read: 1,
        cov_direct: 4,
        cov_reason: "dirty",
        has_planned_preagg: true,
        planned_preagg_name: Some("idx_p"),
        actual_preagg_cube: 3,
        actual_preagg_cube_set: true,
        global_rollups_used: 1,
        grans_scanned: 5,
        grans_pruned_zone: 2,
        grans_pruned_bloom: 1,
        src_filters: 2,
        point_rows: 7,
        sip_probes: 100,
        sip_passed: 25,
        sip_bytes: 4096,
        bm25_hits: 9,
        scope_l2_hits: 1,
        heap_vet_rows: 4,
        heap_vet_blocks: 2,
        heap_rows_dead: 1,
        heap_vet_why: why,
        cfilt_grans_total: 10,
        cfilt_grans_hit: 8,
        cfilt_dict: 5,
        cfilt_rle: 3,
        group_mode: Some("compact"),
        par_ran: true,
        par_strategy: Some("Partial aggregation and merge"),
        aio_batches: 1,
        aio_blocks: 4,
        peak_mem_bytes: 2048,
        budget_mem_bytes: 2 * 1024 * 1024,
        spill_count: 1,
        spill_bytes: 1024,
        spill_partitions: 2,
        mem_comp_peak: [1024, 0, 2048, 0, 0, 0],
        bytes_compressed: 500,
        bytes_decoded: 4096,
        cache_hits: [1, 2, 3, 4],
        cache_misses: [0, 1, 0, 2],
        fallback_reason: Some("spill"),
        dict_shared_hits: 3,
        dict_shared_misses: 1,
        dim_probes: 12,
        ..ExplainStats::default()
    };
    let text_ops = build_explain_ops(
        ExplainFlags {
            is_text: true,
            verbose: true,
            sift_wanted: true,
        },
        &st,
        "avx2",
        2,
        2,
    );
    assert!(
        matches!(text_ops.first(), Some(ExplainOp::OpenGroup { label, .. }) if label == "Sift")
    );
    assert!(
        matches!(text_ops.last(), Some(ExplainOp::CloseGroup { label, .. }) if label == "Sift")
    );
    assert!(text_ops.iter().any(|op| matches!(
        op,
        ExplainOp::PropText { prop, val } if prop == "Scope Work" && val.contains("4 rows checked against heap (2 heap blocks, 1 dead;")
    )));

    let json_ops = build_explain_ops(
        ExplainFlags {
            is_text: false,
            verbose: true,
            sift_wanted: true,
        },
        &st,
        "avx2",
        2,
        2,
    );
    assert!(json_ops.len() > text_ops.len());
}

#[test]
fn dim_cache_keyed_scope_lru_and_local_cache() {
    let attrs = [ScopeAttrDesc {
        atttypid: 23,
        atttypmod: -1,
        attcollation: 0,
        attnotnull: true,
        ..ScopeAttrDesc::default()
    }];
    let loc = RelLoc {
        spc_oid: 1663,
        db_oid: 5,
        rel_number: 42,
    };
    let (skey, set_idx) = build_scope_key(BuildScopeKeyArgs {
        h1: 11,
        h2: 22,
        natts: 1,
        tdtypeid: 2249,
        tdtypmod: -1,
        num_defval: 0,
        attrs: &attrs,
        heap_loc: loc,
        btree_loc: loc,
        index_loc: loc,
    });
    assert!((set_idx as usize) < KEYED_SCOPE_SETS);
    assert_ne!(probe_key_hash(1, 10, 20), probe_key_hash(2, 10, 20));

    let mut ways = [ScopeSlot::default(); KEYED_SCOPE_WAYS];
    assert!(find_scope(&ways, &skey, 1, 1, true).is_none());

    let stamp = ConnStamp {
        lineage: 7,
        xmin: 100,
        reserved: 2,
    };
    match plan_scope_upsert(&ways, &skey, 1, 1, true, 0) {
        ScopeUpsertPlan::Install { way, replace_key } => {
            assert!(replace_key);
            apply_scope_install(ApplyScopeInstallArgs {
                slot: &mut ways[way],
                skey,
                replace_key: true,
                new_gen: 10,
                cur_expr: 1,
                cur_type: 1,
                stamp,
                tick: 1,
            });
        }
        other => panic!("unexpected plan: {other:?}"),
    }
    assert_eq!(find_scope(&ways, &skey, 1, 1, true), Some((10, stamp)));
    assert_eq!(find_scope(&ways, &skey, 1, 2, false), Some((10, stamp)));
    assert_eq!(find_scope(&ways, &skey, 1, 2, true), None);

    // Concurrent race detection when stale_gen != current gen
    assert_eq!(
        plan_scope_upsert(&ways, &skey, 1, 1, true, 9),
        ScopeUpsertPlan::CheckRaced {
            raced_gen: 10,
            raced_stamp: stamp
        }
    );
    // When stale_gen matches, overwrite in-place
    assert!(matches!(
        plan_scope_upsert(&ways, &skey, 1, 1, true, 10),
        ScopeUpsertPlan::Install {
            replace_key: false,
            ..
        }
    ));

    assert!(!is_custom_type_oid(23));
    assert!(is_custom_type_oid(2249));
    assert!(is_custom_type_oid(2287));
    assert!(is_custom_type_oid(20000));

    let mut buf = [0u8; KEYED_INLINE_CAP];
    let (kl, rl, hr) = pack_shm_probe_val(b"key1", Some(b"rowdata"), &mut buf).unwrap();
    assert_eq!((kl, rl, hr), (4, 7, 1));
    assert_eq!(
        unpack_shm_probe_val(b"key1", kl, rl, hr, &buf),
        Some(Some(&b"rowdata"[..]))
    );
    assert_eq!(unpack_shm_probe_val(b"key2", kl, rl, hr, &buf), None);

    let (kl2, rl2, hr2) = pack_shm_probe_val(b"miss", None, &mut buf).unwrap();
    assert_eq!(
        unpack_shm_probe_val(b"miss", kl2, rl2, hr2, &buf),
        Some(None)
    );

    assert!(can_publish_shm(CanPublishShmArgs {
        has_new: true,
        shm_expr_now: 1,
        shm_expr_open: 1,
        shm_type_now: 2,
        shm_type_open: 2,
        local_expr_now: 3,
        local_expr_open: 3,
        local_type_now: 4,
        local_type_open: 4,
        type_sensitive: true,
        readable: true,
        admit_denied: false
    }));
    assert!(!can_publish_shm(CanPublishShmArgs {
        has_new: true,
        shm_expr_now: 1,
        shm_expr_open: 1,
        shm_type_now: 2,
        shm_type_open: 9,
        local_expr_now: 3,
        local_expr_open: 3,
        local_type_now: 4,
        local_type_open: 4,
        type_sensitive: true,
        readable: true,
        admit_denied: false
    }));
    assert!(can_publish_shm(CanPublishShmArgs {
        has_new: true,
        shm_expr_now: 1,
        shm_expr_open: 1,
        shm_type_now: 2,
        shm_type_open: 9,
        local_expr_now: 3,
        local_expr_open: 3,
        local_type_now: 4,
        local_type_open: 4,
        type_sensitive: false,
        readable: true,
        admit_denied: false
    }));
    assert!(!can_publish_shm(CanPublishShmArgs {
        has_new: true,
        shm_expr_now: 1,
        shm_expr_open: 1,
        shm_type_now: 2,
        shm_type_open: 2,
        local_expr_now: 3,
        local_expr_open: 3,
        local_type_now: 4,
        local_type_open: 4,
        type_sensitive: true,
        readable: true,
        admit_denied: true
    }));

    let mut cache = KeyedLocalCache::new(64);
    assert_eq!(cache.lookup(b"k1"), None);
    assert!(cache.insert(b"k1", Some(b"v1"), true));
    assert!(cache.insert(b"k2", None, false));
    assert_eq!(cache.lookup(b"k1"), Some(Some(&b"v1"[..])));
    assert_eq!(cache.lookup(b"k2"), Some(None));
    assert_eq!(cache.new_count(), 1);
    assert_eq!(cache.new_entry(0), Some((&b"k1"[..], Some(&b"v1"[..]))));
}

#[test]
fn group_ops_wide_fsum_argext_and_planning() {
    let mut w = Acc::default();
    acc_wide_add_i64(&mut w, i64::MAX).unwrap();
    acc_wide_add_i128(&mut w, 1, 0).unwrap();
    acc_wide_add_i256(&mut w, &[0, 0, 1, 0]).unwrap();
    assert_eq!(w.aux, 1);

    let mut w_nan = Acc::default();
    fold_nan(&mut w_nan, true, 1);
    assert_eq!(w_nan.aux, AGGW_NAN);
    acc_wide_combine(&mut w, &w_nan).unwrap();
    assert_eq!(w.aux, AGGW_NAN);

    let mut w_ovf = Acc {
        n: 0,
        v0: 0,
        v1: 0,
        aux: i64::MAX,
    };
    assert_eq!(
        acc_wide_add_i256(&mut w_ovf, &[0, 0, 1, 0]),
        Err(FoldErr::WideOverflow)
    );

    assert_eq!(f8_cmp(f64::NAN, f64::INFINITY), 1);
    assert_eq!(f8_cmp(-0.0, 0.0), 0);
    assert!(f8_takes(f64::NAN, f64::INFINITY, false));
    assert!(!f8_takes(f64::NAN, f64::INFINITY, true));
    assert_eq!(
        f8_add_checked(0, f64::MAX, f64::MAX),
        Err(FoldErr::FloatOverflow)
    );

    // Order-independent binned float sum
    let mut f1 = Acc::default();
    for x in [1e20, 1.0, -1e20] {
        fsum_add(&mut f1, x, 0);
        f1.n += 1;
    }
    let mut f2 = Acc::default();
    for x in [-1e20, 1e20, 1.0] {
        fsum_add(&mut f2, x, 0);
        f2.n += 1;
    }
    assert_eq!(f1, f2);

    let mut fm = Acc::default();
    fsum_combine(&mut fm, &f1, 0);
    assert_eq!(fm, f1);

    // arg_max / arg_min ordering
    assert!(ord_u64_of_i64(-10) < ord_u64_of_i64(0));
    assert!(ord_u64_of_i64(0) < ord_u64_of_i64(10));
    assert!(ord_u64_of_f64(-1.5) < ord_u64_of_f64(0.0));
    assert!(ord_u64_of_f64(1.5) < ord_u64_of_f64(f64::NAN));

    let mut am = Acc::default();
    argacc_offer(&mut am, true, ord_u64_of_i64(5), 100, false);
    argacc_offer(&mut am, true, ord_u64_of_i64(9), 200, true);
    argacc_offer(&mut am, true, ord_u64_of_i64(9), 300, false); // tie keeps first
    assert_eq!((am.n, am.v1, am.aux), (3, 200, 1));
    let mut am2 = Acc::default();
    argacc_merge(&mut am2, &am, true);
    assert_eq!(am2, am);

    let mut d = Acc::default();
    acc_set_f64(&mut d, 1.0);
    d.n = 1;
    let mut s = Acc::default();
    acc_set_f64(&mut s, 5.0);
    s.n = 1;
    acc_combine(AccOp::MaxF64, 0, &mut d, &s).unwrap();
    assert_eq!(acc_f64(&d), 5.0);
    assert_eq!(d.n, 2);

    assert_eq!(classify_acc_op(SAGG_SUM, 1700, 1, false), AccOp::SumWide);
    assert_eq!(classify_acc_op(SAGG_AVG, 701, 0, true), AccOp::SumF64Row);
    assert_eq!(classify_acc_op(SAGG_MIN, 23, 0, false), AccOp::MinInt);
    assert_eq!(classify_acc_op(SAGG_MAX, 701, 0, false), AccOp::MaxF64);
    assert_eq!(classify_acc_op(SAGG_COUNT, 23, 0, false), AccOp::Count);

    assert!(spec_count_only(0, 0, 0, 0, &[(SAGG_COUNT_STAR, 0)]));
    assert!(!spec_count_only(0, 0, 0, 0, &[(SAGG_COUNT_STAR, 1)]));
    assert_eq!(wide_slice_cap(1024, 2048, 1 << 20), 16 * 1024);
    assert_eq!(presize_target(50_000, 1, false, 60_000, 1), 50_000);
    assert_eq!(presize_target(50_000, 1, true, 60_000, 1), 16_384);
    assert_eq!(plan_code_epoch(300, 0, 0), (512, true, 1, false));
    assert_eq!(plan_code_epoch(100, 512, u32::MAX), (512, false, 1, true));
    assert_eq!(plan_wide_chunk(&[100, 100, 100], 250), 2);
    assert_eq!(plan_wide_chunk(&[500, 100], 250), 1);
    assert_eq!(all_keys_mask(3), 0b111);
    assert_eq!(all_keys_mask(32), u32::MAX);
    assert_eq!(count_nan_rows(&[0b1011], &[0b1001], 4), 2);
    assert!(row_is_valid(false, Some(&[0b100]), 2));
    assert!(!row_is_valid(false, Some(&[0b100]), 1));
}

#[test]
fn vexpr_plan_lowering_and_filter_prep() {
    assert_eq!(domain_of(23), VexprDomain::Int);
    assert_eq!(domain_of(700), VexprDomain::F64);
    assert_eq!(domain_of(1700), VexprDomain::Num);
    assert_eq!(domain_of(25), VexprDomain::Text);
    assert_eq!(cmp_op_of("<>"), Some(1));
    assert_eq!(cmp_op_of(">="), Some(5));
    assert_eq!(cmp_op_of("~"), None);

    assert_eq!(input_col(true, 4, &[], 3), 2);
    assert_eq!(input_col(false, 3, &[5, 2, 9], 2), 1);
    assert_eq!(input_attno(false, &[5, 2, 9], 2), 2);
    assert!(plan_value_vec(23, -1).is_some());
    assert!(plan_value_vec(3802, -1).is_none());

    // Float4 signaling NaN payload preservation
    let snan_f4: u32 = 0x7F80_0001;
    let wide = f4_bits_to_f64(snan_f4).to_bits();
    assert_eq!(wide, 0x7FF0_0000_0000_0000u64 | (1u64 << 29));
    let (is_f, iv, _) = decode_const_datum(21, (-5i16) as u16 as u64);
    assert!(!is_f && iv == -5);
    assert_eq!(pow10_for_scale(6), Some(1_000_000));
    assert_eq!(pow10_for_scale(19), None);

    assert_eq!(
        plan_binary("+", 21, 21, 21, 0, false),
        BinaryPlan::Arith {
            kind: SVX_ADD,
            flags: VEXPR_FLAG_INT2,
            is_num: false
        }
    );
    assert_eq!(
        plan_binary("+", 700, 700, 700, 0, false),
        BinaryPlan::Arith {
            kind: SVX_ADD,
            flags: VEXPR_FLAG_FLOAT4,
            is_num: false
        }
    );
    assert_eq!(
        plan_binary("%", 23, 23, 23, 0, false),
        BinaryPlan::Arith {
            kind: SVX_MOD,
            flags: 0,
            is_num: false
        }
    );
    assert_eq!(
        plan_binary("%", 701, 701, 701, 0, false),
        BinaryPlan::Reject
    );
    assert_eq!(plan_binary("<", 16, 16, 16, 0, false), BinaryPlan::Reject);
    assert_eq!(
        plan_binary("=", 25, 25, 16, 100, true),
        BinaryPlan::Cmp {
            cmp: 0,
            collid: 100,
            distinct: true,
            is_num: false
        }
    );
    assert_eq!(plan_unary_neg("-", 21, 21), Some(VEXPR_FLAG_INT2));
    assert_eq!(plan_unary_neg("+", 23, 23), None);

    assert_eq!(
        plan_func("abs", 21, 21, 21, SVEC_I32),
        FuncPlan::Abs {
            flags: VEXPR_FLAG_INT2
        }
    );
    assert_eq!(plan_func("int4", 23, 23, 23, SVEC_I32), FuncPlan::Identity);
    assert_eq!(
        plan_func("int8", 23, 23, 20, SVEC_I32),
        FuncPlan::Cast { to_vtype: SVEC_I64 }
    );
    assert_eq!(
        plan_func("float8", 1700, 1700, 701, SVEC_NUM64),
        FuncPlan::Cast { to_vtype: SVEC_F64 }
    );
    assert_eq!(
        plan_func("numeric", 21, 21, 1700, SVEC_I32),
        FuncPlan::Reject
    );
    assert_eq!(
        plan_func("numeric", 23, 23, 1700, SVEC_I32),
        FuncPlan::Cast {
            to_vtype: SVEC_NUM64
        }
    );

    let c1 = plan_calendar("day", true, 1184, false, false).unwrap();
    assert_eq!(
        (c1.kind, c1.out_vtype, c1.use_session_zone),
        (SVX_DATE_TRUNC, SVEC_I64, true)
    );
    let c2 = plan_calendar("year", false, 1082, false, false).unwrap();
    assert_eq!(
        (c2.kind, c2.out_vtype, c2.use_session_zone),
        (SVX_EXTRACT, SVEC_NUM64, false)
    );
    assert!(plan_calendar("day", true, 1082, false, false).is_none());

    assert_eq!(
        plan_any_set("=", 23, 23, SVEC_I32).unwrap().set_kind,
        SPK_INT
    );
    assert_eq!(
        plan_any_set("=", 701, 701, SVEC_F64).unwrap().set_kind,
        SPK_F64
    );
    assert_eq!(
        plan_any_set("=", 1700, 1700, SVEC_NUM128).unwrap().set_kind,
        SPK_WIDE
    );
    assert_eq!(
        plan_any_set("=", 1700, 1700, SVEC_DATUM).unwrap().set_kind,
        SPK_NUM
    );
    assert!(plan_any_set("=", 25, 25, SVEC_I32).is_none());

    let mut out = [0u64; VEC_WORDS];
    assert_eq!(prep_filter_mask(None, false, 70, &mut out, true), 70);
    assert_eq!(out[0], u64::MAX);
    assert_eq!(out[1], (1u64 << 6) - 1);
    assert_eq!(out[2], 0);
}

#[test]
fn exec_ops_fusion_ranking_and_stats() {
    assert!(fusable_source_ok(false, false, 0, false, false, false));
    assert!(fusable_source_ok(true, true, 0, false, true, false));
    assert!(!fusable_source_ok(true, true, 1, false, true, false));
    assert!(agg_fusable_ok(AggFusableOkArgs {
        is_par_worker: false,
        nsources: 1,
        part_finish: false,
        tid_range: false,
        has_scope_weights: false,
        fuse_arm_ok: true,
        fusable_src: true,
        has_text_index: false,
        rows: false,
        topk: 0
    }));
    assert!(!agg_fusable_ok(AggFusableOkArgs {
        is_par_worker: true,
        nsources: 1,
        part_finish: false,
        tid_range: false,
        has_scope_weights: false,
        fuse_arm_ok: true,
        fusable_src: true,
        has_text_index: false,
        rows: false,
        topk: 0
    }));

    assert_eq!(arm_budget_share(1024, 4), MIN_ARM_BUDGET);
    assert_eq!(arm_budget_share(1_000_000, 4), 250_000);

    // Stable descending sort by star payload count
    assert_eq!(rank_star_arms(&[2, 5, 5, -1, 3]), vec![1, 2, 4, 0, 3]);

    // Fewer than 2 kept arms -> none kept, all non-detached run alone
    let (fk1, al1, m1) = partition_fused_arms(&[true, false, false], &[false, true, false]);
    assert!(!m1);
    assert_eq!(fk1, vec![false, false, false]);
    assert_eq!(al1, vec![0, 2]);

    // >= 2 kept arms -> kept stay in cohort, rest non-detached run alone
    let (fk2, al2, m2) =
        partition_fused_arms(&[true, false, true, false], &[false, false, false, true]);
    assert!(m2);
    assert_eq!(fk2, vec![true, false, true, false]);
    assert_eq!(al2, vec![1]);

    assert_eq!(effective_group_topk(1, 500, 100), 0);
    assert_eq!(effective_group_topk(0, 500, 100), 500);
    assert_eq!(rows_skip_for_spec(0, 10), 10);
    assert_eq!(rows_skip_for_spec(2, 10), 0);
    assert_eq!(exec_source_count(true, 4), 0);
    assert_eq!(exec_source_count(false, 0), 1);
    assert_eq!(exec_source_count(false, 3), 3);

    assert!(compute_stat_deltas(&FoldStatsInput::default()).is_none());
    let d = compute_stat_deltas(&FoldStatsInput {
        ran: true,
        spills: 3,
        grans: 10,
        par_grans_scanned: 5,
        grans_pruned_skip: 1,
        grans_pruned_bloom: 2,
        par_grans_pruned_skip: 3,
        par_grans_pruned_bloom: 4,
        dim_hits: 6,
        dim_built: 2,
        ..FoldStatsInput::default()
    })
    .unwrap();
    assert_eq!(d.group_spills, 1);
    assert_eq!(d.scans, 1);
    assert_eq!(d.units, 15);
    assert_eq!(d.units_pruned_set, 10);
    assert_eq!(d.lookup_hits, 6);
    assert_eq!(d.lookup_misses, 2);
}
