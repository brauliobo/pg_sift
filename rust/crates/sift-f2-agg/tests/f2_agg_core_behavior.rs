//! Behavioral unit tests for the safe Rust Format 2 aggregate, map-preagg,
//! two-preagg, scan-fill, live-overlay, and core preagg binding engines.

use sift_f2_agg::map_preagg::contract_emit::{
    ElemWorkEstArgs, PlanCubeInfo, PlanMapAgg, PreopenMemZoneEvalArgs, SAGG_C_BOOL, SAGG_C_F64,
    SAGG_C_I32, SAGG_C_I64, SAGG_C_NONE, SAGG_C_TEXT, SAGG_COUNT, SAGG_COUNT_DISTINCT,
    SAGG_COUNT_ROWS, SAGG_COUNT_STAR, SAGG_GROUPING, SAGG_SRC_ELEM, SIFT_PCUBE_ELEM_ENUM,
    SIFT_PCUBE_ELEM_ENUM_NN, SIFT_PCUBE_ELEMENTS, SIFT_PCUBE_PER_FACT, SIFT_PDIM_DICT32,
    SIFT_PDIM_INT64, SIFT_PMEAS_F4, SPK_F64, SPK_INT, SPO_EQ, SPO_GE, SPO_GT, SPO_IS_NULL, SPO_LE,
    SPO_LT, SPO_NE, SPO_NOT_NULL, agg_class_for_oid, bin_pred_mask, budget_dominated_eval,
    compute_bin_direct_masks, elem_cube_beats_raw, elem_cube_per_cell, elem_raw_budget,
    elem_work_est, enum_cube_ready, plan_cube_matches_map_core, preopen_mem_zone_eval,
    select_best_plan_cube, validate_bin_aggs,
};
use sift_f2_agg::map_preagg::fold_cover::{
    ClassifyMapDateZoneArgs, MapGroupDistAggsArgs, MapSpecRingCache, MapSpecRingEntry,
    classify_map_date_zone, dim_add_req_leaf, ldim_hash_probe, map_bin_direct_counts,
    map_bin_mask_sum, map_can_try_fast_stored, map_group_dist_aggs, map_rows_count_tag,
    map_should_skip_stored_cand, select_best_int_in_pred, select_combine_date_spans, star_mix64,
};
use sift_f2_agg::preagg::core_bind::{
    ASRC_DIM, ASRC_DIM_DIST, ASRC_DIST, ASRC_HLL, ASRC_MEAS, ASRC_NONE, ASRC_ROWS, BOOLOID,
    ColDefInfo, FLOAT8OID, INT4OID, NUMERICOID, PreaggBindAggInput, SAGG_BOOL_OR, SAGG_GEN_PG,
    SAGG_MIN, SAGG_SUM, SIFT_COL_CMP_GE, SIFT_COLD_ASTEXT, SIFT_COLD_LOSSY, SIFT_COLK_SCALAR,
    SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLT_BOOL, SIFT_COLT_INT8, SIFT_COLT_TEXT,
    SIFT_PDIM_NULLFLAG, SIFT_PMEAS_NUM64, TEXTOID, bind_preagg_agg_core, find_cube_dim,
    find_cube_meas, hybrid_range_pred_ok, preagg_dict_gen, preagg_excl_subtractable,
    preagg_finish_slug, preagg_part_cube_better, preagg_path_count, preagg_path_measure,
    preagg_row_dim,
};
use sift_f2_agg::preagg::live_engine::{
    CheckLiveCubeSupportedArgs, ComputeLiveOverlayReserveArgs, LivePatchVal,
    check_live_cube_supported, collect_live_delta_with_prior, compute_live_overlay_reserve,
    filter_non_dead_rows, live_dim_transform, pag_bin_f8, pag_bin_i64, patch_vals_equal,
};
use sift_f2_agg::scan::fill_engine::{
    agg_class_vec_type, aggregate_raise_masks, col_is_elided, col_only_gated,
    collect_col_deferred_leaves, dict_batch_stat_flags, find_first_raising_col, first_set_row,
    intersect_valid_with_mask, json_type_name,
};
use sift_f2_agg::two_preagg::comp_exec::{
    STWO_AGG_ELEM_CNT_STAR, TwoGranSet, TwoInitDistSlotsArgs, TwoNeedNnElemsArgs, comp_index_build,
    comp_index_probe, comp_index_table_size, enum_hash_slot_count, lookup_advance_cartesian,
    lookup_common_distinct, lookup_row_mult, two_bin_count_sum, two_ctx_needs_hybrid_month,
    two_dist_span_ok, two_init_dist_slots, two_join_zero_key_ok, two_need_nn_elems,
    two_plan_mult_invariant,
};
use sift_f2_agg::two_preagg::fold_engine::{
    TwoAcc, TwoAggDesc, TwoFoldHost, finalize_two_cell_acc, run_emit_reduced, run_fold_cells,
    scale_two_accs,
};
use sift_f2_agg::two_preagg::shared_coord::{
    DecideWholePartStepArgs, GranuleStepInput, SharedGranKey, SharedPartKey, SharedPartVal,
    SharedSelKey, SharedStepAction, TwoSharedCacheState, bail_paired_arms, cov_ht_next_cap,
    cov_insert_one, cov_rehash, decide_granule_step, decide_whole_part_step, month_plans_equal,
    months_to_day_bounds, recompute_active_arms,
};
use sift_vec::VEC_WORDS;

