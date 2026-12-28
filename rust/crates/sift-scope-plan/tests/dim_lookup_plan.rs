//! Unit tests for `sift_scope_plan::{join_graph, dim_core, map_each_core, lookup_core, plan_core, match_core, scope_drivers}`.

use sift_scope_plan::dim::DimAggCheck;
use sift_scope_plan::dim::DimFilterPack;
use sift_scope_plan::dim::DimGroupPack;
use sift_scope_plan::dim::DimJoinPack;
use sift_scope_plan::dim::DimPackHdr;
use sift_scope_plan::dim::DimPredKind;
use sift_scope_plan::dim::LayoutDimDesc;
use sift_scope_plan::dim::LayoutRollupDesc;
use sift_scope_plan::dim::SDFLT_ARR_FLAG_HAS;
use sift_scope_plan::dim::SDFLT_EQ_INT;
use sift_scope_plan::dim::SDFLT_IS_NULL;
use sift_scope_plan::dim::SLDIM_DICT;
use sift_scope_plan::dim::SLDIM_INT;
use sift_scope_plan::dim::arr_flag_path_matches;
use sift_scope_plan::dim::compile_dim_filter_pred;
use sift_scope_plan::dim::compile_dim_qual_pred;
use sift_scope_plan::dim::dim_rel_budget_ok;
use sift_scope_plan::dim::find_layout_dim;
use sift_scope_plan::dim::is_dim_col;
use sift_scope_plan::dim::make_arr_fclause;
use sift_scope_plan::dim::make_dim_fclause;
use sift_scope_plan::dim::pack_dims;
use sift_scope_plan::dim::unpack_dims;
use sift_scope_plan::dim::{FinalizeDimsArgs, finalize_dims};
use sift_scope_plan::join_graph::{
    JT_INNER, JT_LEFT, JT_SEMI, RelLeftJoin, RtiSpan, SpecialJoinDesc, classify_pairs_sjs,
    classify_rel_left_join, facts_joininfo_ok, map_each_fact_joininfo_ok, rel_sjs_isolated,
};
use sift_scope_plan::lookup::LKEY_DIM_DICT;
use sift_scope_plan::lookup::LKEY_DIM_INT;
use sift_scope_plan::lookup::LKEY_MAP_KEY;
use sift_scope_plan::lookup::LKEY_MEMBER;
use sift_scope_plan::lookup::LookupKeyCompileIn;
use sift_scope_plan::lookup::LookupKeyCompileOut;
use sift_scope_plan::lookup::classify_new_lookup_key;
use sift_scope_plan::lookup::lookup_group_rows_clamp;
use sift_scope_plan::lookup::lookup_total_cost;
use sift_scope_plan::lookup::op_matches_key_types;
use sift_scope_plan::lookup::{CompileLookupKeysArgs, compile_lookup_keys};
use sift_scope_plan::lookup::{FinalizeLookupsArgs, finalize_lookups};
use sift_scope_plan::map_each::MapMeasCand;
use sift_scope_plan::map_each::const_to_double_exact;
use sift_scope_plan::map_each::map_bin_cmp_mask;
use sift_scope_plan::map_each::map_leaf_cast_ok;
use sift_scope_plan::map_each::map_val_type_ok;
use sift_scope_plan::map_each::prepare_map_slots;
use sift_scope_plan::map_each::{FinalizeMapEachArgs, finalize_map_each};
use sift_scope_plan::match_core::{
    CheckScopeMatchesShapeArgs, PlainSelectFlagsOkArgs, WHY_ARMS_DIFF_KEYS, WHY_NOT_PLAIN_ARM,
    WHY_UNION_ALL_TWICE, check_scope_matches_shape, check_union_arms_why, check_union_header_why,
    classify_arm_roles, classify_refuse_form, decide_union_arms, key_equality_ok, key_operand_ok,
    plain_select_flags_ok,
};
use sift_scope_plan::plan_core::{
    SummaryShapeOkArgs, TopkShapeOkArgs, ValidateSummaryTargetArgs, compile_agg_arg_ok,
    encode_dim_join_filter, measure_json_retry_cast, measure_json_store_ok, order_like_target_perm,
    rows_counted_ok, summary_shape_ok, topk_refusal_why, topk_shape_ok, validate_summary_target,
    validate_topk_tie,
};
use sift_scope_plan::scope_drivers::{
    MultiRelTryHost, ScopeCandidateHost, ScopeCompileMode, ScopePlanHost, drive_compile_relation,
    drive_multi_rel_pair_search, drive_upper_paths,
};

