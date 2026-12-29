use sift_abi::agg::{
    SAGG_AVG, SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, SAGG_GROUPING, SAGG_MAX, SAGG_MIN,
    SAGG_SUM,
};
use sift_abi::pg::{FLOAT8OID, INT8OID, TEXTOID};
use sift_f2_agg::map_preagg::contract_emit::{
    ElemWorkEstArgs, SAGG_SRC_ELEM, SIFT_PDIM_DICT32, SIFT_PDIM_INT64, elem_cube_per_cell,
    elem_cube_per_cell_masked, elem_work_est, elem_work_est_masked, map_key_eq_dict_bound,
    single_key_map_bridge_eligible, single_key_map_indexqual_to_where,
    single_key_map_resolve_val_type, single_key_map_vread_for_typid,
};
use sift_f2_agg::preagg::source_rank::{
    SingleKeyMapAgg, SingleKeyMapRef, classify_single_key_map_query, preagg_cand_matches_query,
};
use sift_f2_agg::two_preagg::cohort::{
    CohortWorthStoredDecisionArgs, EvalStoredArmCubesArgs, MatchPairRollupDimsArgs,
    cohort_star_sel_with_route_share, cohort_worth_stored_decision, eval_stored_arm_cubes,
    match_pair_rollup_dims, stream_cov_prefer_lazy_star,
};
use sift_f2_agg::two_preagg::comp_exec::{
    NullSubBinAction, NullSubBinVerifyArgs, null_sub_review_in_a_minus_b, two_bin_count_sum,
    verify_null_sub_bin_action,
};
use sift_f2_agg::two_preagg::shared_coord::{
    DecideWholePartStepArgs, SharedStepAction, decide_whole_part_step,
};
use sift_f2_preagg::soa::pack::soa_gran_pack;
use sift_f2_preagg::soa::prune::{DimBound, PreaggReadSpec, soa_try_skip};
use sift_f2_preagg::wire::{DimKind, PreaggCell, PreaggCubeDesc, PreaggMeasure};

const SAGG_SRC_ATTR: u32 = 0;

fn build_test_dict(keys: &[&str]) -> (Vec<u32>, Vec<u8>) {
    let mut offs = Vec::with_capacity(keys.len() + 1);
    let mut bytes = Vec::new();
    offs.push(0);
    for k in keys {
        bytes.extend_from_slice(k.as_bytes());
        offs.push(bytes.len() as u32);
    }
    (offs, bytes)
}

#[test]
fn elem_cube_per_cell_masked_8dim_day_attrs_drops_to_5_0625() {
    let dim_kind = [
        SIFT_PDIM_INT64,
        SIFT_PDIM_INT64,
        SIFT_PDIM_DICT32,
        SIFT_PDIM_DICT32,
        SIFT_PDIM_DICT32,
        SIFT_PDIM_DICT32,
        SIFT_PDIM_DICT32,
        SIFT_PDIM_DICT32,
    ];
    let dim_kind_7dict = [
        SIFT_PDIM_INT64,
        SIFT_PDIM_DICT32,
        SIFT_PDIM_DICT32,
        SIFT_PDIM_DICT32,
        SIFT_PDIM_DICT32,
        SIFT_PDIM_DICT32,
        SIFT_PDIM_DICT32,
        SIFT_PDIM_DICT32,
    ];
    assert!((elem_cube_per_cell(8, &dim_kind_7dict, false) - 7.125).abs() < 1e-12);
    assert!((elem_cube_per_cell_masked(8, &dim_kind_7dict, 0x00FF, false) - 7.125).abs() < 1e-12);
    let mask_4dim: u16 = (1 << 0) | (1 << 1) | (1 << 2) | (1 << 3);
    assert!((elem_cube_per_cell_masked(8, &dim_kind, mask_4dim, true) - 5.0625).abs() < 1e-12);
    assert!((elem_cube_per_cell_masked(8, &dim_kind, 0, false) - 3.1875).abs() < 1e-12);
}

