//! Unit tests for safe Rust algorithms migrated from `two_preagg_derived_keys.c`,
//! `two_preagg_derived.c`, `late_stats.c`, `preagg_source.c`, `preagg_stored.c`,
//! `preagg_plan.c`, `scan.c`, `topn.c`, `proj/sort_plan.c`, and `unnest/pg_*.c`.

use sift_f2_agg::agg_topn::{drop_worse_than_theta_f64, drop_worse_than_theta_i64};
use sift_f2_agg::preagg::source_rank::{
    LateStatsBank, LivePartCheck, PartBindSlotAction, SIFT_COLT_DATE, SIFT_DATEBIN_DAY,
    SIFT_DATEBIN_MONTH, SIFT_DATEBIN_QUARTER, SIFT_DATEBIN_YEAR, SIFT_DERIVED_BATCH_CD,
    SIFT_DERIVED_GLOBAL_MEMBER, SIFT_DERIVED_GRANULE_LINKS, SIFT_DERIVED_PART_PARTIALS,
    SIFT_EL_COUNT, SIFT_PART_FLAG_UNFROZEN, SIFT_PCUBE_PER_FACT, SIFT_PDIM_DATE_DAY,
    SIFT_PDIM_DATE_MONTH, SIFT_PDIM_DICT32, SIFT_PDIM_INT64, SIFT_PDIM_MONTH, SPV_CLEAN,
    SPV_LIVE_DV, SPV_SETTLED_DV, StoredRankKey, VisiblePartCand, analyze_lookup_cubes,
    collect_global_member_skips, cube_has_cal_leaf, cube_has_req_leaf, cube_time_grain,
    dv_masks_equal, find_lookup_raw_leaf, live_part_eligible, live_parts_need_overlay,
    partbind_slot_action, preagg_base_scan_rows, preagg_cand_beats_best, preagg_cand_matches_query,
    preagg_fallback_slug, rank_stored_preaggs, select_and_sort_visible_parts,
    stored_try_precheck_reason, whole_part_record_ok,
};
use sift_f2_agg::scan::scan_plan::{
    AGG_DCAP_BLOCK, AGG_DCAP_COUNT, AGG_DCAP_DIST, AGG_DCAP_FILTER, SAGG_COUNT,
    SAGG_COUNT_DISTINCT, SC_CUBES, SC_DICT, SC_PAR, SC_PIN, SC_PREAGG, SC_STAT, SIFT_COLT_BOOL,
    SIFT_COLT_TEXT, SIFT_COLTAG_BOOLEAN, SIFT_COLTAG_NUMBER, SIFT_COLTAG_STRING,
    agg_scan_shortcuts, copy_vet_slice_mask, leaf_json_tag, sort_plan_path_costs,
    sort_plan_residual_read_rows, sort_plan_store_att, vec_dict_cap,
};
use sift_f2_agg::two_preagg::derived_bind::{
    BindAggItem, BindDimsInput, MonthDaySubSpan, NnCheckCubeCand, SAGG_C_F64, SAGG_SUM,
    SIFT_DERIVED_LEAF_BASE, SIFT_PAG_HAS_DIM_NULLS_ANY, SIFT_PCUBE_ELEMENTS, SIFT_PCUBE_KIND,
    SIFT_PDIM_NULLFLAG, SIFT_PMEAS_F4, STWO_AGG_BIN_COUNT, STWO_AGG_DIM_COUNT, STWO_AGG_DIST_ATTR,
    STWO_AGG_ELEM_CNT_STAR, STWO_AGG_ELEM_SUM, STWO_AGG_FACT_AVG, STWO_AGG_FACT_COUNT, SVEC_I64,
    SVEC_STRVIEW, bind_derived_agg_item, bind_derived_dims, bind_nn_check_cube,
    build_month_day_spans, cal_grain_unusable, check_derived_schema_incompat, dead_slot,
    derived_list_elem_leaf, derived_outputs_match, output_for_col, output_for_pay,
};
use sift_f2_agg::two_preagg::derived_keys::{
    ConstEqPred, DerivedKeySlotInput, EntityKeyPlan, JoinEqVarPair, PG_TEXT_OID, SAGG_J_INNER_EQUI,
    SAGG_SRC_DIM, SAGG_SRC_ELEM, SIFT_COLOP_EQ, const_entity_pred_matches, find_join_equiv_slot,
    match_derived_key_slots, plan_entity_key_match,
};
use sift_f2_agg::unnest::dict_pair::{
    DictPairSlot, UDM_PAIR_HT_CAP, compute_dict_map_needs, compute_dict_use_budget,
    dict_pair_finish_batch, dict_pair_lookup_batch, gather_1key_dim_matches, gather_u32_indexed,
};

