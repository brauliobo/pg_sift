use sift_abi::format::SIFT_PCUBE_PER_FACT;
use sift_f2_agg::map_preagg::emit_cost::{
    MapMatchFractionArgs, MapReadSpecAggMasksArgs, map_match_fraction, map_read_spec_agg_masks,
};
use sift_f2_agg::preagg::{
    PREAGG_GRANULARITY_GLOBAL, PREAGG_GRANULARITY_GRANULE, PREAGG_GRANULARITY_PART, is_per_granule,
};
use sift_f2_agg::two_preagg::comp_exec::{
    NullSubBinOverride, NullSubFactAvg, NullSubOverrideDisposition, classify_null_sub_exact_count,
    lookup_null_sub_bin_override, null_sub_review_in_a_minus_b,
};

#[test]
fn is_per_granule_covers_part_with_lookup() {
    for (gran, has_lookup, expect) in [
        (PREAGG_GRANULARITY_GRANULE, false, true),
        (PREAGG_GRANULARITY_GRANULE, true, true),
        (PREAGG_GRANULARITY_PART, true, true),
        (PREAGG_GRANULARITY_PART, false, false),
        (PREAGG_GRANULARITY_GLOBAL, false, false),
        (PREAGG_GRANULARITY_GLOBAL, true, true),
    ] {
        assert_eq!(is_per_granule(gran, has_lookup), expect);
    }
}

#[test]
fn map_read_spec_agg_masks_need_fact_requires_per_fact_or_enum_direct() {
    for (cd_flags, is_per_fact, enum_direct, want_need_fact) in [
        (SIFT_PCUBE_PER_FACT, false, false, false),
        (SIFT_PCUBE_PER_FACT, true, false, true),
        (SIFT_PCUBE_PER_FACT, false, true, true),
        (SIFT_PCUBE_PER_FACT, true, true, true),
        (0, true, false, false),
        (0, false, true, false),
    ] {
        let (_, _, _, _, need_fact) = map_read_spec_agg_masks(MapReadSpecAggMasksArgs {
            meas: &[0],
            dist_mode: &[],
            dist: &[],
            bin_mask: &[],
            bin_direct: false,
            enum_direct,
            cd_bin_meas: 0,
            cd_flags,
            cd_ndims: 3,
            nn_meas: -1,
            bcol: -1,
            is_per_fact,
            has_count_rows_kdim: false,
            dim_mask_in: 1,
        });
        assert_eq!(need_fact, want_need_fact);
    }
}

#[test]
fn map_match_fraction_uses_exact_in_zone_keys_over_global_span() {
    for (time_frac, mem_max, mem_nkeys, mz_min, mz_max, in_zone_keys, expect) in [
        (0.5, 10_000, 50, 100, 199, Some(20), 0.1),
        (0.5, 10_000, 50, 100, 109, Some(50), 0.5),
        (0.5, 10_000, 50, 100, 199, Some(0), 0.01),
        (1.0, 999, 10, 0, 9, None, 0.1),
    ] {
        let got = map_match_fraction(MapMatchFractionArgs {
            time_frac,
            has_mem_bounds: true,
            mem_min: 0,
            mem_max,
            mem_nkeys,
            has_mem_zone: true,
            mz_min,
            mz_max,
            in_zone_keys,
        });
        assert!((got - expect).abs() < 1e-12, "got={got} expect={expect}");
    }
}

#[test]
fn partial_overlap_exact_override_and_sparse_lookup() {
    const CUT: [f64; 2] = [6.0, 8.0];
    const MASK_POS: u8 = 0b01_1000;
    const MASK_NULL: u8 = 0b10_0000;

    let mut r1_0 = NullSubFactAvg::default();
    r1_0.add_f8(9.0);
    let mut r1_1 = NullSubFactAvg::default();
    r1_1.add_f8(9.0);
    r1_1.add_f8(4.0);

    let mut r2_0 = NullSubFactAvg::default();
    r2_0.add_f8(9.0);
    let mut r2_1 = NullSubFactAvg::default();
    r2_1.add_f8(9.0);
    r2_1.add_f8(9.0);

    let mut exact = 0u64;
    for (a0, a1) in [(r1_0, r1_1), (r2_0, r2_1)] {
        if null_sub_review_in_a_minus_b(
            a0.finish_bin(CUT, true),
            a1.finish_bin(CUT, true),
            MASK_POS,
            false,
        ) {
            exact += 1;
        }
    }
    assert_eq!(exact, 1);
    assert_eq!(
        classify_null_sub_exact_count(exact, 2),
        NullSubOverrideDisposition::Override(1)
    );
    assert_eq!(
        classify_null_sub_exact_count(0, 2),
        NullSubOverrideDisposition::ZeroArm0
    );
    assert_eq!(
        classify_null_sub_exact_count(2, 2),
        NullSubOverrideDisposition::KeepArm0
    );

    let ov = [
        NullSubBinOverride {
            cell: 7,
            agg: 2,
            _pad: [0; 3],
            exact_count: exact,
        },
        NullSubBinOverride {
            cell: 7,
            agg: 4,
            _pad: [0; 3],
            exact_count: 3,
        },
    ];
    assert_eq!(lookup_null_sub_bin_override(&ov, 7, 2), Some(1));
    assert_eq!(lookup_null_sub_bin_override(&ov, 7, 4), Some(3));
    assert_eq!(lookup_null_sub_bin_override(&ov, 7, 3), None);
    assert_eq!(lookup_null_sub_bin_override(&ov, 8, 2), None);
    assert_eq!(lookup_null_sub_bin_override(&ov, 7, 2).unwrap() + 2, 3);

    let a0 = NullSubFactAvg::default();
    let mut a1 = NullSubFactAvg::default();
    a1.add_f8(9.0);
    let b0 = a0.finish_bin(CUT, true);
    let b1 = a1.finish_bin(CUT, true);
    assert_eq!(b0, 5);
    assert_eq!(b1, 4);
    assert!(null_sub_review_in_a_minus_b(b0, b1, MASK_NULL, false));
    assert!(!null_sub_review_in_a_minus_b(b0, b1, MASK_NULL, true));

    let mut inf_cancel = NullSubFactAvg::default();
    inf_cancel.add_f8(f64::INFINITY);
    inf_cancel.add_f8(f64::NEG_INFINITY);
    assert_eq!(inf_cancel.finish_bin(CUT, true), 4);

    let mut ninf = NullSubFactAvg::default();
    ninf.add_f8(f64::NEG_INFINITY);
    assert_eq!(ninf.finish_bin(CUT, true), 0);

    let mut int_avg = NullSubFactAvg::default();
    int_avg.add_i64(6);
    int_avg.add_i64(8);
    assert_eq!(int_avg.finish_bin(CUT, false), 2);
}