#[test]
fn join_graph_validators() {
    // Pool: [1] at 0..1, [3] at 1..2, [1, 3] at 2..4, [2] at 4..5
    let pool = [1u32, 3, 1, 3, 2];
    let sj_left = SpecialJoinDesc {
        jointype: JT_LEFT,
        ojrelid: 10,
        min_lh: RtiSpan { off: 0, len: 1 },
        syn_lh: RtiSpan { off: 0, len: 1 },
        min_rh: RtiSpan { off: 1, len: 1 },
        syn_rh: RtiSpan { off: 1, len: 1 },
    };
    assert!(facts_joininfo_ok(
        &pool,
        1,
        &[3],
        &[RtiSpan { off: 2, len: 2 }],
        &[sj_left]
    ));
    assert_eq!(
        classify_rel_left_join(&pool, 3, 1, true, &[sj_left]),
        RelLeftJoin::Left(10)
    );
    assert!(!rel_sjs_isolated(&pool, 3, &[sj_left]));
    assert!(rel_sjs_isolated(&pool, 1, &[sj_left]));

    let sj_semi = SpecialJoinDesc {
        jointype: JT_SEMI,
        ojrelid: 0,
        min_lh: RtiSpan { off: 0, len: 1 },
        syn_lh: RtiSpan { off: 0, len: 1 },
        min_rh: RtiSpan { off: 4, len: 1 },
        syn_rh: RtiSpan { off: 4, len: 1 },
    };
    assert_eq!(
        classify_pairs_sjs(&pool, 1, 2, 0, &[sj_semi]),
        (true, false)
    );
    assert!(map_each_fact_joininfo_ok(
        &pool,
        1,
        2,
        3,
        &[RtiSpan { off: 2, len: 2 }]
    ));
    assert!(!map_each_fact_joininfo_ok(&pool, 1, 2, 3, &[]));
    let _ = JT_INNER;
}