#[test]
fn two_gran_set_and_companion_index() {
    let mut gs = TwoGranSet::new();
    gs.add(10, 100, 3);
    assert!(gs.contains(10, 100, false, 3));
    assert!(!gs.contains(10, 100, false, 4));
    assert!(!gs.contains(10, 100, true, 999));
    gs.add(10, 100, u32::MAX);
    assert!(gs.contains(10, 100, true, 999));
    assert!(gs.contains(10, 100, false, 4));
    assert!(!gs.contains(11, 100, true, 0));

    let sz = comp_index_table_size(5);
    assert!(sz.is_power_of_two() && sz >= 16);
    let cells = [(7u64, 0u16, 10i64, 20i64), (11, 0, 10, 21), (13, 1, 0, 20)];
    let mut slots = vec![-1i32; sz as usize];
    comp_index_build(3, 1, 1, &[0], &mut slots, |c| {
        let (cnt, nm, k0, k1) = cells[c as usize];
        let mut ks = [0i64; 16];
        ks[0] = k0;
        ks[1] = k1;
        (cnt, nm, ks)
    });
    let read_probe = |c: u32| {
        let (cnt, nm, k0, k1) = cells[c as usize];
        let mut ks = [0i64; 16];
        ks[0] = k0;
        ks[1] = k1;
        (nm, ks, cnt)
    };
    assert_eq!(
        comp_index_probe(1, 1, &[0], &slots, 0, &[10], 21, read_probe),
        11
    );
    assert_eq!(
        comp_index_probe(1, 1, &[0], &slots, 0, &[10], 99, read_probe),
        0
    );

    assert_eq!(
        enum_hash_slot_count(&[1, 42, 0, 0], &[5, 7, 0, 0], None, 42),
        7
    );
    assert_eq!(
        enum_hash_slot_count(&[1, 42, 0, 0], &[5, 7, 0, 0], Some(&[3, 4, 0, 0]), 42),
        4
    );
}

#[test]
fn two_lookup_cartesian_and_dist_helpers() {
    let head = [1u32, 0, 0, 0];
    let next = [2u32, 0];
    assert!(!lookup_common_distinct(
        false,
        0b11,
        0b01,
        &head,
        &next,
        |_, _, mask| mask == 0b01
    ));
    assert!(lookup_common_distinct(
        true,
        1,
        1,
        &head,
        &next,
        |_, _, _| true
    ));
    assert_eq!(
        lookup_row_mult(false, &next, 1, 1, |a, b, _| a == b || (a == 0 && b == 1)),
        2
    );

    let first = [1u32, 10];
    let mut row = [1u32, 10];
    let mut mult = [1u32, 1];
    let adv = lookup_advance_cartesian(
        0b11,
        &first,
        &mut row,
        &mut mult,
        |d, r| if d == 1 && r == 10 { 11 } else { 0 },
        |_, a, b| a == b,
        |_, _| 2,
    );
    assert_eq!(adv, Some(4));
    assert_eq!(row, [1, 11]);

    assert_eq!(two_bin_count_sum(&[1, 2, 3, 4, 5], 0b10_0001, 20), 6);
    assert_eq!(two_dist_span_ok(0, 640, 600, 1024, 64, 4096), 640);
    assert_eq!(two_dist_span_ok(0, 100, 0, 512, 64, 4096), 0);
    assert!(two_ctx_needs_hybrid_month(
        true,
        false,
        0,
        &[true, false],
        &[true, false]
    ));
    assert!(two_plan_mult_invariant(&[1, 2]));
    assert!(two_join_zero_key_ok(1, false, 1, 0));
    assert!(!two_join_zero_key_ok(1, true, 1, 0));

    let mut set_slot = [-1i8; 24];
    let mut out_dim = [0u8; 8];
    let mut out_bin = [0u8; 8];
    let mut out_cap = [0u32; 8];
    let nsets = two_init_dist_slots(TwoInitDistSlotsArgs {
        naggs: 2,
        nbins: 1,
        has_bin_meas: false,
        dist_mode: &[3, 3],
        dist_idx: &[0, 0],
        bin_mask: &[0, 0],
        dist_cap: &[64, 64],
        set_slot: &mut set_slot,
        out_dim: &mut out_dim,
        out_bin: &mut out_bin,
        out_cap: &mut out_cap,
    });
    assert_eq!(nsets, 1);
    assert!(!two_need_nn_elems(TwoNeedNnElemsArgs {
        agg_src: &[0],
        agg_has_bin: &[false],
        agg_fclause: &[0],
        pb_meas: &[-1],
        pb_dist_mode: &[0],
        nn_meas: -1,
        bin_meas: 0,
        enum_used: false,
        has_nn_enum: false
    }));
}

