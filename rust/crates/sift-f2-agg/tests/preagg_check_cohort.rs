//! Unit tests for safe Rust modules:
//! - `f2_root::check_aux`, `f2_root::check_aux_preagg`, `f2_root::check_chunks`
//! - `preagg_pred`, `map_preagg::emit_cost`, `map_preagg::kmap`
//! - `preagg::cost_model`, `preagg::plan_live`
//! - `two_preagg::par_reduce`, `two_preagg::cohort`, `two_preagg::worker_pool`
//! - `scan::fill_vec`, `scan::source_merge`.

use core::ffi::CStr;

use sift_f2_agg::f2_root::check_aux_preagg::check_preagg;
use sift_f2_agg::f2_root::check_chunks::{
    VAL_F8, VAL_INT, VAL_NONE, VAL_STR, check_f8_zone_values, check_fsst_integrity,
    check_int_zone_values, check_key_present_rows, check_list_len_body, check_zone_header_meta,
    chunk_val_class,
};
use sift_f2_agg::f2_root::check_sections::AuxExternalHooks;
use sift_f2_agg::f2_root::check_sections::AuxGranDesc;
use sift_f2_agg::f2_root::check_sections::AuxPartView;
use sift_f2_agg::f2_root::check_sections::SEC_PREAGG;
use sift_f2_agg::f2_root::check_sections::SEC_VERS;
use sift_f2_agg::f2_root::check_sections::SEC_ZONES;
use sift_f2_agg::f2_root::check_sections::aux_check_absent;
use sift_f2_agg::f2_root::check_sections::aux_checked;
use sift_f2_agg::f2_root::check_sections::check_dicts;
use sift_f2_agg::f2_root::check_sections::check_range_zones;
use sift_f2_agg::f2_root::check_sections::check_schema;
use sift_f2_agg::f2_root::check_sections::check_tid_index;
use sift_f2_agg::f2_root::check_sections::check_tid_offsets;
use sift_f2_agg::f2_root::check_sections::check_variant_exc;
use sift_f2_agg::f2_root::check_sections::check_zones;
use sift_f2_agg::key_buf::KeyPart;
use sift_f2_agg::map_preagg::emit_cost::{
    MapBudgetDirRejectsArgs, MapBudgetRecRejectsArgs, MapMatchFractionArgs, PreopenCubeEstInput,
    cube_dims_superset, map_budget_dir_rejects, map_budget_rec_rejects, map_match_fraction,
    map_time_fraction, preopen_estimate_cells,
};
use sift_f2_agg::map_preagg::kmap::{
    KmapInjectiveSet, StarChainDistinct, canonical_f64_distinct_bits, cube_has_dist_leaf,
    enum_aggs_count_only, enum_dict_all_collision_free, enum_hash_collision_free, enum_hash_count,
    i64_zone_slice, in_zone_bounds, pag_enum_hash,
};
use sift_f2_agg::preagg::cost_model::{
    MapCostShareIn, PriceCubeBaseIn, ScalePreaggCubeStatsArgs, compute_map_cost_shares,
    price_matched_cube_base, scale_preagg_cube_stats, stored_equiv_rows_calc,
};
use sift_f2_agg::preagg::plan_live::{
    LookupPlanState, MatchCompanionDimsArgs, collect_live_delta_masks, comp_index_hash,
    find_dict_str_code, find_unused_dim, lookup_elem_leaf_covered, match_companion_dims,
};
use sift_f2_agg::preagg_pred::{
    VqEvalZoneArgs, VqSpan, vq_absent_zone_flags, vq_eval_zone, vq_interval_verdict,
    vq_merge_spans, vq_ranges_implied, vq_span_apply_op, zone_all_float, zone_all_int,
};
use sift_f2_agg::scan::fill_vec::{
    any_null_slice, fill_key_presence_i64, mask_andnot_popcount, pack_valid_and_nan_bits,
    popcount_mask_rows, widen_scores_f32_to_f64,
};
use sift_f2_agg::scan::source_merge::{
    compare_sort_keys, cover_zone_update_minmax, slice_bitmask_words,
};
use sift_f2_agg::two_preagg::cohort::{
    CohortWorthStoredDecisionArgs, EvalStoredArmCubesArgs, MatchPairRollupDimsArgs,
    RollupCellIndex, WholeGenSet, cohort_worth_stored_decision, dist_ref_capacity,
    eval_stored_arm_cubes, live_data_blocks, match_pair_rollup_dims, plan_kinds_month_only,
    whole_month_days,
};
use sift_f2_agg::two_preagg::par_reduce::{
    GroupDistAggsArgs, TwoPreaggGranBytesArgs, can_worker_reduce_keys, fill_dense_sel_mask,
    filter_bin_aggs, group_dist_aggs, month_in_plan, scale_f64_acc, scale_i128_parts,
    two_preagg_gran_bytes,
};
use sift_f2_agg::two_preagg::worker_pool::{
    ComputeNativeKeysMaskArgs, RawAggAcc, RawTwoKey, ReducedCell, TwoParWorkerState,
    compute_native_keys_mask,
};