#[test]
fn dim_map_lookup_cores() {
    let dims = [
        LayoutDimDesc {
            col: 3,
            path: 0,
            kind: SLDIM_INT,
        },
        LayoutDimDesc {
            col: 4,
            path: 2,
            kind: SLDIM_DICT,
        },
    ];
    assert_eq!(find_layout_dim(&dims, 3, 0, SLDIM_INT), 0);
    assert!(is_dim_col(&dims, 3) && !is_dim_col(&dims, 4));
    assert!(arr_flag_path_matches(
        Some("doc.tags[]"),
        "doc.tags[].code",
        Some("tags"),
        "code"
    ));
    assert!(!arr_flag_path_matches(
        Some("doc.tags[]"),
        "doc.tags[].code",
        None,
        "code"
    ));

    let f_out = compile_dim_filter_pred(DimPredKind::CmpInt, 1, true, 7, None).unwrap();
    assert_eq!(f_out.dim_bit, 2);
    assert_eq!(f_out.need_str.as_deref(), Some("7"));
    let q_out = compile_dim_qual_pred(DimPredKind::ArrFlag, 2, false, 0, 3).unwrap();
    assert_eq!((q_out.op, q_out.ival), (SDFLT_ARR_FLAG_HAS, 8));
    assert_eq!(
        compile_dim_qual_pred(DimPredKind::NullTest, 0, false, 0, 0)
            .unwrap()
            .op,
        SDFLT_IS_NULL
    );
    assert_eq!(
        compile_dim_qual_pred(DimPredKind::BoolVar, 0, false, 0, 0)
            .unwrap()
            .op,
        SDFLT_EQ_INT
    );
    assert_eq!(make_arr_fclause(1, true, 2), 0x1000 | 16 | 8 | 2);
    assert_eq!(
        make_dim_fclause(0x2000, 1, 1, 5),
        0x2000 | 1 | 8 | (5 << 16)
    );

    let fin = finalize_dims(FinalizeDimsArgs {
        dim_mask: 0b11,
        has_leaf: false,
        by_month: false,
        month_grain: 0,
        map_each: false,
        map_has_cuts: false,
        map_agg_mask: 0,
        bin_meas: [0, 0],
        aggs: &[DimAggCheck {
            kind: 0,
            attno: 0,
            fclause: 0,
        }],
        rollups: &[LayoutRollupDesc { dim_mask: 0b111 }],
    });
    assert_eq!(fin, Some((true, 0)));
    assert!(dim_rel_budget_ok(500.0, 10000.0, 10000.0));
    assert!(!dim_rel_budget_ok(5000.0, 2000.0, 3000.0));

    let hdr = DimPackHdr {
        group_dim: 0,
        group_dim_type: 23,
        use_rollup: -1,
        ndim_filters: 1,
        ndim_joins: 1,
        dim_mask: 1,
        has_dim_usage: true,
        ngroup_dims: 1,
        ngroup_key_dims: 1,
    };
    let fs = [DimFilterPack {
        dim: 0,
        op: 0,
        neg: 1,
        str_idx: 0,
        ival: -42,
        funcid: 1,
        collid: 2,
    }];
    let gs = [DimGroupPack {
        dim: 0,
        ty: 23,
        coll: 0,
        join: -1,
        attr: 0,
    }];
    let js = [DimJoinPack {
        dim: 0,
        nout: 2,
        nfilters: 1,
        left: true,
        check_dup: false,
    }];
    let wire = pack_dims(&hdr, &fs, &gs, &js);
    let (uh, ufs, ugs, ujs) = unpack_dims(&wire).unwrap();
    assert_eq!(
        (uh, ufs.as_slice(), ugs.as_slice(), ujs.as_slice()),
        (hdr, fs.as_slice(), gs.as_slice(), js.as_slice())
    );
    assert!(unpack_dims(&wire[..5]).is_none());

    // map_each_core
    assert!(map_leaf_cast_ok(4, 1700, true) && !map_leaf_cast_ok(4, 1700, false));
    assert!(map_val_type_ok(false, 20, 2, true) && !map_val_type_ok(true, 701, 2, true));
    assert_eq!(
        const_to_double_exact(20, false, 1i64 << 53, 0.0),
        Some((1i64 << 53) as f64)
    );
    assert_eq!(
        const_to_double_exact(20, false, (1i64 << 53) + 1, 0.0),
        None
    );
    assert_eq!(map_bin_cmp_mask(3.0, 3.0, 7.0, 3, false), Some(0x02));
    assert_eq!(map_bin_cmp_mask(7.0, 3.0, 7.0, 5, true), Some(0x07)); // swapped > becomes <

    let prep = prepare_map_slots(&[
        MapMeasCand {
            meas_idx: 2,
            path: 5,
            scale: 0,
            is_float: false,
            has_bin: true,
            cut0: 2.0,
            cut1: 4.0,
            matches_group: true,
        },
        MapMeasCand {
            meas_idx: 3,
            path: 5,
            scale: 0,
            is_float: false,
            has_bin: true,
            cut0: 2.0,
            cut1: 4.0,
            matches_group: true,
        },
    ])
    .unwrap();
    assert_eq!((prep.slots, prep.has_cuts), (vec![2, 3], true));
    assert_eq!(
        finalize_map_each(FinalizeMapEachArgs {
            naggs: 2,
            has_map_distinct_ent: false,
            has_entity_month: true,
            by_member: false,
            has_dim_usage: false,
            has_em_day_masks: true,
            nmap_active: 2,
            slot0: 2,
            d1m: 2,
            windows_whole_units: true,
            has_map_distinct_id: true,
            static_inj: false,
            has_map_lookup: true
        }),
        Some(true)
    );
    assert_eq!(
        finalize_map_each(FinalizeMapEachArgs {
            naggs: 2,
            has_map_distinct_ent: false,
            has_entity_month: true,
            by_member: false,
            has_dim_usage: false,
            has_em_day_masks: true,
            nmap_active: 2,
            slot0: 2,
            d1m: 2,
            windows_whole_units: true,
            has_map_distinct_id: true,
            static_inj: false,
            has_map_lookup: false
        }),
        None
    );

    // lookup_core
    assert_eq!(
        op_matches_key_types(true, true, 23, 20, true, false, false),
        Some(false)
    );
    assert_eq!(
        op_matches_key_types(true, true, 25, 1043, false, false, true),
        Some(true)
    );
    assert_eq!(
        classify_new_lookup_key(&[1], 2, 1, true, true),
        Some(LKEY_MAP_KEY)
    );
    assert_eq!(classify_new_lookup_key(&[1], 1, 1, false, false), None);

    let mut dmask = 0u32;
    let mut kout = [LookupKeyCompileOut::default(); 2];
    assert!(compile_lookup_keys(CompileLookupKeysArgs {
        map_each: true,
        member_col: 1,
        has_entity_month: true,
        has_dsets: true,
        dims: &dims,
        in_keys: &[
            LookupKeyCompileIn {
                kind: LKEY_DIM_INT,
                fact_idx_col: 1
            },
            LookupKeyCompileIn {
                kind: LKEY_DIM_INT,
                fact_idx_col: 3
            },
        ],
        dim_mask: &mut dmask,
        out_keys: &mut kout
    }));
    assert_eq!(
        (kout[0].kind, kout[1].kind, kout[1].dim, dmask),
        (LKEY_MEMBER, LKEY_DIM_INT, 0, 1)
    );
    assert!(finalize_lookups(FinalizeLookupsArgs {
        nlookups: 1,
        has_leaf: false,
        has_member: true,
        by_member: false,
        has_entity_month: true,
        has_dsets: true,
        key_given: true,
        key_array: false,
        by_key: false,
        nkey_rel_groups: 0,
        by_month: true,
        month_grain: 0,
        windows_whole_units: true,
        agg_kinds: &[0],
        agg_fclauses: &[0],
        has_keys_col: false
    }));
    assert!(!finalize_lookups(FinalizeLookupsArgs {
        nlookups: 1,
        has_leaf: false,
        has_member: true,
        by_member: false,
        has_entity_month: true,
        has_dsets: true,
        key_given: true,
        key_array: false,
        by_key: false,
        nkey_rel_groups: 0,
        by_month: true,
        month_grain: 0,
        windows_whole_units: true,
        agg_kinds: &[0],
        agg_fclauses: &[0],
        has_keys_col: true
    }));
    assert!((lookup_total_cost(&[2.0], &[10.0], &[2], 5.0, 0.01) - 2.3).abs() < 1e-9);
    assert_eq!(lookup_group_rows_clamp(100.0, 100.0), 4096.0);
    let _ = LKEY_DIM_DICT;
}