#[test]
fn elem_work_est_masked_accepts_8dim_attrs_cube_when_unmasked_rejects() {
    let dim_kind = [
        SIFT_PDIM_INT64,
        SIFT_PDIM_INT64,
        SIFT_PDIM_DICT32,
        SIFT_PDIM_DICT32,
        SIFT_PDIM_DICT32,
        SIFT_PDIM_DICT32,
        SIFT_PDIM_DICT32,
        SIFT_PDIM_DICT32,
    ];
    let mask_4dim: u16 = (1 << 0) | (1 << 1) | (1 << 2) | (1 << 3);
    let make_args = || ElemWorkEstArgs {
        ndims: 8,
        dim_kind: &dim_kind,
        base_rows: 10_000,
        match_frac: 0.5,
        row_elems: 5.0,
        kept_cells: 12_000.0,
        matched_cells: Some(6_000.0),
        has_dist: true,
    };
    let (unmasked_work, unmasked_over) = elem_work_est(make_args());
    let (masked_work, masked_over) = elem_work_est_masked(make_args(), mask_4dim);
    assert!(
        unmasked_over,
        "unmasked 8-dim work {unmasked_work} should exceed raw budget"
    );
    assert!(
        !masked_over,
        "masked 4-dim work {masked_work} should stay under raw budget"
    );
    assert!(masked_work < unmasked_work);
}

#[test]
fn single_key_map_bridge_helpers_handle_q09_mixed_notnull_and_float8() {
    assert_eq!(
        single_key_map_resolve_val_type(&[FLOAT8OID, FLOAT8OID, TEXTOID, FLOAT8OID], TEXTOID),
        Some(FLOAT8OID)
    );
    assert_eq!(
        single_key_map_resolve_val_type(&[TEXTOID, TEXTOID], TEXTOID),
        Some(TEXTOID)
    );
    assert_eq!(
        single_key_map_resolve_val_type(&[FLOAT8OID, INT8OID], TEXTOID),
        None
    );
    assert_eq!(single_key_map_resolve_val_type(&[], TEXTOID), None);
    assert_eq!(single_key_map_vread_for_typid(TEXTOID, TEXTOID, 2, 4), 2);
    assert_eq!(single_key_map_vread_for_typid(FLOAT8OID, TEXTOID, 2, 4), 4);

    for (unnest, derived, text_idx, expect) in [
        (false, 12345, false, true),
        (true, 12345, false, false),
        (false, 0, false, false),
        (false, 12345, true, false),
    ] {
        assert_eq!(
            single_key_map_bridge_eligible(unnest, derived, true, text_idx, false, true, true, false),
            expect
        );
    }
}

#[test]
fn single_key_map_indexqual_to_where_handles_q09_deleted_at_and_guards_elem_refs() {
    let cases: &[(bool, bool, bool, &[u32], Result<bool, ()>)] = &[
        (false, false, false, &[], Ok(false)),
        (true, false, true, &[SAGG_SRC_ATTR], Ok(true)),
        (true, true, true, &[SAGG_SRC_ATTR], Err(())),
        (true, false, false, &[], Err(())),
        (true, false, true, &[SAGG_SRC_ATTR, SAGG_SRC_ELEM], Err(())),
    ];
    for &(has_iq, has_where, bound_ok, srcs, expected) in cases {
        assert_eq!(
            single_key_map_indexqual_to_where(has_iq, has_where, bound_ok, srcs, SAGG_SRC_ATTR),
            expected
        );
    }
}

