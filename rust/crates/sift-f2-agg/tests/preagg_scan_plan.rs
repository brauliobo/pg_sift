//! Unit tests for safe Rust algorithms migrated from `two_preagg_derived_keys.c`,
//! `two_preagg_derived.c`, `late_stats.c`, `preagg_source.c`, `preagg_stored.c`,
//! `preagg_plan.c`, `scan.c`, `topn.c`, `proj/sort_plan.c`, and `unnest/pg_*.c`.

use sift_f2_agg::agg_topn::{
    DropWorseThanThetaF64Args, DropWorseThanThetaI64Args, drop_worse_than_theta_f64,
    drop_worse_than_theta_i64,
};
use sift_f2_agg::preagg::source_rank::{
    LateStatsBank, LivePartCheck, LivePartEligibleArgs, PartBindSlotAction, PartbindSlotActionArgs,
    PreaggCandBeatsBestArgs, SIFT_COLT_DATE, SIFT_DATEBIN_DAY, SIFT_DATEBIN_MONTH,
    SIFT_DATEBIN_QUARTER, SIFT_DATEBIN_YEAR, SIFT_DERIVED_BATCH_CD, SIFT_DERIVED_GLOBAL_MEMBER,
    SIFT_DERIVED_GRANULE_LINKS, SIFT_DERIVED_PART_PARTIALS, SIFT_EL_COUNT, SIFT_PART_FLAG_UNFROZEN,
    SIFT_PCUBE_PER_FACT, SIFT_PDIM_DATE_DAY, SIFT_PDIM_DATE_MONTH, SIFT_PDIM_DICT32,
    SIFT_PDIM_INT64, SIFT_PDIM_MONTH, SPV_CLEAN, SPV_LIVE_DV, SPV_SETTLED_DV, StoredRankKey,
    VisiblePartCand, analyze_lookup_cubes, collect_global_member_skips, cube_has_cal_leaf,
    cube_has_req_leaf, cube_time_grain, dv_masks_equal, find_lookup_raw_leaf, live_part_eligible,
    live_parts_need_overlay, partbind_slot_action, preagg_base_scan_rows, preagg_cand_beats_best,
    preagg_cand_matches_query, rank_stored_preaggs, select_and_sort_visible_parts,
    stored_try_precheck_reason, whole_part_record_ok,
};
use sift_f2_agg::scan::plan::AGG_DCAP_BLOCK;
use sift_f2_agg::scan::plan::AGG_DCAP_COUNT;
use sift_f2_agg::scan::plan::AGG_DCAP_DIST;
use sift_f2_agg::scan::plan::AGG_DCAP_FILTER;
use sift_f2_agg::scan::plan::SAGG_COUNT;
use sift_f2_agg::scan::plan::SAGG_COUNT_DISTINCT;
use sift_f2_agg::scan::plan::SC_CUBES;
use sift_f2_agg::scan::plan::SC_DICT;
use sift_f2_agg::scan::plan::SC_PAR;
use sift_f2_agg::scan::plan::SC_PIN;
use sift_f2_agg::scan::plan::SC_PREAGG;
use sift_f2_agg::scan::plan::SC_STAT;
use sift_f2_agg::scan::plan::SIFT_COLT_BOOL;
use sift_f2_agg::scan::plan::SIFT_COLT_TEXT;
use sift_f2_agg::scan::plan::SIFT_COLTAG_BOOLEAN;
use sift_f2_agg::scan::plan::SIFT_COLTAG_NUMBER;
use sift_f2_agg::scan::plan::SIFT_COLTAG_STRING;
use sift_f2_agg::scan::plan::copy_vet_slice_mask;
use sift_f2_agg::scan::plan::leaf_json_tag;
use sift_f2_agg::scan::plan::sort_plan_residual_read_rows;
use sift_f2_agg::scan::plan::sort_plan_store_att;
use sift_f2_agg::scan::plan::vec_dict_cap;
use sift_f2_agg::scan::plan::{AggScanShortcutsArgs, agg_scan_shortcuts};
use sift_f2_agg::scan::plan::{SortPlanPathCostsArgs, sort_plan_path_costs};
use sift_f2_agg::two_preagg::derived_bind::{
    BindAggItem, BindDerivedAggItemArgs, BindDimsInput, DerivedListElemLeafArgs,
    DerivedOutputsMatchArgs, MonthDaySubSpan, NnCheckCubeCand, SAGG_C_F64, SAGG_SUM,
    SIFT_DERIVED_LEAF_BASE, SIFT_PAG_HAS_DIM_NULLS_ANY, SIFT_PCUBE_ELEMENTS, SIFT_PCUBE_KIND,
    SIFT_PDIM_NULLFLAG, SIFT_PMEAS_F4, STWO_AGG_BIN_COUNT, STWO_AGG_DIM_COUNT, STWO_AGG_DIST_ATTR,
    STWO_AGG_ELEM_CNT_STAR, STWO_AGG_ELEM_SUM, STWO_AGG_FACT_AVG, STWO_AGG_FACT_COUNT, SVEC_I64,
    SVEC_STRVIEW, bind_derived_agg_item, bind_derived_dims, bind_nn_check_cube,
    build_month_day_spans, cal_grain_unusable, check_derived_schema_incompat, dead_slot,
    derived_list_elem_leaf, derived_outputs_match, output_for_col, output_for_pay,
};
use sift_f2_agg::two_preagg::derived_keys::{
    ConstEqPred, DerivedKeySlotInput, EntityKeyPlan, PG_TEXT_OID, PlanEntityKeyMatchArgs,
    SAGG_J_INNER_EQUI, SAGG_SRC_DIM, SAGG_SRC_ELEM, SIFT_COL_CMP_EQ, const_entity_pred_matches,
    match_derived_key_slots, plan_entity_key_match,
};
use sift_f2_agg::unnest::dict_pair::{
    ComputeDictMapNeedsArgs, DictPairFinishBatchArgs, DictPairLookupBatchArgs, DictPairSlot,
    UDM_PAIR_HT_CAP, compute_dict_map_needs, compute_dict_use_budget, dict_pair_finish_batch,
    dict_pair_lookup_batch, gather_1key_dim_matches, gather_u32_indexed,
};