struct NoopAuxHooks;
impl AuxExternalHooks for NoopAuxHooks {
    fn check_vers_v2(&mut self, _sec: &[u8], _rows: u64) -> Option<&'static CStr> {
        None
    }
    fn check_dist_packed(&mut self, _ref_bytes: &[u8; 8], _set: &[u8]) -> bool {
        true
    }
    fn check_sketch_spec(&mut self, _spec_bytes: &[u8; 8], _ncols: u16) -> bool {
        true
    }
    fn check_sketch_blob(&mut self, _is_hll: bool, _blob: &[u8]) -> bool {
        true
    }
    fn unpack_byte_dir_gran(
        &mut self,
        _is_soa: bool,
        _cd_raw: &[u8],
        _raw: &[u8],
        _out: &mut Vec<u8>,
    ) -> Option<u32> {
        None
    }
}

#[test]
fn check_aux_and_chunks_validation() {
    let dir = [
        AuxGranDesc {
            data_len: 256,
            nrows: 10,
            flags: 0,
        },
        AuxGranDesc {
            data_len: 256,
            nrows: 20,
            flags: 1, // ALL_FROZEN
        },
    ];
    let part = AuxPartView {
        ngranules: 2,
        ncols: 3,
        dir: &dir,
        has_km_spec: false,
        dict_n: None,
        nderived: 0,
        derived_n: [0, 0],
        compact_vers: false,
    };
    assert!(aux_checked(SEC_ZONES));
    assert!(aux_checked(SEC_PREAGG));
    assert!(!aux_checked(0xFFFF));
    assert!(aux_check_absent(&part, SEC_VERS).is_some());
    assert!(aux_check_absent(&part, SEC_ZONES).is_none());
    assert!(check_zones(&part, 3 * 2 * 24).is_none());
    assert!(check_zones(&part, 100).is_some());

    let mut tid_idx = vec![0u8; 48];
    tid_idx[0..8].copy_from_slice(&10u64.to_ne_bytes());
    tid_idx[8..16].copy_from_slice(&20u64.to_ne_bytes());
    assert!(check_tid_index(&part, &tid_idx).is_none());
    tid_idx[0..8].copy_from_slice(&30u64.to_ne_bytes());
    assert!(check_tid_index(&part, &tid_idx).is_some());

    let mut tid_offs = vec![0u8; 8];
    tid_offs[0..4].copy_from_slice(&128u32.to_ne_bytes());
    tid_offs[4..8].copy_from_slice(&128u32.to_ne_bytes());
    assert!(check_tid_offsets(&part, &tid_offs).is_none());
    tid_offs[0..4].copy_from_slice(&16u32.to_ne_bytes());
    assert!(check_tid_offsets(&part, &tid_offs).is_some());

    assert!(check_range_zones(&part, &[0u8; 48]).is_none());
    assert!(check_variant_exc(&part, &[0u8; 16]).is_none());
    assert!(check_dicts(&part, &[0u8; 8]).is_none());

    let mut schema = vec![0u8; 16];
    schema[0..2].copy_from_slice(&3u16.to_ne_bytes());
    schema[2..4].copy_from_slice(&1u16.to_ne_bytes()); // nsort=1
    schema[8..10].copy_from_slice(&2u16.to_ne_bytes()); // sort_cols[0]=2
    schema[10] = 1; // DESC
    let sc = check_schema(3, &schema).expect("valid schema");
    assert_eq!(sc.ncols, 3);
    assert_eq!(sc.nsort, 1);
    assert_eq!(sc.sort_cols[0], 2);
    assert_eq!(sc.sort_flags[0], 1);

    // check_chunks
    assert_eq!(chunk_val_class(2), VAL_INT);
    assert_eq!(chunk_val_class(16), VAL_F8);
    assert_eq!(chunk_val_class(21), VAL_STR);
    assert_eq!(chunk_val_class(99), VAL_NONE);
    assert!(check_fsst_integrity(3, 2, Some(&[0, 10]), &[0, 4, 10], &[4, 6, 2], 12).is_ok());
    assert_eq!(
        check_fsst_integrity(3, 2, Some(&[0, 99]), &[0, 4, 10], &[4, 6, 2], 12),
        Err((1, 2))
    );
    let mut lb = vec![0u8; 16];
    lb[0..4].copy_from_slice(&5u32.to_ne_bytes());
    lb[4..8].copy_from_slice(&12u32.to_ne_bytes());
    lb[8..12].copy_from_slice(&0u32.to_ne_bytes());
    lb[12..16].copy_from_slice(&12u32.to_ne_bytes());
    assert_eq!(check_list_len_body(5, &lb, 12, 8192, &[0, 12]), 0);
    assert!(check_key_present_rows(10, 3, 10, 3, &[0b0000_0111, 0]).is_ok());
    assert_eq!(
        check_key_present_rows(10, 3, 10, 3, &[0b0000_0111, 0b0000_0100]),
        Err((1, 0))
    );
    assert!(check_int_zone_values(0, 1, 9, &[3, 1, 9]));
    assert!(check_f8_zone_values(
        1 << 5 | (1 << 24),
        1.0,
        5.0,
        &[1.0, 5.0]
    ));
    assert_eq!(check_zone_header_meta(2, 0, 0, 10, 8), 0);

    let _ = NoopAuxHooks;
}