#[test]
fn derived_keys_slot_and_entity_matching() {
    let keys2 = [
        DerivedKeySlotInput {
            att: 2,
            src: SAGG_SRC_DIM,
            typid: 23,
            phys_leaf: -1,
        },
        DerivedKeySlotInput {
            att: 3,
            src: SAGG_SRC_ELEM,
            typid: PG_TEXT_OID,
            phys_leaf: 5,
        },
    ];
    assert_eq!(
        match_derived_key_slots(0, 2, [3, 0], [5, -1], &keys2),
        Some(0)
    );
    assert_eq!(match_derived_key_slots(1, 2, [3, 0], [5, -1], &keys2), None);
    assert_eq!(match_derived_key_slots(0, 2, [3, 4], [5, 6], &keys2), None);

    let keys3 = [
        keys2[1],
        DerivedKeySlotInput {
            att: 4,
            src: SAGG_SRC_ELEM,
            typid: PG_TEXT_OID,
            phys_leaf: 6,
        },
        keys2[0],
    ];
    assert_eq!(
        match_derived_key_slots(0, 2, [3, 4], [5, 6], &keys3),
        Some(2)
    );

    assert_eq!(
        plan_entity_key_match(1, 0, SAGG_SRC_DIM, 1, SAGG_J_INNER_EQUI, 0, 0, -1, -1, 10),
        EntityKeyPlan::CheckConstEntity
    );
    assert_eq!(
        plan_entity_key_match(1, 0, SAGG_SRC_DIM, 1, SAGG_J_INNER_EQUI, 0, 1, 4, 10, 10),
        EntityKeyPlan::CheckBasePair
    );
    assert_eq!(
        plan_entity_key_match(1, 0, SAGG_SRC_DIM, 1, SAGG_J_INNER_EQUI, 0, 1, 4, 9, 10),
        EntityKeyPlan::Reject
    );

    let preds = [ConstEqPred {
        op: SIFT_COLOP_EQ,
        nvals: 1,
        isnull: false,
        overflow: false,
        phys_leaf: 10,
        val_i64: 42,
    }];
    assert!(const_entity_pred_matches(&preds, 10, 42));
    assert!(!const_entity_pred_matches(&preds, 10, 43));

    let pairs = [JoinEqVarPair {
        a_varno: 2,
        a_attno: 7,
        b_varno: 1,
        b_attno: 3,
    }];
    assert_eq!(find_join_equiv_slot(&pairs, 1, 3, 2), Some(7));
    assert_eq!(find_join_equiv_slot(&pairs, 2, 7, 1), Some(3));
    assert_eq!(find_join_equiv_slot(&pairs, 1, 4, 2), None);
}