#[test]
fn map_key_eq_dict_bound_populates_key_dim_and_prunes_absent_granule() {
    let dim_kind = [SIFT_PDIM_INT64, SIFT_PDIM_INT64, SIFT_PDIM_DICT32];
    let key_dim: i32 = 2;

    let (offs_present, bytes_present) =
        build_test_dict(&["cleanliness", "location", "overall", "service", "value"]);
    let (offs_absent, bytes_absent) =
        build_test_dict(&["cleanliness", "location", "service", "value"]);

    assert_eq!(
        map_key_eq_dict_bound(key_dim, &dim_kind, true, &offs_present, &bytes_present, b"overall"),
        Some((2, 2))
    );
    assert_eq!(
        map_key_eq_dict_bound(key_dim, &dim_kind, true, &offs_absent, &bytes_absent, b"overall"),
        Some((1, 0))
    );
    assert_eq!(
        map_key_eq_dict_bound(key_dim, &dim_kind, false, &[], &[], b"overall"),
        None
    );
    assert_eq!(
        map_key_eq_dict_bound(key_dim, &dim_kind, true, &[], &[], b"overall"),
        Some((1, 0))
    );
    assert_eq!(
        map_key_eq_dict_bound(0, &dim_kind, true, &offs_present, &bytes_present, b"overall"),
        None
    );
    assert_eq!(
        map_key_eq_dict_bound(-1, &dim_kind, true, &offs_present, &bytes_present, b"overall"),
        None
    );

    let mut cd = PreaggCubeDesc::default();
    cd.ndims = 3;
    cd.nmeasures = 1;
    cd.dim_leaf[0] = 1;
    cd.dim_leaf[1] = 2;
    cd.dim_leaf[2] = 3;
    cd.dim_kind[0] = DimKind::Int64 as u8;
    cd.dim_kind[1] = DimKind::Int64 as u8;
    cd.dim_kind[2] = DimKind::Dict32 as u8;

    let mut cells = Vec::new();
    for prop in 1..=20i64 {
        for day in 1..=4i64 {
            for code in 0..5i64 {
                let mut c = PreaggCell::default();
                c.hdr.keys[0] = prop;
                c.hdr.keys[1] = day;
                c.hdr.keys[2] = code;
                c.hdr.row_count = 1;
                c.measures.push(PreaggMeasure {
                    count_nonnull: 1,
                    ..PreaggMeasure::default()
                });
                cells.push(c);
            }
        }
    }
    let mut wire = Vec::new();
    soa_gran_pack(&cd, &cells, true, &mut wire);

    let check_skip = |offs: &[u32], bytes: &[u8], expect_pruned_all: bool| {
        let (lo, hi) =
            map_key_eq_dict_bound(key_dim, &dim_kind, true, offs, bytes, b"overall").expect("bound");
        let mut spec = PreaggReadSpec::default();
        spec.bound_mask = 1u16 << (key_dim as u32);
        spec.dim_bound[key_dim as usize] = DimBound::range(lo, hi);
        let verdict = soa_try_skip(&cd, &wire, wire.len() as u64, &spec).expect("soa_try_skip");
        assert_eq!(verdict.pruned_all, expect_pruned_all);
        if expect_pruned_all {
            assert_eq!(verdict.blocks_pruned, verdict.blocks_total);
        } else {
            assert!(verdict.blocks_total >= 1);
        }
    };
    check_skip(&offs_present, &bytes_present, false);
    check_skip(&offs_absent, &bytes_absent, true);
}

#[test]
fn q09_single_key_ratings_overall_matches_map_unnest_preagg() {
    let r = SingleKeyMapRef {
        parent_group_leaf: 10,
        value_leaf: 12,
        member_key: b"overall",
    };
    let refs = [r, r];
    let val_agg = |kind| SingleKeyMapAgg {
        kind,
        uses_extracted_val: true,
        filter_implies_val_notnull: false,
    };
    let filt_agg = |kind| SingleKeyMapAgg {
        kind,
        uses_extracted_val: false,
        filter_implies_val_notnull: true,
    };
    let aggs = [
        val_agg(SAGG_AVG),
        val_agg(SAGG_COUNT),
        filt_agg(SAGG_COUNT_DISTINCT),
        filt_agg(SAGG_COUNT),
        filt_agg(SAGG_COUNT),
        filt_agg(SAGG_COUNT),
        filt_agg(SAGG_COUNT),
    ];
    let matched = classify_single_key_map_query(&refs, &aggs, false)
        .expect("Q09 single-key ratings->>'overall' should be eligible");
    assert_eq!(matched.group_leaf, 10);
    assert_eq!(matched.value_leaf, 12);
    assert_eq!(matched.member_key, b"overall");

    for (is_list, has_unnest, cand_gl, q_gl, expect) in [
        (false, true, 10, matched.group_leaf, true),
        (false, true, 20, matched.group_leaf, false),
        (true, true, 10, matched.group_leaf, false),
        (false, false, -1, matched.group_leaf, true),
        (false, true, 10, -1, false),
    ] {
        assert_eq!(
            preagg_cand_matches_query(is_list, has_unnest, cand_gl, false, q_gl),
            expect
        );
    }
}

#[test]
fn unguarded_count_star_and_fact_aggs_rejected_without_notnull_where() {
    let refs = [SingleKeyMapRef {
        parent_group_leaf: 10,
        value_leaf: 12,
        member_key: b"overall",
    }];
    for (label, kind) in [
        ("count(*)", SAGG_COUNT_STAR),
        ("count(id)", SAGG_COUNT),
        ("count(distinct property_id)", SAGG_COUNT_DISTINCT),
    ] {
        let aggs = [
            SingleKeyMapAgg {
                kind: SAGG_AVG,
                uses_extracted_val: true,
                filter_implies_val_notnull: false,
            },
            SingleKeyMapAgg {
                kind,
                uses_extracted_val: false,
                filter_implies_val_notnull: false,
            },
        ];
        assert!(
            classify_single_key_map_query(&refs, &aggs, false).is_none(),
            "expected rejection for {label}"
        );
        assert!(
            classify_single_key_map_query(&refs, &aggs, true).is_some(),
            "expected acceptance with WHERE IS NOT NULL for {label}"
        );
    }
}