#[test]
fn derived_bind_outputs_dims_aggs_and_spans() {
    assert_eq!(dead_slot(-1), -1);
    assert_eq!(dead_slot(3), 3);
    assert_eq!(output_for_pay(&[10, 20], &[20, 30], 1), 0);
    assert_eq!(
        output_for_col(&[0], &[1], &[-1, -1], &[10, 20], &[20], 0),
        0
    );
    assert!(derived_outputs_match(DerivedOutputsMatchArgs {
        jexpr_elem_slot: &[0],
        jexpr_dead_pay: &[1],
        resid_dead_pay: &[-1, -1],
        plan_out_attnum: &[10, 20],
        hdr_out_attnum: &[20],
        hdr_raw_key_leaf: &[5],
        raw_elem_cols: 0,
        elem_raw_leaf: &[5, 6],
        elem_phys_leaf: &[5, 6]
    }));
    assert_eq!(
        derived_list_elem_leaf(DerivedListElemLeafArgs {
            mapped: true,
            raw_leaf: 5,
            phys_leaf: 5,
            jexpr_elem_slot: &[0],
            jexpr_dead_pay: &[1],
            resid_dead_pay: &[-1],
            plan_out_attnum: &[10, 20],
            hdr_out_attnum: &[20],
            col: 0
        }),
        SIFT_DERIVED_LEAF_BASE
    );
    assert_eq!(
        derived_list_elem_leaf(DerivedListElemLeafArgs {
            mapped: false,
            raw_leaf: 5,
            phys_leaf: 11,
            jexpr_elem_slot: &[0],
            jexpr_dead_pay: &[1],
            resid_dead_pay: &[-1],
            plan_out_attnum: &[10, 20],
            hdr_out_attnum: &[20],
            col: 0
        }),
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
    let ok_sum = bind_derived_agg_item(BindDerivedAggItemArgs {
        item: &BindAggItem {
            src: STWO_AGG_ELEM_SUM,
            outer_kind: SAGG_SUM,
            arg_cls: SAGG_C_F64,
            meas_phys_leaf: 21,
            ..Default::default()
        },
        fact_agg_blocked: false,
        elem_only: false,
        is_list: true,
        comp_cube: -1,
        enum_used: false,
        nn_meas: -1,
        bin_meas: 0,
        cdim: &cdim,
        meas_leaves: &meas_leaves,
        meas_kinds: &meas_kinds,
    });
    assert_eq!(ok_sum, Some((1, 63)));
    assert_eq!(
        bind_derived_agg_item(BindDerivedAggItemArgs {
            item: &BindAggItem {
                src: STWO_AGG_FACT_COUNT,
                ..Default::default()
            },
            fact_agg_blocked: true,
            elem_only: true,
            is_list: true,
            comp_cube: -1,
            enum_used: false,
            nn_meas: -1,
            bin_meas: 0,
            cdim: &cdim,
            meas_leaves: &meas_leaves,
            meas_kinds: &meas_kinds
        }),
        None
    );
    assert_eq!(
        bind_derived_agg_item(BindDerivedAggItemArgs {
            item: &BindAggItem {
                src: STWO_AGG_BIN_COUNT,
                bin_phys_leaf: 20,
                compiled_bin_ok: true,
                compiled_bin_mask: 63,
                ..Default::default()
            },
            fact_agg_blocked: false,
            elem_only: false,
            is_list: true,
            comp_cube: -1,
            enum_used: false,
            nn_meas: 0,
            bin_meas: 1,
            cdim: &cdim,
            meas_leaves: &meas_leaves,
            meas_kinds: &meas_kinds
        }),
        Some((-1, 31))
    );
    assert_eq!(
        bind_derived_agg_item(BindDerivedAggItemArgs {
            item: &BindAggItem {
                src: STWO_AGG_DIM_COUNT,
                ecol: 0,
                ..Default::default()
            },
            fact_agg_blocked: false,
            elem_only: false,
            is_list: true,
            comp_cube: -1,
            enum_used: false,
            nn_meas: -1,
            bin_meas: 0,
            cdim: &cdim,
            meas_leaves: &meas_leaves,
            meas_kinds: &meas_kinds
        }),
        Some((-1, 63))
    );
    assert_eq!(
        bind_derived_agg_item(BindDerivedAggItemArgs {
            item: &BindAggItem {
                src: STWO_AGG_ELEM_CNT_STAR,
                outer_kind: SAGG_SUM,
                agg_fclause: 1,
                ..Default::default()
            },
            fact_agg_blocked: false,
            elem_only: true,
            is_list: true,
            comp_cube: -1,
            enum_used: false,
            nn_meas: -1,
            bin_meas: 0,
            cdim: &cdim,
            meas_leaves: &meas_leaves,
            meas_kinds: &meas_kinds
        }),
        None
    );
    assert_eq!(
        bind_derived_agg_item(BindDerivedAggItemArgs {
            item: &BindAggItem {
                src: STWO_AGG_FACT_AVG,
                meas_phys_leaf: 20,
                ..Default::default()
            },
            fact_agg_blocked: false,
            elem_only: false,
            is_list: false,
            comp_cube: -1,
            enum_used: false,
            nn_meas: -1,
            bin_meas: 0,
            cdim: &cdim,
            meas_leaves: &meas_leaves,
            meas_kinds: &meas_kinds
        }),
        None
    );
    assert_eq!(
        bind_derived_agg_item(BindDerivedAggItemArgs {
            item: &BindAggItem {
                src: STWO_AGG_DIST_ATTR,
                has_bin: true,
                bin_phys_leaf: 20,
                compiled_bin_ok: true,
                compiled_bin_mask: 45,
                ..Default::default()
            },
            fact_agg_blocked: false,
            elem_only: false,
            is_list: true,
            comp_cube: -1,
            enum_used: false,
            nn_meas: 0,
            bin_meas: 1,
            cdim: &cdim,
            meas_leaves: &meas_leaves,
            meas_kinds: &meas_kinds
        }),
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
        false,
        false,
        false,
        false,
        false,
        true,
        AggScanShortcutsArgs {
            has_bq: false,
            has_ext: false,
            star_ok: false,
            part_whole: true,
            tid_range: false,
            has_cpu_rows: false,
            nkeys: 0,
            chunked: false,
            can_part_dict: true,
        },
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
    let (scost, tcost) = sort_plan_path_costs(SortPlanPathCostsArgs {
        is_table: true,
        is_ios: false,
        base_rows: 10.0,
        read_rows: 50.0,
        cpu_operator_cost: 0.0025,
        cpu_tuple_cost: 0.01,
        table_fetch_cost_per_row: 0.2,
        index_fetched_pages: 0.0,
        allvisfrac: 0.0,
        spc_random: 4.0,
    });
    assert!((scost - 0.35).abs() < 1e-9);
    assert!((tcost - (0.35 + 0.5 + 10.0)).abs() < 1e-9);
    assert_eq!(sort_plan_store_att(false, 5, &[3, 7], 7), 2);

    // TopN non-null theta pruning for i64 and f64.
    let mut cand_i = [0b1111u64];
    let pruned_i = drop_worse_than_theta_i64(DropWorseThanThetaI64Args {
        cand: &mut cand_i,
        vals: &[10, 20, 30, 5],
        isnull: &[false, true, false, false],
        n: 4,
        th: 15,
        desc: false,
        nulls_first: true,
        strict: true,
    });
    // ASC NULLS FIRST strict: keeps < 15 (rows 0, 3) and NULLs (row 1); drops row 2 (30).
    assert_eq!(pruned_i, 1);
    assert_eq!(cand_i[0], 0b1011);

    let mut cand_f = [0b1111u64];
    let th_f = 15.0_f64.to_bits() as i64;
    let pruned_f = drop_worse_than_theta_f64(DropWorseThanThetaF64Args {
        cand: &mut cand_f,
        vals: &[10.0, 25.0, f64::NAN, 15.0],
        isnull: &[false, false, false, false],
        n: 4,
        th: th_f,
        desc: true,
        nulls_first: false,
        strict: true,
    });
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
    let res = dict_pair_lookup_batch(DictPairLookupBatchArgs {
        pidx: &[0, 1, 0, 2],
        codes_out: &[1, 2, 1, 9],
        m: 4,
        dict_n: 5,
        has_kexpr: false,
        kexpr_valid: &[],
        attr_all_valid: true,
        attr_valid: &[],
        attr_vals: &[100, 200, 300],
        pair_ht: &mut ht,
        pair_used: &mut pair_used,
        match_out: &mut match_out,
        uniq_attr: &mut uniq_attr,
        uniq_code: &mut uniq_code,
        uniq_slot: &mut uniq_slot,
        miss_row: &mut miss_row,
        miss_uid: &mut miss_uid,
    });
    assert_eq!(res.nuniq, 2);
    assert_eq!(res.nmiss, 3);
    assert_eq!(match_out[3], 0);
    let has_multi = dict_pair_finish_batch(DictPairFinishBatchArgs {
        mmatch: &[11, 22],
        unique_keys: false,
        dim_next: &[0; 30],
        uniq_slot: &uniq_slot[..2],
        miss_row: &miss_row[..3],
        miss_uid: &miss_uid[..3],
        pair_ht: &mut ht,
        match_out: &mut match_out,
    });
    assert!(!has_multi);
    assert_eq!(match_out, [11, 22, 11, 0]);

    // Second lookup hits cached entries directly with 0 misses.
    let res2 = dict_pair_lookup_batch(DictPairLookupBatchArgs {
        pidx: &[0, 1],
        codes_out: &[1, 2],
        m: 2,
        dict_n: 5,
        has_kexpr: false,
        kexpr_valid: &[],
        attr_all_valid: true,
        attr_valid: &[],
        attr_vals: &[100, 200],
        pair_ht: &mut ht,
        pair_used: &mut pair_used,
        match_out: &mut match_out,
        uniq_attr: &mut uniq_attr,
        uniq_code: &mut uniq_code,
        uniq_slot: &mut uniq_slot,
        miss_row: &mut miss_row,
        miss_uid: &mut miss_uid,
    });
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
    let need_e0 = compute_dict_map_needs(ComputeDictMapNeedsArgs {
        ncols: 3,
        eused0: true,
        force_all_fact: false,
        has_rslot_elem_use: false,
        nan_refused: &[false, true, false],
        direct_slots: &[0, 3],
        non_dict_dim_fslots: &[],
        on_dim_rslots: &[],
        all_rslots: &[],
        fact_need: &mut fact_need,
    });
    assert!(need_e0);
    assert_eq!(fact_need, [true, true, false]);
    assert!(compute_dict_use_budget(10, 16, 64, 24, &[8], &[0], &[true]) > 0);
}