#[test]
fn two_shared_cache_and_step_coordination() {
    let mut st = TwoSharedCacheState::new();
    let pk = SharedPartKey {
        relid: 1,
        derived_gen: 7,
        sec_tag: 2,
    };
    st.part_put(
        pk,
        SharedPartVal {
            part_ptr: 11,
            derived_ptr: 22,
            pp_ptr: 33,
        },
    );
    assert_eq!(st.part_get(pk).map(|v| v.pp_ptr), Some(33));

    let gk = SharedGranKey {
        relid: 1,
        part_gen: 7,
        sec_tag: 2,
        cube: 0,
        slot: 3,
        spec_key: 9,
    };
    st.payload_put(gk, 100);
    assert_eq!(st.payload_get(gk), Some(100));

    let sk = SharedSelKey {
        gran: gk,
        nn_meas: -1,
        is_list: false,
        use_vq_cells: false,
        partial: false,
        nmonths: 0,
        mapped_notnull: 0,
    };
    st.sel_put(sk, 200);
    assert_eq!(st.sel_get(sk), Some(200));

    let mut unref_p = Vec::new();
    let mut unref_s = Vec::new();
    st.reset_granule_caches(
        |p| unref_p.push(p),
        |p| unref_s.push(p),
        |_| {},
        |_| {},
        |_| {},
    );
    assert_eq!(unref_p, vec![100]);
    assert_eq!(unref_s, vec![200]);

    let cap = cov_ht_next_cap(5);
    let mut ht = vec![0u32; cap];
    cov_rehash(&[(10, 1), (10, 2)], &mut ht);
    cov_insert_one(&mut ht, 20, 0, 3);
    assert!(ht.contains(&1) && ht.contains(&2) && ht.contains(&3));

    let mut dlo = [0i32; 1];
    let mut dhi = [0i32; 1];
    months_to_day_bounds(&[0], &mut dlo, &mut dhi);
    assert!(dhi[0] >= dlo[0] + 27);
    assert!(month_plans_equal(true, 3, &[0, 1], true, 3, &[0, 1]));
    assert!(!month_plans_equal(true, 3, &[0, 1], false, 3, &[0, 1]));

    let mut bailed = [true, false];
    let mut active = [false, true];
    bail_paired_arms(&mut bailed, &mut active, &[1, 1], &[0, 1]);
    assert_eq!(active, [false, false]);
    assert_eq!(recompute_active_arms(&[false, true, true]), (1, 2, 0b110));

    let mut act = [true, true];
    let mut bld = [false, false];
    let mut missed = [false, false];
    let inp = GranuleStepInput {
        deferred_stream: false,
        has_cov: true,
        cov_any_covered: false,
        allow_bail_all: false,
        any_partial: false,
        any_data_rej: false,
        same_cov: true,
        n_active: 2,
        n_ok: 2,
        first_ok: 0,
        ok_mask: 0b11,
        lead_idx: 0,
        lead_ok: true,
    };
    let out = decide_granule_step(
        inp,
        &mut act,
        &mut bld,
        &mut missed,
        &[false, false],
        &[0, 0],
        &[0, 0],
    );
    assert_eq!(out.action, SharedStepAction::ReturnNormal);

    let wout = decide_whole_part_step(DecideWholePartStepArgs {
        deferred_stream: false,
        has_cov: true,
        cov_any_covered: false,
        allow_bail_all: false,
        all_ok_in: true,
        same_cov: true,
        _any_partial: false,
        any_data_rej: false,
        first_ok_in: 0,
        ok_mask_in: 0b11,
        lead_idx_in: 0,
        active: &mut act,
        arm_bailed: &mut bld,
        data_rejected: &[false, false],
        arm_whole_done: &[true, true],
        pair_ok: &[0, 0],
        pair_check: &[0, 0],
    });
    assert_eq!(wout.action, SharedStepAction::ReturnNormal);
}