#[test]
fn multiple_distinct_keys_and_invalid_refs_rejected() {
    let aggs = [SAGG_AVG, SAGG_SUM, SAGG_MIN, SAGG_MAX]
        .map(|kind| SingleKeyMapAgg {
            kind,
            uses_extracted_val: true,
            filter_implies_val_notnull: false,
        })
        .into_iter()
        .chain([SingleKeyMapAgg {
            kind: SAGG_GROUPING,
            uses_extracted_val: false,
            filter_implies_val_notnull: false,
        }])
        .collect::<Vec<_>>();

    let bad_ref_sets: &[&[SingleKeyMapRef<'_>]] = &[
        &[
            SingleKeyMapRef {
                parent_group_leaf: 10,
                value_leaf: 12,
                member_key: b"a",
            },
            SingleKeyMapRef {
                parent_group_leaf: 10,
                value_leaf: 12,
                member_key: b"b",
            },
        ],
        &[
            SingleKeyMapRef {
                parent_group_leaf: 10,
                value_leaf: 12,
                member_key: b"overall",
            },
            SingleKeyMapRef {
                parent_group_leaf: 20,
                value_leaf: 22,
                member_key: b"overall",
            },
        ],
        &[],
        &[SingleKeyMapRef {
            parent_group_leaf: 10,
            value_leaf: 12,
            member_key: b"",
        }],
    ];
    for refs in bad_ref_sets {
        assert!(classify_single_key_map_query(refs, &aggs, true).is_none());
    }
    let valid_ref = [SingleKeyMapRef {
        parent_group_leaf: 10,
        value_leaf: 12,
        member_key: b"overall",
    }];
    assert!(classify_single_key_map_query(&valid_ref, &[], true).is_none());
}

fn eval_stored_granule_case(
    meta_slab_end: f64,
    star_sel: f64,
    range_share: f64,
    cube_cells: f64,
) -> (f64, f64) {
    let (mut arm_best, mut arm_work, mut arm_pages) = (-1.0, 0.0, 0.0);
    assert!(eval_stored_arm_cubes(EvalStoredArmCubesArgs {
        total_derived_bytes: 64_000_000.0,
        sample_part_bytes: 6_400_000.0,
        total_blocks: 10_000.0,
        meta_slab_end,
        blcksz: 8192.0,
        star_sel,
        cov_share: range_share,
        cube_cells: &[cube_cells],
        soa_blocks: &[500],
        lead_keys: &[3000],
        arm_best: &mut arm_best,
        arm_work: &mut arm_work,
        arm_pages: &mut arm_pages,
    }));
    (arm_pages, arm_work)
}

#[test]
fn two_day_small_star_sel_and_wide_span_granule_preagg_keep_stored_arms() {
    let range_share = 2.0 / 730.0;
    let star_sel = 14.0 / 3000.0;
    let (arm_pages, arm_work) = eval_stored_granule_case(300.0, star_sel, range_share, 1_000_000.0);
    let stream_blocks = 500.0 + (100_000.0 - 500.0) * range_share;
    assert!(cohort_worth_stored_decision(CohortWorthStoredDecisionArgs {
        base_rows: 3_000_000.0,
        stream_blocks,
        star_sel,
        range_share,
        dead_probe_cost: 0.0,
        pages: arm_pages,
        decode_work: arm_work * 3.0,
        window_days: 2.0,
        full_days: 0.0,
        n_unserved: 0,
        n_month_only: 0,
    }));

    for (n_unserved, n_month_only) in [(0, 1), (1, 0)] {
        assert!(!cohort_worth_stored_decision(CohortWorthStoredDecisionArgs {
            base_rows: 3_000_000.0,
            stream_blocks,
            star_sel,
            range_share,
            dead_probe_cost: 0.0,
            pages: 10.0,
            decode_work: 5_000.0,
            window_days: 2.0,
            full_days: 0.0,
            n_unserved,
            n_month_only,
        }));
    }

    let wide_range = 4.0 / 8572.0;
    let wide_sel = cohort_star_sel_with_route_share(0.004, 0.046515);
    let (wide_pages, wide_work) = eval_stored_granule_case(200.0, wide_sel, wide_range, 100_000.0);
    assert!(cohort_worth_stored_decision(CohortWorthStoredDecisionArgs {
        base_rows: 6_325_547.0,
        stream_blocks: 16.4,
        star_sel: wide_sel,
        range_share: wide_range,
        dead_probe_cost: 0.0,
        pages: wide_pages,
        decode_work: wide_work * 3.0,
        window_days: 4.0,
        full_days: 0.0,
        n_unserved: 0,
        n_month_only: 0,
    }));
}

#[test]
fn full_range_meta_slab_and_route_share_floor() {
    let (mut arm_best, mut arm_work, mut arm_pages) = (-1.0, 0.0, 0.0);
    assert!(eval_stored_arm_cubes(EvalStoredArmCubesArgs {
        total_derived_bytes: 16_384.0,
        sample_part_bytes: 8_192.0,
        total_blocks: 100.0,
        meta_slab_end: 40.0,
        blcksz: 8192.0,
        star_sel: 1.0,
        cov_share: 1.0,
        cube_cells: &[100.0],
        soa_blocks: &[4],
        lead_keys: &[20],
        arm_best: &mut arm_best,
        arm_work: &mut arm_work,
        arm_pages: &mut arm_pages,
    }));
    assert!((arm_pages - 42.0).abs() < 1e-9);

    let raw = 14.0 / 3000.0;
    assert!((cohort_star_sel_with_route_share(raw, 0.20) - 0.05).abs() < 1e-12);
    assert!((cohort_star_sel_with_route_share(raw, 1.0) - raw).abs() < 1e-12);
    assert!((cohort_star_sel_with_route_share(raw, 0.0) - raw).abs() < 1e-12);
    assert!((cohort_star_sel_with_route_share(0.30, 0.20) - 0.30).abs() < 1e-12);
}

#[test]
fn projected_rollup_star_spec_matches_arm1_spec_key() {
    #[derive(Clone, Debug, Default, Eq, PartialEq)]
    struct TestBound {
        has_lo: bool,
        lo: i64,
        has_hi: bool,
        hi: i64,
        require_nonnull: bool,
        require_null: bool,
        spans: Vec<i64>,
    }

    fn hash_spec(ndims: usize, bound_mask: u16, bounds: &[TestBound; 16]) -> u64 {
        let mut h: u64 = u64::from(bound_mask);
        for (d, b) in bounds.iter().enumerate().take(ndims) {
            if (bound_mask & (1u16 << d)) == 0 {
                continue;
            }
            let head: [i64; 7] = [
                i64::from(b.has_lo),
                b.lo,
                i64::from(b.has_hi),
                b.hi,
                i64::from(b.require_nonnull),
                i64::from(b.require_null),
                b.spans.len() as i64,
            ];
            for &w in &head {
                h = h.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ (w as u64);
            }
            for &v in &b.spans {
                h = h.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ (v as u64);
            }
        }
        h | 1
    }

    let b_loc = TestBound {
        has_lo: true,
        lo: 10,
        has_hi: true,
        hi: 30,
        require_nonnull: true,
        require_null: false,
        spans: vec![10, 20, 30],
    };
    let b_day = TestBound {
        has_lo: true,
        lo: 9500,
        has_hi: true,
        hi: 9530,
        require_nonnull: true,
        require_null: false,
        spans: Vec::new(),
    };

    let cases: [(&[u16], usize); 3] = [
        (&[100, 200, 300], 2),
        (&[100, 300, 200], 1),
        (&[300, 100, 200], 0),
    ];
    let rcd_leaves = [100u16, 200u16];
    let rcd_kinds = [1u8, 12u8];
    let mut arm1_bounds: [TestBound; 16] = core::array::from_fn(|_| TestBound::default());
    arm1_bounds[0] = b_loc.clone();
    arm1_bounds[1] = b_day.clone();
    let arm1_mask = (1u16 << 0) | (1u16 << 1);
    let arm1_key = hash_spec(2, arm1_mask, &arm1_bounds);

    for (cd_leaves, sub_dim) in cases {
        let cd_kinds = match sub_dim {
            2 => [1u8, 12u8, 1u8],
            _ => [1u8, 1u8, 12u8],
        };
        let mut dim_map = [-1i32; 3];
        let mut parent_dim = [-1i32; 2];
        assert!(match_pair_rollup_dims(
            0,
            0,
            [0, 0],
            cd_leaves,
            &cd_kinds,
            0,
            MatchPairRollupDimsArgs {
                rcd_bin_meas: 0,
                rcd_bin_cut: [0, 0],
                rcd_leaves: &rcd_leaves,
                rcd_kinds: &rcd_kinds,
                kind_mask: 0,
                sub_dim,
                dim_map_out: &mut dim_map,
                parent_dim_out: &mut parent_dim,
            },
        ));
        let mut star_bounds: [TestBound; 16] = core::array::from_fn(|_| TestBound::default());
        let mut star_mask = 0u16;
        for (d, &leaf) in cd_leaves.iter().enumerate() {
            if leaf == 100 {
                star_mask |= 1u16 << d;
                star_bounds[d] = b_loc.clone();
            } else if leaf == 200 {
                star_mask |= 1u16 << d;
                star_bounds[d] = b_day.clone();
            }
        }
        assert_eq!((star_mask >> sub_dim) & 1, 0);

        let mut rspec_bounds: [TestBound; 16] = core::array::from_fn(|_| TestBound::default());
        let mut rspec_mask = 0u16;
        for d in 0..cd_leaves.len() {
            if (star_mask & (1u16 << d)) == 0 {
                continue;
            }
            let rdu = dim_map[d] as usize;
            rspec_mask |= 1u16 << rdu;
            rspec_bounds[rdu] = star_bounds[d].clone();
        }
        assert_eq!(rspec_mask, arm1_mask);
        assert_eq!(rspec_bounds[0], arm1_bounds[0]);
        assert_eq!(rspec_bounds[1], arm1_bounds[1]);
        assert_eq!(hash_spec(2, rspec_mask, &rspec_bounds), arm1_key);
    }

    for (has_cov, any_covered, expect) in [
        (false, false, false),
        (false, true, false),
        (true, false, false),
        (true, true, true),
    ] {
        assert_eq!(stream_cov_prefer_lazy_star(has_cov, any_covered), expect);
    }
}

#[test]
fn null_sub_bin_verify_cases_and_randomized_soundness() {
    const CUT: [f64; 2] = [6.0, 8.0];
    const MASK_NEG: u8 = 0b00_0001;
    const MASK_NEU: u8 = 0b00_0110;
    const MASK_POS: u8 = 0b01_1000;
    const MASK_NULL: u8 = 0b10_0000;

    let cases: &[(NullSubBinVerifyArgs, NullSubBinAction)] = &[
        (
            NullSubBinVerifyArgs {
                fcnt0: 1,
                bins0: [0, 0, 0, 0, 1],
                n1: 2,
                bins1: [1, 0, 0, 0, 1],
                s_fcnt: 3,
                nonnull_bins: [2, 0, 0, 0, 0, 0],
                mask: MASK_POS,
            },
            NullSubBinAction::ZeroArm0,
        ),
        (
            NullSubBinVerifyArgs {
                fcnt0: 1,
                bins0: [1, 0, 0, 0, 0],
                n1: 2,
                bins1: [1, 0, 0, 0, 1],
                s_fcnt: 3,
                nonnull_bins: [0, 0, 0, 0, 2, 0],
                mask: MASK_NEG,
            },
            NullSubBinAction::ZeroArm0,
        ),
        (
            NullSubBinVerifyArgs {
                fcnt0: 1,
                bins0: [0, 0, 1, 0, 0],
                n1: 2,
                bins1: [0, 0, 1, 0, 1],
                s_fcnt: 3,
                nonnull_bins: [0, 0, 0, 0, 2, 0],
                mask: MASK_NEU,
            },
            NullSubBinAction::ZeroArm0,
        ),
        (
            NullSubBinVerifyArgs {
                fcnt0: 2,
                bins0: [1, 0, 0, 0, 1],
                n1: 2,
                bins1: [1, 0, 0, 0, 1],
                s_fcnt: 3,
                nonnull_bins: [0, 0, 0, 0, 1, 0],
                mask: MASK_POS,
            },
            NullSubBinAction::ZeroArm0,
        ),
        (
            NullSubBinVerifyArgs {
                fcnt0: 2,
                bins0: [1, 0, 0, 0, 1],
                n1: 2,
                bins1: [1, 0, 0, 0, 1],
                s_fcnt: 3,
                nonnull_bins: [0, 0, 0, 0, 1, 0],
                mask: MASK_NEG,
            },
            NullSubBinAction::ZeroArm0,
        ),
        (
            NullSubBinVerifyArgs {
                fcnt0: 2,
                bins0: [0, 0, 1, 0, 1],
                n1: 2,
                bins1: [0, 0, 1, 0, 1],
                s_fcnt: 3,
                nonnull_bins: [1, 0, 0, 0, 0, 0],
                mask: MASK_NEU,
            },
            NullSubBinAction::ZeroArm0,
        ),
        (
            NullSubBinVerifyArgs {
                fcnt0: 1,
                bins0: [0, 0, 0, 0, 0],
                n1: 2,
                bins1: [0, 0, 0, 0, 1],
                s_fcnt: 3,
                nonnull_bins: [0, 0, 0, 0, 2, 0],
                mask: MASK_NULL,
            },
            NullSubBinAction::ZeroArm0,
        ),
        (
            NullSubBinVerifyArgs {
                fcnt0: 1,
                bins0: [0, 0, 0, 0, 1],
                n1: 2,
                bins1: [0, 0, 1, 0, 1],
                s_fcnt: 3,
                nonnull_bins: [1, 0, 0, 0, 1, 0],
                mask: MASK_POS,
            },
            NullSubBinAction::Ambiguous,
        ),
        (
            NullSubBinVerifyArgs {
                fcnt0: 1,
                bins0: [0, 0, 0, 0, 1],
                n1: 2,
                bins1: [1, 0, 0, 0, 1],
                s_fcnt: 3,
                nonnull_bins: [1, 0, 0, 0, 1, 0],
                mask: MASK_POS,
            },
            NullSubBinAction::Ambiguous,
        ),
        (
            NullSubBinVerifyArgs {
                fcnt0: 1,
                bins0: [0, 0, 0, 0, 1],
                n1: 2,
                bins1: [0, 0, 1, 0, 1],
                s_fcnt: 3,
                nonnull_bins: [1, 0, 0, 0, 1, 0],
                mask: 0b01_0001,
            },
            NullSubBinAction::Ambiguous,
        ),
        (
            NullSubBinVerifyArgs {
                fcnt0: 1,
                bins0: [0, 0, 0, 0, 1],
                n1: 1,
                bins1: [0, 0, 1, 0, 0],
                s_fcnt: 2,
                nonnull_bins: [1, 0, 0, 0, 0, 0],
                mask: MASK_POS,
            },
            NullSubBinAction::KeepArm0,
        ),
    ];
    for &(args, expected) in cases {
        assert_eq!(verify_null_sub_bin_action(args), expected);
    }

    let bin_of = |v: Option<f64>| match v {
        None => 5,
        Some(x) if x.is_nan() || x > CUT[1] => 4,
        Some(x) if x == CUT[1] => 3,
        Some(x) if x > CUT[0] => 2,
        Some(x) if x == CUT[0] => 1,
        Some(_) => 0,
    };
    let mut seed: u64 = 0x51F7_B1AC_2026_0001;
    let mut next_u64 = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let score_choices: [Option<f64>; 8] = [
        Some(1.0),
        Some(4.5),
        Some(6.0),
        Some(7.0),
        Some(8.0),
        Some(9.5),
        Some(10.0),
        None,
    ];
    let (mut proven_zero, mut proven_keep) = (0u64, 0u64);
    for _ in 0..5_000 {
        let n_reviews = (next_u64() % 5) as usize + 1;
        let (mut fcnt0, mut s_fcnt) = (0u64, 0u64);
        let (mut bins0, mut bins1, mut nonnull_bins) = ([0u32; 5], [0u32; 5], [0u64; 6]);
        let mut r_bin0: Vec<Option<usize>> = vec![None; n_reviews];
        let mut r_bin1: Vec<usize> = vec![5; n_reviews];
        for r in 0..n_reviews {
            let mut smask = (next_u64() % 15) as u8 + 1;
            if r == 0 {
                smask |= 1;
            }
            let (mut tot_sum, mut tot_cnt) = (0.0f64, 0u32);
            for s in 0..4usize {
                if ((smask >> s) & 1) == 0 {
                    continue;
                }
                s_fcnt += 1;
                let n_ops = (next_u64() % 3) as usize + 1;
                let (mut sub_sum, mut sub_cnt) = (0.0f64, 0u32);
                for _ in 0..n_ops {
                    if let Some(v) = score_choices[(next_u64() as usize) % score_choices.len()] {
                        sub_sum += v;
                        sub_cnt += 1;
                        tot_sum += v;
                        tot_cnt += 1;
                    }
                }
                let sb = bin_of((sub_cnt > 0).then(|| sub_sum / f64::from(sub_cnt)));
                if s == 0 {
                    fcnt0 += 1;
                    if sb < 5 {
                        bins0[sb] += 1;
                    }
                    r_bin0[r] = Some(sb);
                } else {
                    nonnull_bins[sb] += 1;
                }
            }
            let tb = bin_of((tot_cnt > 0).then(|| tot_sum / f64::from(tot_cnt)));
            if tb < 5 {
                bins1[tb] += 1;
            }
            r_bin1[r] = tb;
        }
        let n1 = n_reviews as u64;
        for mask in 0u8..64u8 {
            let truth = (0..n_reviews)
                .filter(|&r| {
                    r_bin0[r].is_some_and(|b| ((mask >> b) & 1) != 0)
                        || ((mask >> r_bin1[r]) & 1) != 0
                })
                .count() as u64;
            let a = two_bin_count_sum(&bins0, mask, fcnt0);
            let b = two_bin_count_sum(&bins1, mask, n1);
            match verify_null_sub_bin_action(NullSubBinVerifyArgs {
                fcnt0,
                bins0,
                n1,
                bins1,
                s_fcnt,
                nonnull_bins,
                mask,
            }) {
                NullSubBinAction::ZeroArm0 => {
                    proven_zero += 1;
                    assert_eq!(b, truth);
                }
                NullSubBinAction::KeepArm0 => {
                    proven_keep += 1;
                    assert_eq!(a + b, truth);
                }
                NullSubBinAction::Ambiguous => {
                    let mut exact_a_minus_b = 0u64;
                    for r in 0..n_reviews {
                        if let Some(b0) = r_bin0[r]
                            && null_sub_review_in_a_minus_b(b0, r_bin1[r], mask, false)
                        {
                            exact_a_minus_b += 1;
                        }
                    }
                    assert_eq!(exact_a_minus_b + b, truth);
                }
            }
        }
    }
    assert!(proven_zero > 0 && proven_keep > 0);
}

#[test]
fn whole_part_step_partial_cov_does_not_bail_paired_arms() {
    let run = |deferred_stream: bool,
               first_ok_in: i32,
               ok_mask_in: u64,
               data_rejected: &[bool],
               arm_whole_done: &[bool]| {
        let mut act = [true, true, true];
        let mut bld = [false, false, false];
        let out = decide_whole_part_step(DecideWholePartStepArgs {
            deferred_stream,
            has_cov: true,
            cov_any_covered: false,
            allow_bail_all: true,
            all_ok_in: false,
            same_cov: true,
            _any_partial: false,
            any_data_rej: true,
            first_ok_in,
            ok_mask_in,
            lead_idx_in: 0,
            active: &mut act,
            arm_bailed: &mut bld,
            data_rejected,
            arm_whole_done,
            pair_ok: &[1, 1, 0],
            pair_check: &[0, 1, 0],
        });
        (act, bld, out)
    };

    let (act, bld, out) = run(true, 1, 0b110, &[true, false, false], &[false, true, true]);
    assert_eq!(act, [true, true, true]);
    assert_eq!(bld, [false, false, false]);
    assert_eq!(out.action, SharedStepAction::DisableDeferred);
    assert!(!out.new_lead_ok);

    let (act_all, bld_all, out_all) =
        run(true, -1, 0, &[true, true, true], &[false, false, false]);
    assert_eq!(act_all, [true, true, true]);
    assert_eq!(bld_all, [false, false, false]);
    assert_eq!(out_all.action, SharedStepAction::ReturnNormal);
    assert!(!out_all.new_lead_ok);

    let (act_ctrl, bld_ctrl, out_ctrl) =
        run(false, 1, 0b110, &[true, false, false], &[false, true, true]);
    assert_eq!(act_ctrl, [false, false, true]);
    assert_eq!(bld_ctrl, [true, true, false]);
    assert_eq!(out_ctrl.new_lead_idx, 2);
    assert_eq!(out_ctrl.action, SharedStepAction::ReturnNormal);
}