#[test]
fn plan_match_and_driver_state_machines() {
    assert!(compile_agg_arg_ok(2, false, false, true, 1700));
    assert!(!compile_agg_arg_ok(2, true, true, true, 701));
    assert!(rows_counted_ok(6, true, false, false, false, true));
    assert!(!rows_counted_ok(6, false, true, true, false, true));

    let mut perm = [0i32; 3];
    let mut cols = [0i32; 3];
    assert_eq!(
        order_like_target_perm(&[2, 0], &[10, 20, 30], &mut perm, &mut cols),
        3
    );
    assert_eq!((perm, cols), ([2, 0, 1], [30, 10, 20]));

    assert_eq!(
        validate_summary_target(ValidateSummaryTargetArgs {
            grouped_const: false,
            key_given: true,
            key_array: false,
            by_key: false,
            nkey_rel_groups: 0,
            by_month: false,
            month_grain: 0,
            nperiods: 0,
            ndim_joins: 0,
            by_member: false,
            has_entity_month: true,
            has_dsets: true,
            has_dim_usage: false,
            member_rollup: false,
            has_distinct_agg: false,
            map_each: false,
            nlookups: 0,
            has_leaf: false,
            has_member_rel: false,
            has_cover_probe: false,
            dim_mask_in: 0,
            agg_kinds: &[6],
            agg_fclauses: &[0x0400],
            agg_attnos: &[2]
        }),
        Some(0b100)
    );
    assert!(summary_shape_ok(SummaryShapeOkArgs {
        enable_agg: true,
        without_sift: false,
        has_aggs: true,
        has_rls: false,
        qual_sec_level: 0,
        has_distinct_on: false,
        has_srfs: false,
        ngrouping_sets: 2
    }));
    assert_eq!(
        topk_shape_ok(TopkShapeOkArgs {
            enable_agg: true,
            without_sift: false,
            is_select: true,
            plain_flags: true,
            has_rls: false,
            qual_sec_level: 0,
            no_row_marks: true,
            nrels: 2,
            njoin_info: 1,
            is_limit_count_opt: true,
            nsort: 1,
            limit_tuples: 10.0,
            lim_is_param: false,
            lim_is_const: true,
            lim_val: 10,
            off_is_null_node: true,
            off_is_param: false,
            off_is_const: false,
            off_is_const_null: false,
            off_val: 0
        }),
        Some((10, 0))
    );
    assert_eq!(validate_topk_tie(2, true, 5, 20), Some(true));
    assert!(topk_refusal_why(2).contains("ORDER BY"));
    assert_eq!(measure_json_retry_cast(true, 1700, 0), Some((701, 0)));
    assert_eq!(measure_json_store_ok(701, 3), Some(true));
    assert_eq!(
        encode_dim_join_filter(&[0], &[1], 0, 1, 2),
        (0, false, 0xA000 | 2)
    );

    assert!(plain_select_flags_ok(PlainSelectFlagsOkArgs {
        is_select: true,
        has_resjunk: false,
        has_aggs: false,
        has_win: false,
        has_sublinks: false,
        allow_sublinks: false,
        has_srfs: false,
        has_rls: false,
        has_group: false,
        has_sort: false,
        has_limit: false,
        has_offset: false,
        has_cte: false,
        has_row_marks: false,
        has_having: false,
        has_distinct: false,
        allow_distinct: false,
        has_setops: false
    }));
    assert!(key_operand_ok(23, 20, true, false, false));
    assert!(key_equality_ok(true, true, true, true, 3));
    assert_eq!(
        classify_arm_roles(2, true, false, false, false, true, false),
        2
    );
    let ua = decide_union_arms(true, true, false, true, true, false);
    assert!(ua.ok && ua.swapped && !ua.nested);
    assert_eq!(
        decide_union_arms(false, false, false, false, false, false).why,
        Some(WHY_NOT_PLAIN_ARM)
    );
    assert_eq!(
        check_union_header_why(true, true, true, true, false),
        Some(WHY_UNION_ALL_TWICE)
    );
    assert_eq!(
        check_union_arms_why(2, 2, true, true, false),
        Some(WHY_ARMS_DIFF_KEYS)
    );
    assert_eq!(classify_refuse_form(false, 2, true, false, false), 1);
    assert_eq!(
        check_scope_matches_shape(CheckScopeMatchesShapeArgs {
            nlegs: 1,
            has_raw: false,
            has_query: false,
            has_member_rel: false,
            leg0_eq_pairs: true,
            outer: false,
            raw_tlist_len: 0,
            written_once: false
        }),
        (true, false, false)
    );

    // Mock driver verification: drive_compile_relation picks cheapest index.
    struct MockCand {
        best_idx: i32,
        cur_idx: i32,
        committed: i32,
    }
    impl ScopeCandidateHost for MockCand {
        fn n_indexes(&self) -> i32 {
            2
        }
        fn reset_cand_from_base(&mut self) {
            self.cur_idx = -1;
        }
        fn try_table_usable(&mut self) -> bool {
            false
        }
        fn try_index_candidate(&mut self, idx: i32) -> bool {
            self.cur_idx = idx;
            true
        }
        fn open_cand(&mut self) {}
        fn cand_scope_count(&self) -> i32 {
            1
        }
        fn close_cand(&mut self) {}
        fn reset_spec(&mut self, _: i32) {}
        fn scope_matches(&mut self, _: i32) -> bool {
            true
        }
        fn pairs_groups_ok(&mut self) -> bool {
            true
        }
        fn has_exec(&self) -> bool {
            true
        }
        fn has_summary(&self) -> bool {
            false
        }
        fn has_member_cover_or_rel(&self) -> bool {
            false
        }
        fn compile_target_and_semi(&mut self) -> bool {
            true
        }
        fn compile_scan_and_semi(&mut self) -> bool {
            false
        }
        fn check_alike(&mut self) -> bool {
            true
        }
        fn record_derived_refusal(&mut self) {}
        fn cand_cost(&mut self) -> f64 {
            if self.cur_idx == 1 { 5.0 } else { 20.0 }
        }
        fn save_cand_as_best(&mut self) {
            self.best_idx = self.cur_idx;
        }
        fn propagate_cand_why(&mut self) {}
        fn commit_best(&mut self) {
            self.committed = self.best_idx;
        }
    }
    let mut mc = MockCand {
        best_idx: -1,
        cur_idx: -1,
        committed: -1,
    };
    assert!(drive_compile_relation(&mut mc, ScopeCompileMode::Either));
    assert_eq!(mc.committed, 1);

    // Mock multi-rel pair search & upper_paths.
    struct MockMulti {
        hit: (i32, i32),
    }
    impl MultiRelTryHost for MockMulti {
        fn rel_count(&self) -> i32 {
            3
        }
        fn fact_ok(&mut self, fi: i32) -> bool {
            fi == 1
        }
        fn try_pair(&mut self, fi: i32, pi: i32) -> bool {
            if fi == 1 && pi == 2 {
                self.hit = (fi, pi);
                true
            } else {
                false
            }
        }
    }
    let mut mm = MockMulti { hit: (-1, -1) };
    assert!(drive_multi_rel_pair_search(&mut mm) && mm.hit == (1, 2));

    struct MockUpper {
        emitted: bool,
    }
    impl ScopePlanHost for MockUpper {
        fn upper_precheck(&mut self) -> bool {
            true
        }
        fn resolve_semi(&mut self) -> (i32, i32, bool) {
            (1, 2, false)
        }
        fn try_multi_rel_strategies(&mut self) -> bool {
            false
        }
        fn refuse_shape(&mut self) {}
        fn upper_rel_pair(&mut self) -> (i32, i32) {
            (1, 2)
        }
        fn setup_pair_plan(&mut self, f: i32, _: i32) -> (bool, bool) {
            (f == 2, false)
        }
        fn compile_partitioned(&mut self, _: ScopeCompileMode) -> bool {
            false
        }
        fn compile_single(&mut self, _: ScopeCompileMode) -> bool {
            true
        }
        fn emit_single_path(&mut self) {
            self.emitted = true;
        }
        fn take_pair_why(&mut self) -> bool {
            false
        }
        fn refuse_why(&mut self) {}
    }
    let mut mu = MockUpper { emitted: false };
    drive_upper_paths(&mut mu);
    assert!(mu.emitted);
}