#[test]
fn derived_bind_outputs_dims_aggs_and_spans() {
    assert_eq!(dead_slot(-1), -1);
    assert_eq!(dead_slot(3), 3);
    assert_eq!(output_for_pay(&[10, 20], &[20, 30], 1), 0);
    assert_eq!(
        output_for_col(&[0], &[1], &[-1, -1], &[10, 20], &[20], 0),
        0
    );
    assert!(derived_outputs_match(
        &[0],
        &[1],
        &[-1, -1],
        &[10, 20],
        &[20],
        &[5],
        0,
        &[5, 6],
        &[5, 6]
    ));
    assert_eq!(
        derived_list_elem_leaf(true, 5, 5, &[0], &[1], &[-1], &[10, 20], &[20], 0),
        SIFT_DERIVED_LEAF_BASE
    );
    assert_eq!(
        derived_list_elem_leaf(false, 5, 11, &[0], &[1], &[-1], &[10, 20], &[20], 0),
        11
    );

    let nn_cands = [NnCheckCubeCand {
        flags: SIFT_PCUBE_KIND | SIFT_PCUBE_PER_FACT,
        has_bytes: true,
        dim_leaves: &[5, 6],
    }];
    assert_eq!(
        bind_nn_check_cube(
            SIFT_PAG_HAS_DIM_NULLS_ANY,
            SIFT_PCUBE_KIND,
            0b10,
            &[5, 6],
            &nn_cands
        ),
        Some((0, 0b10))
    );

    let inp = BindDimsInput {
        is_map: false,
        cd_flags: SIFT_PCUBE_KIND | SIFT_PCUBE_PER_FACT,
        dim_leaves: &[5, 9],
        dim_kinds: &[SIFT_PDIM_DICT32, SIFT_PDIM_NULLFLAG],
        dim_is_row_leaf: &[false, false],
        inner_elem_dims: 0b01,
        elem_where_cols: 0,
        mapped_elem_where_cols: 0,
        mapped_notnull_elem_mask: 0b10,
        mapped_null_elem_mask: 0,
        elem_where_multi_cols: 0,
        mapped_elem_multi_in_cols: 0,
        eev_cols: 0,
        elem_leaves: &[5, 6],
        elem_vtypes: &[SVEC_STRVIEW, SVEC_I64],
    };
    let mut cdim = [-1i32; 4];
    let res = bind_derived_dims(&inp, SIFT_PAG_HAS_DIM_NULLS_ANY, &nn_cands, &mut cdim).unwrap();
    assert_eq!(cdim[0], 0);
    assert_eq!(cdim[1], -1);
    assert_eq!(res.nf_dim, 1);
    assert_eq!(res.gran_nn_mask, 0b10);
    assert_eq!(res.nn_check_cube, 0);
    assert_eq!(res.nn_check_dim_mask, 0b10);
    assert!(res.is_list);
    assert!(res.reads_lookup);

    // Non-dist agg binding tests.
    let meas_leaves = [20u16, 21u16];
    let meas_kinds = [1u8, SIFT_PMEAS_F4];
    let ok_sum = bind_derived_agg_item(
        &BindAggItem {
            src: STWO_AGG_ELEM_SUM,
            outer_kind: SAGG_SUM,
            arg_cls: SAGG_C_F64,
            meas_phys_leaf: 21,
            ..Default::default()
        },
        false,
        false,
        true,
        -1,
        false,
        -1,
        0,
        &cdim,
        &meas_leaves,
        &meas_kinds,
    );
    assert_eq!(ok_sum, Some((1, 63)));
    assert_eq!(
        bind_derived_agg_item(
            &BindAggItem {
                src: STWO_AGG_FACT_COUNT,
                ..Default::default()
            },
            true,
            true,
            true,
            -1,
            false,
            -1,
            0,
            &cdim,
            &meas_leaves,
            &meas_kinds,
        ),
        None
    );
    assert_eq!(
        bind_derived_agg_item(
            &BindAggItem {
                src: STWO_AGG_BIN_COUNT,
                bin_phys_leaf: 20,
                compiled_bin_ok: true,
                compiled_bin_mask: 63,
                ..Default::default()
            },
            false,
            false,
            true,
            -1,
            false,
            0,
            1,
            &cdim,
            &meas_leaves,
            &meas_kinds,
        ),
        Some((-1, 31))
    );
    assert_eq!(
        bind_derived_agg_item(
            &BindAggItem {
                src: STWO_AGG_DIM_COUNT,
                ecol: 0,
                ..Default::default()
            },
            false,
            false,
            true,
            -1,
            false,
            -1,
            0,
            &cdim,
            &meas_leaves,
            &meas_kinds,
        ),
        Some((-1, 63))
    );
    assert_eq!(
        bind_derived_agg_item(
            &BindAggItem {
                src: STWO_AGG_ELEM_CNT_STAR,
                outer_kind: SAGG_SUM,
                agg_fclause: 1,
                ..Default::default()
            },
            false,
            true,
            true,
            -1,
            false,
            -1,
            0,
            &cdim,
            &meas_leaves,
            &meas_kinds,
        ),
        None
    );
    assert_eq!(
        bind_derived_agg_item(
            &BindAggItem {
                src: STWO_AGG_FACT_AVG,
                meas_phys_leaf: 20,
                ..Default::default()
            },
            false,
            false,
            false,
            -1,
            false,
            -1,
            0,
            &cdim,
            &meas_leaves,
            &meas_kinds,
        ),
        None
    );
    assert_eq!(
        bind_derived_agg_item(
            &BindAggItem {
                src: STWO_AGG_DIST_ATTR,
                has_bin: true,
                bin_phys_leaf: 20,
                compiled_bin_ok: true,
                compiled_bin_mask: 45,
                ..Default::default()
            },
            false,
            false,
            true,
            -1,
            false,
            0,
            1,
            &cdim,
            &meas_leaves,
            &meas_kinds,
        ),
        Some((-1, 45 & 31))
    );

    assert!(cal_grain_unusable(3, 3, -1, true, &[3], &[SIFT_PDIM_MONTH]));
    assert!(!cal_grain_unusable(3, 3, 0, true, &[3], &[SIFT_PDIM_MONTH]));

    let (spans, nsp) = build_month_day_spans(100, 200, &[90, 201], &[99, 210]);
    assert_eq!(nsp, 3);
    assert_eq!(
        spans[0],
        MonthDaySubSpan {
            lo: 100,
            hi: 200,
            want_month: true
        }
    );
    assert_eq!(
        spans[2],
        MonthDaySubSpan {
            lo: 201,
            hi: 210,
            want_month: false
        }
    );
    assert!(check_derived_schema_incompat(0b11, &[1, 2], &[1, 2]));
    assert!(!check_derived_schema_incompat(0b11, &[1, 2], &[1, -1]));
    let _ = SIFT_PCUBE_ELEMENTS;
}