#[test]
fn whole_part_step_partial_cov_does_not_bail_paired_arms() {
    // 3-arm cohort: arms 0 & 1 are paired (e.g. categories + subcategories), arm 2 is overall.
    // On part 0 (cov_any_covered == false), arm 0 hits a local granule data miss while deferred
    // streaming is enabled and no partial month occurred. can_partial_cov must prevent permanent
    // bailing of arm 0 and its paired partner arm 1.
    let mut act = [true, true, true];
    let mut bld = [false, false, false];
    let out = decide_whole_part_step(DecideWholePartStepArgs {
        deferred_stream: true,
        has_cov: true,
        cov_any_covered: false,
        allow_bail_all: true,
        all_ok_in: false,
        same_cov: true,
        _any_partial: false,
        any_data_rej: true,
        first_ok_in: 1,
        ok_mask_in: 0b110,
        lead_idx_in: 0,
        active: &mut act,
        arm_bailed: &mut bld,
        data_rejected: &[true, false, false],
        arm_whole_done: &[false, true, true],
        pair_ok: &[1, 1, 0],
        pair_check: &[0, 1, 0],
    });
    assert_eq!(act, [true, true, true]);
    assert_eq!(bld, [false, false, false]);
    assert_eq!(out.action, SharedStepAction::DisableDeferred);
    assert!(!out.new_lead_ok);

    // Same setup when all 3 arms hit a part-0 local data miss: must not BailAllReturnFalse.
    let mut act_all = [true, true, true];
    let mut bld_all = [false, false, false];
    let out_all = decide_whole_part_step(DecideWholePartStepArgs {
        deferred_stream: true,
        has_cov: true,
        cov_any_covered: false,
        allow_bail_all: true,
        all_ok_in: false,
        same_cov: true,
        _any_partial: false,
        any_data_rej: true,
        first_ok_in: -1,
        ok_mask_in: 0,
        lead_idx_in: 0,
        active: &mut act_all,
        arm_bailed: &mut bld_all,
        data_rejected: &[true, true, true],
        arm_whole_done: &[false, false, false],
        pair_ok: &[1, 1, 0],
        pair_check: &[0, 1, 0],
    });
    assert_eq!(act_all, [true, true, true]);
    assert_eq!(bld_all, [false, false, false]);
    assert_eq!(out_all.action, SharedStepAction::ReturnNormal);
    assert!(!out_all.new_lead_ok);

    // Control: when deferred_stream is false (can_partial_cov is false), arm 0 and paired arm 1
    // still bail cleanly and arm 2 becomes lead.
    let mut act_ctrl = [true, true, true];
    let mut bld_ctrl = [false, false, false];
    let out_ctrl = decide_whole_part_step(DecideWholePartStepArgs {
        deferred_stream: false,
        has_cov: true,
        cov_any_covered: false,
        allow_bail_all: true,
        all_ok_in: false,
        same_cov: true,
        _any_partial: false,
        any_data_rej: true,
        first_ok_in: 1,
        ok_mask_in: 0b110,
        lead_idx_in: 0,
        active: &mut act_ctrl,
        arm_bailed: &mut bld_ctrl,
        data_rejected: &[true, false, false],
        arm_whole_done: &[false, true, true],
        pair_ok: &[1, 1, 0],
        pair_check: &[0, 1, 0],
    });
    assert_eq!(act_ctrl, [false, false, true]);
    assert_eq!(bld_ctrl, [true, true, false]);
    assert_eq!(out_ctrl.new_lead_idx, 2);
    assert_eq!(out_ctrl.action, SharedStepAction::ReturnNormal);
}

struct MockFoldHost {
    emitted: Vec<u32>,
    pushed: Vec<(u32, u32)>,
}

impl TwoFoldHost for MockFoldHost {
    fn has_err(&self) -> bool {
        false
    }
    fn batch_reset(&mut self) {}
    fn emit_cells(&mut self, n: u32) {
        self.emitted.push(n);
    }
    fn emit_dist_batch(&mut self, _aggs: &[i32], _n: u32) {}
    fn clear_period_row(&mut self) {}
    fn copy_reduced_group(&mut self, g: u32, n: u32) {
        self.pushed.push((g, n));
    }
    fn has_spine(&self) -> bool {
        false
    }
    fn spine_depends_expand(&self) -> bool {
        false
    }
    fn match_cell(&mut self, _c: u32, cmatch_out: &mut u32) -> bool {
        *cmatch_out = 1;
        true
    }
    fn spine_probe_cached(&mut self, _c: u32) -> Option<u32> {
        None
    }
    fn spine_probe_begin(&mut self, _c: u32) {}
    fn spine_probe_next(&mut self) -> bool {
        false
    }
    fn set_period_idx(&mut self, _p: u32) {}
    fn lookup_next(&mut self) -> bool {
        false
    }
    fn push_cell_row(&mut self, c: u32, _spine: u32, n: u32) {
        self.pushed.push((c, n));
    }
    fn push_dist_chunk(&mut self, _c: u32, _s: u32, _n: u32, _off: u32, _take: u32) {}
    fn dist_set_vtype(&mut self, _vtype: u32) {}
    fn dist_zone_const(&mut self, _j: usize) -> Option<i64> {
        None
    }
    fn dist_prepare_list(&mut self, _j: usize) -> u32 {
        0
    }
    fn dist_prep_scalar_cell(
        &mut self,
        _c: u32,
        _mode: u8,
        _d: i32,
        _hb: bool,
        _bm: u8,
        _zval: i64,
    ) -> bool {
        false
    }
    fn dist_prep_list_cell(&mut self, _c: u32, _d: i32, _b: i32, _is_str: bool, _cap: u32) -> u32 {
        0
    }
}