#[test]
fn preagg_pred_cost_and_plan_live() {
    assert!(zone_all_float(1, 5.0, 5.0, 5.0, 1 << 5, 0));
    assert!(zone_all_int(4, &[10], 1, 10, 0, 0)); // LE 10
    let mut sp = VqSpan {
        lo: i64::MIN,
        hi: i64::MAX,
    };
    assert!(vq_span_apply_op(&mut sp, 6, 10)); // GE 10
    assert!(vq_span_apply_op(&mut sp, 4, 20)); // LE 20
    assert_eq!((sp.lo, sp.hi), (10, 20));
    let mut sps = [
        VqSpan { lo: 10, hi: 20 },
        VqSpan { lo: 5, hi: 12 },
        VqSpan { lo: 30, hi: 40 },
    ];
    let m = vq_merge_spans(&mut sps);
    assert_eq!(m, 2);
    assert_eq!(sps[0], VqSpan { lo: 5, hi: 20 });
    assert!(vq_ranges_implied(&[5], &[20], &[6], &[19], true, true));
    assert_eq!(vq_interval_verdict(&[5], &[20], 10, 15, true), 2);
    assert_eq!(vq_absent_zone_flags(true, (1 << 1) | (1 << 7)), 2);
    assert_eq!(
        vq_eval_zone(VqEvalZoneArgs {
            always_true: false,
            key_absent: false,
            vq_lo: &[5],
            vq_hi: &[20],
            has_zone: true,
            exc: false,
            z_flags: 0,
            z_min: 10,
            z_max: 15,
            z_nnull: 0,
            has_int_range: true
        }),
        2
    );

    let (tf, covers) = map_time_fraction(&[10], &[20], true, 10, 20, 0);
    assert!(covers && (tf - 1.0).abs() < 1e-9);
    assert!(
        map_match_fraction(MapMatchFractionArgs {
            time_frac: 0.5,
            has_mem_bounds: true,
            mem_min: 0,
            mem_max: 99,
            mem_nkeys: 10,
            has_mem_zone: true,
            mz_min: 0,
            mz_max: 99,
            in_zone_keys: None,
        }) > 0.0
    );
    assert!(cube_dims_superset(2, &[1, 2], &[1, 2], 2, &[1], &[1]));
    assert!(!cube_dims_superset(2, &[1, 2], &[1, 2], 2, &[2], &[2]));
    assert!(!map_budget_rec_rejects(MapBudgetRecRejectsArgs {
        has_rej: false,
        rej_part_nbytes: 0,
        rej_work: 0.0,
        rej_all_blocks: false,
        rej_time_frac: 1.0,
        cur_time_frac: 1.0,
        rec_nbytes: 100,
        budget: 10.0
    }));
    assert!(!map_budget_dir_rejects(MapBudgetDirRejectsArgs {
        has_rej: false,
        rej_wlen: 0,
        rej_work: 0.0,
        rej_all_blocks: false,
        rej_bound_mask: 0,
        rspec_bound_mask: 0,
        rspec_max_stored_work: 10.0,
        wlen: 100
    }));
    let est = preopen_estimate_cells(PreopenCubeEstInput {
        ncells: 100,
        min_block_cells: 16,
        eff_prunable: 1,
        rd: 0,
        ld: -1,
        in_zone_keys: 0,
        hull_frac: 1.0,
        key_frac: 1.0,
        time_frac: 0.5,
        match_frac: 0.5,
        vec_len: 1024,
    });
    assert!(est.est_cells > 0.0);
    // Regression: empty optional dist_mode/dist/bin_mask must still populate meas_mask.
    let (_dm, mm, _distm, _nb, _nf) = sift_f2_agg::map_preagg::emit_cost::map_read_spec_agg_masks(
        sift_f2_agg::map_preagg::emit_cost::MapReadSpecAggMasksArgs {
            meas: &[0, 2, -1],
            dist_mode: &[],
            dist: &[],
            bin_mask: &[],
            bin_direct: false,
            enum_direct: false,
            cd_bin_meas: 0,
            cd_flags: 0,
            cd_ndims: 2,
            nn_meas: -1,
            bcol: -1,
            is_per_fact: false,
            has_count_rows_kdim: false,
            dim_mask_in: 1,
        },
    );
    assert_eq!(mm, 0b101);

    let mut scaled = [sift_f2_agg::preagg::cost_model::ScaledCubeStats::default(); 1];
    scale_preagg_cube_stats(ScalePreaggCubeStatsArgs {
        have_stats: true,
        total_bytes: 1000,
        sample_part_bytes: 500,
        total_cube_bytes: 100,
        cube_bytes: &[100],
        cube_cells: &[20.0],
        cell_sizes: &[64],
        ndims: &[2],
        selectivity: 0.5,
        can_prune: true,
        out: &mut scaled,
    });
    assert!(scaled[0].est_cells > 0.0);
    assert!(stored_equiv_rows_calc(10.0, 8192.0, 0.0, 0.0, 2.0, 1.0, 8192.0) > 0.0);
    let pb = price_matched_cube_base(PriceCubeBaseIn {
        rows: 1000.0,
        linked_rows: 1000,
        base_rows: 1000,
        manifest_lag: 0,
        granule_rows: 8192,
        selectivity: 0.5,
        residual_frac: 0.0,
        hybrid_used: false,
        st_bytes: 4096,
        st_est_cells: 50.0,
    });
    assert!(pb.coverage > 0.99);
    let mcs = compute_map_cost_shares(MapCostShareIn {
        rows: 1000.0,
        base_rows: 1000,
        base_bytes: 16384,
        base_granules: 2,
        linked_rows: 1000,
        derived_bytes: 4096,
        selectivity: 0.5,
        key_share: 1.0,
        can_prune: true,
        has_lookup: false,
        can_prune_key2: false,
        is_granule_grain: true,
        has_cm: false,
        cm_cell_count: 0,
        cm_avg_cells_per_gran: 0,
        cm_stream_bytes: 0,
        soa_blk_min: 512,
        blcksz: 8192,
    });
    assert!(mcs.linked_ratio > 0.99);

    let mut lps = LookupPlanState::new();
    lps.level_reset(1, 10, 2);
    lps.level_add_relid(1, 42);
    assert!(lps.level_is_fresh(1, 10, 2));
    assert!(lps.level_has_relid(1, 42));
    lps.mark_covered(10, 2);
    assert!(lps.is_covered(10, 2));
    assert!(lookup_elem_leaf_covered(5, [5, -1], 1, false, 0, &[]));

    let mut rows = [0u16; 8];
    let mut app = [0u16; 8];
    let (n, na, _) =
        collect_live_delta_masks(&[0], &[0b10], &[0b100], None, 8, &mut rows, Some(&mut app))
            .unwrap();
    assert_eq!((n, na), (2, 1));
    assert_eq!(find_dict_str_code(&[0, 2, 5], b"hifoo", b"foo"), 1);
    assert_eq!(find_unused_dim(&[10, 20], &[1, 2], 1, 20, 2), 1);
    let mut dm = [-1i32; 2];
    assert_eq!(
        match_companion_dims(MatchCompanionDimsArgs {
            base_flags: 2,
            base_leaves: &[10],
            base_kinds: &[1],
            cand_flags: 2,
            cand_leaves: &[10, 99],
            cand_kinds: &[1, 2],
            pcube_kind_mask: 6,
            filter_phys: 99,
            filter_kind: 2,
            dim_map_out: &mut dm
        }),
        Some(1)
    );
    assert_ne!(comp_index_hash(0, &[1, 2], 3), 0);
}