#[test]
fn late_stats_and_preagg_source_stored_plan_logic() {
    let bank = LateStatsBank::new();
    bank.add(0, 5);
    bank.add(SIFT_EL_COUNT as i32 - 1, 9);
    bank.add(-1, 100);
    bank.add(99, 100);
    let snap = bank.snapshot(false);
    assert_eq!(snap[0], 5);
    assert_eq!(snap[SIFT_EL_COUNT - 1], 9);
    let reset = bank.snapshot(true);
    assert_eq!(reset[0], 5);
    assert_eq!(bank.snapshot(false), [0u64; SIFT_EL_COUNT]);

    assert_eq!(preagg_fallback_slug(0), None);
    assert_eq!(preagg_fallback_slug(1), Some("pending_delete"));
    assert_eq!(preagg_fallback_slug(19), Some("stored_quals_unusable"));
    assert_eq!(preagg_fallback_slug(999), Some("unknown"));

    assert!(cube_has_cal_leaf(
        &[4],
        &[SIFT_PDIM_MONTH],
        4,
        SIFT_DATEBIN_QUARTER,
        true
    ));
    assert!(cube_has_cal_leaf(
        &[4],
        &[SIFT_PDIM_DATE_DAY],
        4,
        SIFT_DATEBIN_MONTH,
        true
    ));
    assert!(!cube_has_cal_leaf(
        &[4],
        &[SIFT_PDIM_DATE_MONTH],
        4,
        SIFT_DATEBIN_DAY,
        true
    ));
    assert!(cube_has_req_leaf(
        &[2],
        &[SIFT_PDIM_DATE_DAY],
        &[0, 0, SIFT_COLT_DATE],
        2,
        false,
        false
    ));
    assert!(cube_has_req_leaf(
        &[2],
        &[SIFT_PDIM_DICT32],
        &[0, 0, 8],
        2,
        true,
        false
    ));
    assert_eq!(
        cube_time_grain(&[2], &[SIFT_PDIM_INT64], &[0, 0, SIFT_COLT_DATE]),
        5
    );
    assert_eq!(cube_time_grain(&[2], &[SIFT_PDIM_MONTH], &[]), 3);
    assert!(cube_has_cal_leaf(
        &[2],
        &[SIFT_PDIM_MONTH],
        2,
        SIFT_DATEBIN_YEAR,
        true
    ));

    let mut ranked = [
        StoredRankKey {
            orig_idx: 0,
            oid: 200,
            cov_miss: 1,
            time_grain: 3,
            derived_bytes: 1000,
            nblocks: 1,
            ndims: 2,
            cell_size: 32,
        },
        StoredRankKey {
            orig_idx: 1,
            oid: 100,
            cov_miss: 0,
            time_grain: 5,
            derived_bytes: 2000,
            nblocks: 2,
            ndims: 2,
            cell_size: 32,
        },
        StoredRankKey {
            orig_idx: 2,
            oid: 300,
            cov_miss: 0,
            time_grain: 3,
            derived_bytes: 2000,
            nblocks: 2,
            ndims: 2,
            cell_size: 32,
        },
    ];
    rank_stored_preaggs(&mut ranked, 100, 8192);
    assert_eq!(ranked[0].oid, 300);
    assert_eq!(ranked[1].oid, 100);
    assert_eq!(ranked[2].oid, 200);

    let vp = [
        VisiblePartCand {
            part_gen: 20,
            level: 1,
            vis: SPV_CLEAN,
            cd_bloom: 0,
            meets_pend: false,
            seg_has_pdel_and_cd: false,
        },
        VisiblePartCand {
            part_gen: 10,
            level: 1,
            vis: SPV_SETTLED_DV,
            cd_bloom: 0,
            meets_pend: false,
            seg_has_pdel_and_cd: false,
        },
        VisiblePartCand {
            part_gen: 5,
            level: 0,
            vis: SPV_CLEAN,
            cd_bloom: 0,
            meets_pend: false,
            seg_has_pdel_and_cd: false,
        },
    ];
    let mut out_idx = [0u32; 3];
    let kept = select_and_sort_visible_parts(&vp, 0, false, &mut out_idx);
    assert_eq!(kept, 2);
    assert_eq!(&out_idx[..kept], &[1, 0]);

    assert!(live_part_eligible(
        0,
        8192,
        8192,
        0,
        SPV_LIVE_DV,
        true,
        true,
        0,
        0,
        false,
        false
    ));
    assert!(!live_part_eligible(
        0,
        8192,
        8192,
        SIFT_PART_FLAG_UNFROZEN,
        SPV_CLEAN,
        true,
        true,
        0,
        0,
        false,
        false
    ));
    assert!(whole_part_record_ok(
        false,
        SIFT_DERIVED_GRANULE_LINKS,
        false,
        0,
        4,
        4,
        SIFT_DERIVED_PART_PARTIALS
    ));
    assert!(dv_masks_equal(2, &[5, 0], 2, &[5, 0]));
    assert!(!dv_masks_equal(2, &[5, 0], 2, &[6, 0]));

    assert_eq!(
        partbind_slot_action(
            true, 10, 20, 7, true, 4, false, 0, 0, 0, false, 0, 10, 20, 7
        ),
        PartBindSlotAction::HitCur
    );
    assert_eq!(
        partbind_slot_action(
            true, 10, 20, 7, true, 4, true, 11, 21, 7, true, 2, 11, 21, 7
        ),
        PartBindSlotAction::SwapHitAlt
    );
    assert_eq!(
        partbind_slot_action(
            true, 10, 20, 7, true, 8, true, 11, 21, 7, true, 2, 12, 22, 7
        ),
        PartBindSlotAction::SwapAndBind
    );

    let lparts = [
        LivePartCheck {
            part_gen: 1,
            ngranules: 3,
            rec_flags: SIFT_DERIVED_GLOBAL_MEMBER | SIFT_DERIVED_BATCH_CD,
            has_tail: true,
            has_col_delta: false,
            has_pending: false,
            dv_current: true,
        },
        LivePartCheck {
            part_gen: 2,
            ngranules: 5,
            rec_flags: SIFT_DERIVED_GLOBAL_MEMBER,
            has_tail: false,
            has_col_delta: false,
            has_pending: false,
            dv_current: true,
        },
    ];
    assert!(live_parts_need_overlay(&lparts, true));
    let mut skips = [0u64; 2];
    assert_eq!(
        collect_global_member_skips(&lparts, 2, &mut skips),
        Some((2, 8))
    );
    assert_eq!(skips, [1, 2]);

    assert_eq!(
        preagg_base_scan_rows(true, 10.0, 1000.0, 0.2, 100.0, false, 0.0),
        200.0
    );
    assert_eq!(
        find_lookup_raw_leaf("items", "sku", &[(0, true, "items.sku")]),
        0
    );
    assert!(preagg_cand_matches_query(true, false, 5, true, 5));
    assert!(!preagg_cand_matches_query(true, false, 5, false, -1));
    assert_eq!(
        analyze_lookup_cubes(
            10,
            [2, 3],
            &[SIFT_PCUBE_PER_FACT, SIFT_PCUBE_PER_FACT],
            &[&[10u16, 11u16], &[1u16]]
        ),
        (0b11, true)
    );
    assert!(preagg_cand_beats_best(
        100.0, 50.0, 0.8, 10.0, 42, 60.0, 0.0, 5.0, 10
    ));
    assert_eq!(
        stored_try_precheck_reason(true, true, false, false, true, false),
        15
    );
    assert_eq!(
        stored_try_precheck_reason(false, false, true, true, true, false),
        9
    );
    assert_eq!(
        stored_try_precheck_reason(false, true, false, false, false, false),
        16
    );
    assert_eq!(
        stored_try_precheck_reason(false, true, false, false, false, true),
        0
    );
}