#[test]
fn two_fold_engine_and_acc_scaling() {
    let mut host = MockFoldHost {
        emitted: Vec::new(),
        pushed: Vec::new(),
    };
    run_emit_reduced(&mut host, 3);
    assert_eq!(host.emitted, vec![3]);
    assert_eq!(host.pushed.len(), 3);

    host.emitted.clear();
    host.pushed.clear();
    run_fold_cells(&mut host, &[5, 9], false);
    assert_eq!(host.emitted, vec![2]);
    assert_eq!(host.pushed, vec![(5, 0), (9, 1)]);

    let desc = TwoAggDesc {
        src: STWO_AGG_ELEM_CNT_STAR,
        bin_mask: 0,
        rewrite_dist_id: true,
        outer_kind: SAGG_COUNT_STAR,
        arg_cls: SAGG_C_I64,
        ecol: -1,
        meas: -1,
        fclause: 0,
    };
    let mut accs = [TwoAcc {
        n: 4,
        v0: 10,
        v1: 0,
    }];
    assert!(scale_two_accs(&[desc], &mut accs, false, 3));
    assert_eq!(accs[0].v0, 30);
    let dist_desc = TwoAggDesc {
        outer_kind: SAGG_COUNT_DISTINCT,
        ..desc
    };
    finalize_two_cell_acc(&dist_desc, true, &mut accs[0]);
    assert_eq!((accs[0].n, accs[0].v0), (0, 0));
}