#[test]
fn two_preagg_cohort_kmap_worker_and_scan_merge() {
    // 2024-01-01 to 2024-03-31 = 91 whole-month days (2024 is leap year: 31+29+31)
    let jan1_2024 = 24 * 365 + 6; // 2000,2004,2008,2012,2016,2020 = 6 leap days
    assert_eq!(
        whole_month_days(f64::from(jan1_2024), f64::from(jan1_2024 + 90)),
        91.0
    );
    assert_eq!(
        whole_month_days(f64::from(jan1_2024 + 5), f64::from(jan1_2024 + 90)),
        60.0
    );
    assert!(plan_kinds_month_only(&[1, 4, 2]));
    assert!(!plan_kinds_month_only(&[4, 5]));
    assert!(live_data_blocks(16384.0, 8192.0, 100.0, 2.0, 8192.0) > 0.0);
    let (mut ab, mut aw, mut ap) = (-1.0, 0.0, 0.0);
    assert!(eval_stored_arm_cubes(EvalStoredArmCubesArgs {
        total_derived_bytes: 16384.0,
        sample_part_bytes: 8192.0,
        total_blocks: 100.0,
        meta_slab_end: 2.0,
        blcksz: 8192.0,
        star_sel: 0.5,
        cov_share: 1.0,
        cube_cells: &[100.0],
        soa_blocks: &[4],
        lead_keys: &[20],
        arm_best: &mut ab,
        arm_work: &mut aw,
        arm_pages: &mut ap
    }));
    assert!(cohort_worth_stored_decision(
        CohortWorthStoredDecisionArgs {
            base_rows: 100_000.0,
            stream_blocks: 500.0,
            star_sel: 0.5,
            range_share: 1.0,
            dead_probe_cost: 0.0,
            pages: 2.0,
            decode_work: 10.0,
            window_days: 90.0,
            full_days: 90.0,
            n_unserved: 0,
            n_month_only: 1
        }
    ));

    let mut dm = [0i32; 2];
    let mut pm = [0i32; 1];
    assert!(match_pair_rollup_dims(
        14,
        0,
        [0, 0],
        &[10, 20],
        &[1, 2],
        14,
        MatchPairRollupDimsArgs {
            rcd_bin_meas: 0,
            rcd_bin_cut: [0, 0],
            rcd_leaves: &[10],
            rcd_kinds: &[1],
            kind_mask: 14,
            sub_dim: 1,
            dim_map_out: &mut dm,
            parent_dim_out: &mut pm
        }
    ));
    let mut ridx = RollupCellIndex::new(1, 2);
    ridx.insert_rollup(0, 0, &[42]);
    ridx.add_fcnt(2, 0, &[42, 7], 1, &dm, 5);
    assert_eq!(ridx.project_and_lookup(2, 0, &[42, 9], 1, &dm), Some(0));
    assert_eq!(ridx.sum_fcnt_of(0), 5);

    assert_eq!(dist_ref_capacity(2, 16, 0), 4);
    let mut wgs = WholeGenSet::new();
    wgs.insert(7);
    wgs.insert(7);
    wgs.insert(9);
    assert!(wgs.contains(7) && !wgs.contains(8));
    assert_eq!(wgs.slice(), &[7, 9]);

    // worker_pool
    let mut wp = TwoParWorkerState::new();
    let rk: [RawTwoKey; 1] = [[1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]];
    let ra: [RawAggAcc; 1] = [[2; 32]];
    let reduced = wp.reduce_gran(
        1,
        1,
        2,
        true,
        |_, key| {
            key.push(KeyPart::Word(1));
            Some(ReducedCell {
                valid: 1,
                keys: &rk,
                accs: &ra,
            })
        },
        |_j, dst, src| {
            dst[0] = dst[0].wrapping_add(src[0]);
        },
    );
    assert!(reduced && wp.ngroups == 1 && wp.reduced_cells == 2 && wp.raw_accs[0][0] == 4);
    assert_eq!(
        compute_native_keys_mask(ComputeNativeKeysMaskArgs {
            has_ext: false,
            month_shifted: false,
            month_iv_pay: -1,
            lookup_expand: 0,
            month_key_idx: 1,
            key_ecol: &[0, -1],
            ext_kinds: &[],
            ext_dims: &[]
        }),
        0b11
    );

    // kmap + enum + dim
    assert_ne!(pag_enum_hash(b"abc"), 0);
    assert!(enum_hash_collision_free(&[0, 3, 6], b"abcdef", b"abc").is_some());
    assert!(enum_dict_all_collision_free(&[0, 3, 6], b"abcdef"));
    assert_eq!(
        enum_hash_count(&[1, 2, 3, 4], &[10, 20, 30, 40], None, 3),
        30
    );
    assert!(enum_aggs_count_only(&[0, 1], 0, 1, 2));
    assert!(cube_has_dist_leaf(5, &[5], &[]));
    assert_eq!(in_zone_bounds(&[1, 5, 10, 20], 4, 12), (5, 10));
    assert_eq!(i64_zone_slice(&[1, 5, 10, 20], 4, 12), (1, 2));
    assert_eq!(canonical_f64_distinct_bits((-0.0_f64).to_bits()), 0);
    let mut sc = StarChainDistinct::with_capacity(4);
    assert!(sc.insert_unique([KeyPart::Word(1)]));
    assert!(!sc.insert_unique([KeyPart::Word(1)]));
    let mut inj = KmapInjectiveSet::with_capacity(4);
    assert!(inj.check_insert(0, &[10, 20], 0, [KeyPart::Word(99)], 10));
    assert!(!inj.check_insert(0, &[11, 20], 0, [KeyPart::Word(99)], 11));

    // par_reduce + fill_vec + source_merge
    assert!(month_in_plan(&[1, 3, 5], 3));
    let mut sel = [0u64; 2];
    fill_dense_sel_mask(65, &mut sel);
    assert_eq!(sel, [u64::MAX, 1]);
    assert_eq!(scale_i128_parts(10, 0, 3), (30, 0));
    assert!(scale_f64_acc(2.0, 0.0, false, 3).is_some());
    assert!(
        two_preagg_gran_bytes(TwoPreaggGranBytesArgs {
            span: 10,
            ncells: 4,
            nacc: 4,
            nsets: 1,
            nvalues: 8,
            has_lookup: false,
            lookup_entry_sz: 8,
            nmonth: 0,
            nkeys: 4,
            has_unshared_comp: false,
            comp_mask: 0,
            nmatch: 1,
            acc_sz: 32,
            dist_set_sz: 8,
            fold_gran_sz: 64,
            key_val_sz: 16,
            init_block_sz: 1024
        }) > 0
    );
    assert!(can_worker_reduce_keys(&[2], &[100], 100, 950));
    let mut seen = [false; 2];
    let mut grp = [0i32; 2];
    assert_eq!(
        group_dist_aggs(GroupDistAggsArgs {
            start: 0,
            modes: &[3, 3],
            dists: &[0, 0],
            is_strs: &[false, false],
            vtypes: &[2, 2],
            has_bins: &[false, false],
            bin_masks: &[0, 0],
            dist_src_list: 3,
            seen: &mut seen,
            out: &mut grp
        }),
        2
    );
    let mut bin_out = [0i32; 2];
    assert_eq!(filter_bin_aggs(&[0, 1], &[1, 2], 1, 0, &mut bin_out), 1);

    assert!(any_null_slice(&[false, true]));
    let mut v = [0u64; 1];
    let mut nan = [0u64; 1];
    let (_all_v, has_n, bad_n) =
        pack_valid_and_nan_bits(&[false, true], None, false, &mut v, &mut nan);
    assert!(!has_n && !bad_n && v[0] == 1);
    let mut out_p = [0i64; 3];
    fill_key_presence_i64(
        Some(&[true, false, true]),
        &[false, true, true],
        None,
        6,
        &mut out_p,
    );
    assert_eq!(out_p, [1, 0, 1]);
    // Regression: SIFT_COLTAG_ROOTKEY (9) must report present=1; SIFT_COLTAG_NONE (6) and 0 report 0.
    fill_key_presence_i64(None, &[true, true, true], Some(&[0, 6, 9]), 6, &mut out_p);
    assert_eq!(out_p, [0, 0, 1]);
    let mut out_s = [0.0f64; 2];
    widen_scores_f32_to_f64(&[1.5f32, 2.5f32], &mut out_s);
    assert_eq!(out_s, [1.5, 2.5]);
    assert_eq!(popcount_mask_rows(&[0b1011], 4), 3);
    let mut m = [0b1111u64];
    assert_eq!(mask_andnot_popcount(&mut m, &[0b0101], 4), 2);

    assert_eq!(compare_sort_keys(&[0], &[false], &[5], &[false], &[9]), -1);
    let (mut lo, mut hi) = (i64::MAX, i64::MIN);
    cover_zone_update_minmax(&[0b101], &[10, 99, 3], 3, &mut lo, &mut hi);
    assert_eq!((lo, hi), (3, 10));
    let mut dst_bits = [0u64; 1];
    assert!(slice_bitmask_words(&[0b1010_0000], 4, 4, &mut dst_bits));
    assert_eq!(dst_bits[0], 0b1010);
}