#[test]
fn scan_plan_topn_and_unnest_dict_pair() {
    assert_eq!(leaf_json_tag(SIFT_COLT_BOOL), SIFT_COLTAG_BOOLEAN);
    assert_eq!(leaf_json_tag(SIFT_COLT_TEXT), SIFT_COLTAG_STRING);
    assert_eq!(leaf_json_tag(4), SIFT_COLTAG_NUMBER);

    assert_eq!(
        vec_dict_cap(false, 0, 4, 2, SAGG_COUNT_DISTINCT),
        AGG_DCAP_DIST
    );
    assert_eq!(vec_dict_cap(false, 0, 4, 2, SAGG_COUNT), AGG_DCAP_COUNT);
    assert_eq!(vec_dict_cap(false, 4, 4, 2, 0), AGG_DCAP_FILTER);
    assert_eq!(vec_dict_cap(true, 0, 4, 2, SAGG_COUNT), AGG_DCAP_BLOCK);

    let sc = agg_scan_shortcuts(
        false, false, false, false, false, true, false, false, false, true, false, false, 0, false,
        true,
    );
    assert_eq!(
        sc,
        SC_STAT | SC_CUBES | SC_PREAGG | SC_PAR | SC_PIN | SC_DICT
    );

    let mut dst = [0u64; 2];
    copy_vet_slice_mask(&[u64::MAX, u64::MAX], 64, 5, &mut dst);
    assert_eq!(dst, [0b1_1111, 0]);

    let (rr, ok) = sort_plan_residual_read_rows(100, 5000.0, true, 0.01, 1e-6, 100_000.0);
    assert!(ok && (rr - 10_000.0).abs() < 1e-6);
    let (scost, tcost) =
        sort_plan_path_costs(true, false, 10.0, 50.0, 0.0025, 0.01, 0.2, 0.0, 0.0, 4.0);
    assert!((scost - 0.35).abs() < 1e-9);
    assert!((tcost - (0.35 + 0.5 + 10.0)).abs() < 1e-9);
    assert_eq!(sort_plan_store_att(false, 5, &[3, 7], 7), 2);

    // TopN non-null theta pruning for i64 and f64.
    let mut cand_i = [0b1111u64];
    let pruned_i = drop_worse_than_theta_i64(
        &mut cand_i,
        &[10, 20, 30, 5],
        &[false, true, false, false],
        4,
        15,
        false,
        true,
        true,
    );
    // ASC NULLS FIRST strict: keeps < 15 (rows 0, 3) and NULLs (row 1); drops row 2 (30).
    assert_eq!(pruned_i, 1);
    assert_eq!(cand_i[0], 0b1011);

    let mut cand_f = [0b1111u64];
    let th_f = 15.0_f64.to_bits() as i64;
    let pruned_f = drop_worse_than_theta_f64(
        &mut cand_f,
        &[10.0, 25.0, f64::NAN, 15.0],
        &[false, false, false, false],
        4,
        th_f,
        true,
        false,
        true,
    );
    // DESC NULLS LAST strict: keeps > 15.0 (rows 1=25.0, 2=NaN); drops rows 0 and 3.
    assert_eq!(pruned_f, 2);
    assert_eq!(cand_f[0], 0b0110);

    // Dict pair 2-key lookup + finish.
    let mut ht = vec![DictPairSlot::default(); UDM_PAIR_HT_CAP];
    let mut pair_used = 0u32;
    let mut match_out = [99u32; 4];
    let mut uniq_attr = [0i64; 4];
    let mut uniq_code = [0u32; 4];
    let mut uniq_slot = [0u32; 4];
    let mut miss_row = [0u16; 4];
    let mut miss_uid = [0u16; 4];
    let res = dict_pair_lookup_batch(
        &[0, 1, 0, 2],
        &[1, 2, 1, 9], // row 2 duplicates row 0; row 3 code >= dict_n (5)
        4,
        5,
        false,
        &[],
        true,
        &[],
        &[100, 200, 300],
        &mut ht,
        &mut pair_used,
        &mut match_out,
        &mut uniq_attr,
        &mut uniq_code,
        &mut uniq_slot,
        &mut miss_row,
        &mut miss_uid,
    );
    assert_eq!(res.nuniq, 2);
    assert_eq!(res.nmiss, 3);
    assert_eq!(match_out[3], 0);
    let has_multi = dict_pair_finish_batch(
        &[11, 22],
        false,
        &[0; 30],
        &uniq_slot[..2],
        &miss_row[..3],
        &miss_uid[..3],
        &mut ht,
        &mut match_out,
    );
    assert!(!has_multi);
    assert_eq!(match_out, [11, 22, 11, 0]);

    // Second lookup hits cached entries directly with 0 misses.
    let res2 = dict_pair_lookup_batch(
        &[0, 1],
        &[1, 2],
        2,
        5,
        false,
        &[],
        true,
        &[],
        &[100, 200],
        &mut ht,
        &mut pair_used,
        &mut match_out,
        &mut uniq_attr,
        &mut uniq_code,
        &mut uniq_slot,
        &mut miss_row,
        &mut miss_uid,
    );
    assert_eq!(res2.nuniq, 0);
    assert_eq!(res2.nmiss, 0);
    assert_eq!(&match_out[..2], &[11, 22]);

    let mut dst_u = [0u32; 3];
    gather_u32_indexed(&[10, 20, 30], &[2, 0, 1], &mut dst_u);
    assert_eq!(dst_u, [30, 10, 20]);
    let mut dm_out = [0u32; 2];
    assert!(gather_1key_dim_matches(
        &[5, 6],
        &[0, 1],
        &[0, 1],
        &mut dm_out
    ));
    assert_eq!(dm_out, [5, 6]);

    let mut fact_need = [false; 3];
    let need_e0 = compute_dict_map_needs(
        3,
        true,
        false,
        false,
        &[false, true, false],
        &[0, 3],
        &[],
        &[],
        &[],
        &mut fact_need,
    );
    assert!(need_e0);
    assert_eq!(fact_need, [true, true, false]);
    assert!(compute_dict_use_budget(10, 16, 64, 24, &[8], &[0], &[true]) > 0);
}