#[test]
fn map_contract_emit_and_fold_cover() {
    assert_eq!(agg_class_for_oid(INT4OID), SAGG_C_I32);
    assert_eq!(agg_class_for_oid(NUMERICOID), SAGG_C_I64);
    assert_eq!(agg_class_for_oid(FLOAT8OID), SAGG_C_F64);
    assert_eq!(agg_class_for_oid(BOOLOID), SAGG_C_BOOL);
    assert_eq!(agg_class_for_oid(TEXTOID), SAGG_C_TEXT);
    assert_eq!(agg_class_for_oid(999_999), SAGG_C_NONE);

    let cube = PlanCubeInfo {
        flags: SIFT_PCUBE_ELEMENTS
            | SIFT_PCUBE_PER_FACT
            | SIFT_PCUBE_ELEM_ENUM
            | SIFT_PCUBE_ELEM_ENUM_NN,
        ndims: 2,
        nmeasures: 1,
        ndistinct: 1,
        bin_meas: 1,
        dim_leaf: &[1, 2],
        dim_kind: &[SIFT_PDIM_DICT32, SIFT_PDIM_INT64],
        meas_leaf: &[3],
        meas_kind: &[SIFT_PMEAS_F4],
        dist_leaf: &[4],
    };
    let aggs = [
        PlanMapAgg {
            kind: SAGG_COUNT_STAR,
            arg_src: SAGG_SRC_ELEM,
            arg_slot: -1,
            arg_cls: SAGG_C_I64,
            dist_leaf: -1,
            fclause: 0,
            dist_nn_slot: -1,
        },
        PlanMapAgg {
            kind: SAGG_COUNT_DISTINCT,
            arg_src: SAGG_SRC_ELEM,
            arg_slot: 0,
            arg_cls: SAGG_C_I64,
            dist_leaf: 4,
            fclause: 0,
            dist_nn_slot: -1,
        },
        PlanMapAgg {
            kind: SAGG_COUNT_ROWS,
            arg_src: SAGG_SRC_ELEM,
            arg_slot: -1,
            arg_cls: SAGG_C_I64,
            dist_leaf: -1,
            fclause: 0,
            dist_nn_slot: -1,
        },
    ];
    assert!(plan_cube_matches_map_core(
        &cube,
        SIFT_PCUBE_ELEMENTS,
        &[1, 3],
        0b01,
        0,
        -1,
        &aggs
    ));
    assert_eq!(enum_cube_ready(cube.flags, 1, -1, -1), Some(false));

    let cuts = [6.0, 8.0];
    assert_eq!(
        bin_pred_mask(SPO_GE, SPK_F64, 0, 8.0, true, cuts),
        Some(0b01_1000)
    );
    assert_eq!(
        bin_pred_mask(SPO_LT, SPK_F64, 0, 6.0, true, cuts),
        Some(0b00_0001)
    );
    assert_eq!(
        bin_pred_mask(SPO_IS_NULL, SPK_INT, 0, 0.0, true, cuts),
        Some(0b10_0000)
    );
    assert_eq!(
        bin_pred_mask(SPO_NOT_NULL, SPK_INT, 0, 0.0, true, cuts),
        Some(0b01_1111)
    );
    assert_eq!(
        bin_pred_mask(SPO_EQ, SPK_F64, 0, 6.0, true, cuts),
        Some(0b00_0010)
    );
    assert_eq!(
        bin_pred_mask(SPO_LE, SPK_F64, 0, 6.0, true, cuts),
        Some(0b00_0011)
    );
    assert_eq!(
        bin_pred_mask(SPO_GT, SPK_F64, 0, 8.0, true, cuts),
        Some(0b01_0000)
    );
    assert_eq!(bin_pred_mask(SPO_GT, SPK_F64, 0, 7.0, true, cuts), None);
    assert_eq!(
        bin_pred_mask(SPO_NE, SPK_F64, 0, 8.0, true, cuts),
        Some(0b01_0111)
    );
    assert_eq!(bin_pred_mask(SPO_NE, SPK_F64, 0, 7.0, true, cuts), None);

    let mut meas = [-1i32, 0];
    assert!(validate_bin_aggs(
        &[SAGG_COUNT_STAR, SAGG_COUNT],
        &[1, 0],
        0,
        16,
        0b10,
        &mut meas
    ));
    let mut bmasks = [0u8; 2];
    compute_bin_direct_masks(
        &[1, 0],
        &[0b00_1100],
        0b01_1111,
        &meas,
        16,
        false,
        &mut bmasks,
    );
    assert_eq!(bmasks[0], 0b00_1100);

    assert!(budget_dominated_eval(&[cube], &[cube], &[1]));
    let mz = preopen_mem_zone_eval(PreopenMemZoneEvalArgs {
        zmin: 10,
        zmax: 20,
        znnull: 0,
        mem_min: 10,
        mem_max: 20,
        mem_nkeys: 5,
        exact_vals: None,
        in_ov: None,
    });
    assert!(mz.key_frac > 0.0);
    assert_eq!(
        select_best_plan_cube(&[true, true], &[0, 0], &[1, 0], &[50.0, 20.0]),
        Ok(1)
    );
    assert!(elem_cube_per_cell(2, &[SIFT_PDIM_DICT32, SIFT_PDIM_INT64], false) > 0.0);
    assert!(elem_raw_budget(1000, 0.5, 2.0) > 0.0);
    assert!(
        elem_work_est(ElemWorkEstArgs {
            ndims: 2,
            dim_kind: &[SIFT_PDIM_DICT32, SIFT_PDIM_INT64],
            base_rows: 1000,
            match_frac: 0.5,
            row_elems: 2.0,
            kept_cells: 10.0,
            matched_cells: None,
            has_dist: false
        })
        .0 > 0.0
    );
    assert!(elem_cube_beats_raw(
        2,
        &[SIFT_PDIM_DICT32, SIFT_PDIM_INT64],
        10,
        5000,
        1000,
        false
    ));

    // Exact SplitMix64 match with C `sift_star_mix64`
    assert_eq!(star_mix64(0), 0xe220_a839_7b1d_cdaf);
    let mut head = [0u32; 8];
    let kh = star_mix64(42u64);
    let h = star_mix64(kh);
    head[(h as usize) & 7] = 1;
    assert_eq!(
        ldim_hash_probe(1, 8, &head, 42, |r0, _, k| r0 == 0 && k == 42),
        1
    );

    let mut ring = MapSpecRingCache::new(2);
    ring.insert(MapSpecRingEntry {
        oid: 1,
        base_oid: 2,
        inval: 3,
        cid: 4,
        ok: true,
        group_leaf: 5,
        gran: 1,
        layout: 99u8,
    });
    assert_eq!(ring.lookup(1, 2, 3, 4).map(|e| e.layout), Some(99));

    let mut rls = [0i32; 4];
    let mut strs = [false; 4];
    let mut minvs = [false; 4];
    let mut nreq = 0usize;
    assert_eq!(
        dim_add_req_leaf(&mut rls, &mut strs, &mut minvs, &mut nreq, 7, false, true),
        0
    );
    assert_eq!(
        dim_add_req_leaf(&mut rls, &mut strs, &mut minvs, &mut nreq, 7, false, false),
        0
    );
    assert_eq!(nreq, 1);

    let best_in =
        select_best_int_in_pred(&[true, true], &[1, 2], &[50, 5], &[0, 10], &[100, 20]).unwrap();
    assert_eq!(best_in.pred_idx, 1);

    let d_all = classify_map_date_zone(ClassifyMapDateZoneArgs {
        unaligned_date_span: true,
        date_preds_zall: false,
        has_date_zone: true,
        z_nnull: 0,
        gmin: 10,
        gmax: 50,
        interior_lo: 20,
        interior_hi: 40,
        boundary_lo: &[10, 41],
        boundary_hi: &[19, 50],
    });
    assert!(d_all.prefer_month && !d_all.try_combine);
    let d = classify_map_date_zone(ClassifyMapDateZoneArgs {
        unaligned_date_span: true,
        date_preds_zall: false,
        has_date_zone: true,
        z_nnull: 0,
        gmin: 5,
        gmax: 55,
        interior_lo: 20,
        interior_hi: 40,
        boundary_lo: &[10, 41],
        boundary_hi: &[19, 50],
    });
    assert!(d.try_combine);
    let (slo, shi, wm, ns) = select_combine_date_spans(true, 10, 50, 20, 40, &[10, 41], &[19, 50]);
    assert_eq!((ns, wm[0], slo[0], shi[0]), (3, true, 20, 40));
    assert!(map_can_try_fast_stored(
        true, true, true, false, false, false, false
    ));
    assert!(map_should_skip_stored_cand(
        false,
        2,
        1 << 2,
        false,
        false,
        false,
        false
    ));

    let mut seen = [false; 3];
    let mut grp = [0i32; 3];
    assert_eq!(
        map_group_dist_aggs(MapGroupDistAggsArgs {
            start: 0,
            dist_mode: &[1, 2, 1],
            dist_idx: &[0, 0, 0],
            dist_str: &[false; 3],
            dist_nn_meas: &[-1; 3],
            vtypes: &[2; 3],
            seen: &mut seen,
            out_aggs: &mut grp
        }),
        2
    );
    let (bcnt, wcnt) = map_bin_direct_counts(&[1, 2, 3, 4, 5], 20, 0b00_0011).unwrap();
    assert_eq!((wcnt, map_bin_mask_sum(&bcnt, 0b10_0001)), (3, 6));
    let (t0, t1) = map_rows_count_tag(1234, 1);
    assert_eq!(t0 & 1, 0);
    assert_eq!(t1 & 1, 1);
}