#[test]
fn check_preagg_accepts_16_dim_null_mask_and_rejects_out_of_range_bit() {
    let build_wide_preagg_sec = |ndims: u8, dim_null_mask: u16| -> Vec<u8> {
        let mut sec = vec![0u8; 32 + 152 + 8 + 144];
        sec[0..4].copy_from_slice(&0x3247_4150u32.to_le_bytes()); // PREAGG_MAGIC
        sec[4..6].copy_from_slice(&5u16.to_le_bytes()); // wide v5 layout
        sec[6..8].copy_from_slice(&1u16.to_le_bytes()); // ncubes = 1
        sec[8..12].copy_from_slice(&1u32.to_le_bytes()); // ngranules = 1
        sec[16..24].copy_from_slice(&32u64.to_le_bytes()); // cubes_off
        sec[24..32].copy_from_slice(&0u64.to_le_bytes()); // dist_off

        let cd = &mut sec[32..32 + 152];
        cd[0] = ndims;
        cd[4..8].copy_from_slice(&184u32.to_le_bytes()); // gran_dir_off
        cd[8..16].copy_from_slice(&192u64.to_le_bytes()); // cells_off
        for i in 0..usize::from(ndims) {
            cd[16 + i * 2..16 + i * 2 + 2].copy_from_slice(&(i as u16).to_le_bytes());
            cd[48 + i] = 1; // PDIM_INT64
        }

        // gran_dir: [0, 1]
        sec[184..188].copy_from_slice(&0u32.to_le_bytes());
        sec[188..192].copy_from_slice(&1u32.to_le_bytes());

        // wide cell header (144 bytes): row_count=1, dim_null_mask
        sec[192..200].copy_from_slice(&1u64.to_le_bytes());
        sec[200..202].copy_from_slice(&dim_null_mask.to_le_bytes());
        sec
    };

    let dir = [AuxGranDesc {
        data_len: 256,
        nrows: 1,
        flags: 0,
    }];
    let view = AuxPartView {
        ngranules: 1,
        ncols: 16,
        dir: &dir,
        has_km_spec: false,
        dict_n: None,
        nderived: 0,
        derived_n: [0, 0],
        compact_vers: false,
    };
    let mut hooks = NoopAuxHooks;

    // 16 dims: bit 0 and bit 15 set must be accepted (no u16 >> 16 wrap).
    let sec16 = build_wide_preagg_sec(16, 0x8001);
    assert_eq!(check_preagg(&view, &sec16, &mut hooks), None);

    // 15 dims: bit 15 is out of range and must be rejected.
    let sec15 = build_wide_preagg_sec(15, 0x8000);
    assert!(check_preagg(&view, &sec15, &mut hooks).is_some());
}