#[test]
fn scan_fill_live_and_core_bind_engines() {
    assert_eq!(json_type_name(true, 0, 0), None);
    assert_eq!(json_type_name(false, 2, 0), Some(b"number".as_slice()));
    assert!(col_only_gated(0b10, false, false, 1, false, false));
    assert!(col_is_elided(false, 0b10, 0b10));
    assert_eq!(dict_batch_stat_flags(0b111), (true, true, true));

    let mut v = [0xFFu64];
    intersect_valid_with_mask(&mut v, &[0x0F], true);
    assert_eq!(v[0], 0x0F);

    let mut leaves = [0i32; 8];
    let nl = collect_col_deferred_leaves(
        5,
        -1,
        -1,
        false,
        false,
        false,
        &[1, 2],
        |_, _| true,
        &mut leaves,
    );
    assert_eq!(&leaves[..nl], &[5, 1, 2]);

    let mut rrows = [0u64; VEC_WORDS];
    let mut rwhere = [0u64; VEC_WORDS];
    let mut m0 = [0u64; VEC_WORDS];
    let mut m1 = [0u64; VEC_WORDS];
    let mut kept = [0u64; VEC_WORDS];
    m0[0] = 0b1000;
    m1[0] = 0b0010;
    kept[0] = 0b1111;
    aggregate_raise_masks(64, 2, false, &mut rrows, Some(&mut rwhere), |k| {
        if k == 0 {
            Some((true, m0, kept))
        } else {
            Some((false, m1, kept))
        }
    });
    assert_eq!(first_set_row(&rrows, 64), Some(1));
    assert_eq!(
        find_first_raising_col(2, 3, |k, _| (k == 0, k == 0)),
        Some(0)
    );
    assert_eq!(agg_class_vec_type(SAGG_C_F64), 3);

    let mut x = 100i64;
    let mut is_null = false;
    assert!(live_dim_transform(SIFT_PDIM_INT64, &mut x, &mut is_null));
    assert!(patch_vals_equal(LivePatchVal::Int(5), LivePatchVal::Int(5)));
    assert!(!patch_vals_equal(LivePatchVal::Null, LivePatchVal::Int(0)));

    let mut rows_out = [0u16; 16];
    let (n, add, ign) = collect_live_delta_with_prior(
        &[0],
        &[0b0100],
        &[0b0011],
        &[0b1000],
        4,
        &mut rows_out,
        |r| r == 0,
    )
    .unwrap();
    assert_eq!((n, add, ign), (2, 1, 1));

    assert_eq!(
        check_live_cube_supported(CheckLiveCubeSupportedArgs {
            stored_live: true,
            has_phys: false,
            has_cond_stream: false,
            cd_nsketches: 0,
            reads_sketches: false,
            cd_flags: 0,
            cd_ndistinct: 0,
            dim_kinds: &[SIFT_PDIM_INT64]
        }),
        None
    );
    let (res_total, res_cap) = compute_live_overlay_reserve(ComputeLiveOverlayReserveArgs {
        masks_bytes: 1024,
        gcx_alloc: 512,
        gd_data_len: 4096,
        gran_ncells: 10,
        add: 4,
        cell_size: 160,
        work_cap_sufficient: false,
        dist_cap: 0,
        cell_ndist: 0,
        n_rows: 4,
        ndims: 2,
        nmeasures: 1,
        ndistinct: 0,
        patch_map_bytes: 0,
    });
    assert!(res_total > 0 && res_cap >= 14);
    let mut ins = [0u16; 4];
    assert_eq!(filter_non_dead_rows(&[0, 1, 2], &[0b010], &mut ins), 2);
    assert_eq!(&ins[..2], &[0, 2]);
    assert_eq!(pag_bin_f8([6.0, 8.0], 7.0), 2);
    assert_eq!(pag_bin_i64([6.0, 8.0], 6), 1);

    let plain_i = ColDefInfo {
        parent: -1,
        kind: SIFT_COLK_SCALAR,
        store: SIFT_COLS_INT,
        flags: 0,
        col_type: SIFT_COLT_INT8,
        scale: 0,
        lanes: 0,
        lane: 0,
        has_path: false,
    };
    let path_txt = ColDefInfo {
        parent: -1,
        kind: SIFT_COLK_SCALAR,
        store: SIFT_COLS_STR,
        flags: SIFT_COLD_ASTEXT,
        col_type: SIFT_COLT_TEXT,
        scale: 0,
        lanes: 0,
        lane: 0,
        has_path: true,
    };
    assert!(preagg_row_dim(plain_i));
    assert!(preagg_row_dim(path_txt));
    assert!(preagg_path_count(TEXTOID, false, false, false, path_txt));
    let path_f8 = ColDefInfo {
        store: SIFT_COLS_F8,
        flags: 0,
        col_type: SIFT_COLT_BOOL,
        ..path_txt
    };
    assert!(preagg_path_measure(FLOAT8OID, 0, false, path_f8));
    assert_eq!(find_cube_dim(&[1, 2], &[1, 3], 2, SIFT_PDIM_NULLFLAG), 1);
    assert_eq!(find_cube_meas(&[3], &[SIFT_PMEAS_NUM64], 3, false, true), 0);

    let base_inp = PreaggBindAggInput {
        agg_kind: SAGG_COUNT_STAR,
        arg_typid: INT4OID,
        arg_scale: 0,
        arg_jleaf: 0,
        arg_jtype: false,
        arg_jsonb_cast: false,
        arg_jint: false,
        arg_derive: 0,
        phys_leaf: 1,
        col_def: Some(plain_i),
        dim_kind_for_col: SIFT_PDIM_INT64,
        dist_idx: -1,
        cube_flags: 0,
        dim_leaf: &[1],
        dim_kind: &[SIFT_PDIM_INT64],
        meas_leaf: &[1],
        meas_kind: &[1],
        sketch_leaves: &[1],
        sketch_kinds: &[0],
        exact_float: false,
    };
    assert_eq!(
        bind_preagg_agg_core(&base_inp).map(|d| d.src),
        Some(ASRC_ROWS)
    );
    assert_eq!(
        bind_preagg_agg_core(&PreaggBindAggInput {
            agg_kind: SAGG_GROUPING,
            ..base_inp
        })
        .map(|d| d.src),
        Some(ASRC_NONE)
    );
    assert_eq!(
        bind_preagg_agg_core(&PreaggBindAggInput {
            agg_kind: SAGG_GEN_PG,
            ..base_inp
        })
        .map(|d| d.src),
        Some(ASRC_HLL)
    );
    assert_eq!(
        bind_preagg_agg_core(&PreaggBindAggInput {
            agg_kind: SAGG_COUNT_DISTINCT,
            dist_idx: 0,
            ..base_inp
        })
        .map(|d| d.src),
        Some(ASRC_DIST)
    );
    assert_eq!(
        bind_preagg_agg_core(&PreaggBindAggInput {
            agg_kind: SAGG_COUNT_DISTINCT,
            dist_idx: -1,
            ..base_inp
        })
        .map(|d| d.src),
        Some(ASRC_DIM_DIST)
    );
    assert_eq!(
        bind_preagg_agg_core(&PreaggBindAggInput {
            agg_kind: SAGG_BOOL_OR,
            ..base_inp
        })
        .map(|d| d.src),
        Some(ASRC_MEAS)
    );
    assert_eq!(
        bind_preagg_agg_core(&PreaggBindAggInput {
            agg_kind: SAGG_SUM,
            ..base_inp
        })
        .map(|d| (d.src, d.check_linear)),
        Some((ASRC_MEAS, true))
    );
    assert_eq!(
        bind_preagg_agg_core(&PreaggBindAggInput {
            agg_kind: SAGG_MIN,
            meas_leaf: &[],
            meas_kind: &[],
            ..base_inp
        })
        .map(|d| d.src),
        Some(ASRC_DIM)
    );

    // `SiftColOp`: only LT (3), LE (4), GT (5) and GE (6) bound a range.
    for op in 1..=8 {
        let ranged = hybrid_range_pred_ok(op, 1, false, false, 0.0, plain_i);
        assert_eq!(ranged, (3..=6).contains(&op), "op {op}");
    }
    assert!(!hybrid_range_pred_ok(
        SIFT_COL_CMP_GE,
        1,
        false,
        false,
        f64::NAN,
        ColDefInfo {
            store: SIFT_COLS_F8,
            ..plain_i
        }
    ));
    assert!(!hybrid_range_pred_ok(
        SIFT_COL_CMP_GE,
        1,
        false,
        false,
        0.0,
        ColDefInfo {
            flags: SIFT_COLD_LOSSY,
            ..plain_i
        }
    ));
    assert_eq!(preagg_dict_gen(12, 0), 0);
    assert_eq!(preagg_dict_gen(12, 5), (12u64 << 32) ^ 5);
    assert_eq!(preagg_finish_slug(true, 0, true), b"tid_range\0");
    assert_eq!(preagg_finish_slug(false, 1, true), b"filter_clause\0");
    assert_eq!(preagg_finish_slug(false, 0, false), b"query_not_in_cube\0");
    assert_eq!(preagg_finish_slug(false, 0, true), b"qual_not_in_cube\0");
    assert!(preagg_part_cube_better(true, true, 10.0, false, 99.0));
    assert!(!preagg_part_cube_better(true, false, 10.0, true, 1.0));
    assert!(preagg_excl_subtractable(0, true, true, true, 1, true));
    assert!(!preagg_excl_subtractable(2, true, true, false, 0, false));
    assert!(!preagg_excl_subtractable(2, false, false, false, 1, true));
}
