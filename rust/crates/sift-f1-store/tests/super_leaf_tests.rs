use sift_f1_store::super_leaf::{
    SUPER_LEAF_COLZ_CONST, SUPER_LEAF_COLZ_INLINE, SUPER_LEAF_COLZ_OVERFLOW, SUPER_LEAF_OK,
    SUPER_LEAF_SUMSQ_OVF, UnitAggSample, rollup_super_leaf,
};

#[test]
fn rollup_normal_and_const_units() {
    let u1 = UnitAggSample {
        min: 5,
        max: 5,
        nvals: 10,
        nnull: 2,
        sum: 40,
        sumsq: 200,
        flags: 0,
        zflags: SUPER_LEAF_COLZ_CONST,
        has_sums: true,
    };
    let u2 = UnitAggSample {
        min: 5,
        max: 5,
        nvals: 4,
        nnull: 0,
        sum: 20,
        sumsq: 100,
        flags: 0,
        zflags: SUPER_LEAF_COLZ_CONST,
        has_sums: true,
    };
    let out = rollup_super_leaf(&[u1, u2], true).expect("eligible super leaf");
    assert_eq!(out.min, 5);
    assert_eq!(out.max, 5);
    assert_eq!(out.nvals, 14);
    assert_eq!(out.nnull, 2);
    assert_eq!(out.sum_lo, 60);
    assert_eq!(out.sum_hi, 0);
    assert_eq!(out.sumsq_lo, 300);
    assert_eq!(out.flags, SUPER_LEAF_OK);
    assert_eq!(out.zflags, SUPER_LEAF_COLZ_CONST);
}

#[test]
fn rollup_rejects_ineligible_and_flags_sumsq_overflow() {
    let missing_sums = UnitAggSample {
        nvals: 1,
        has_sums: false,
        ..UnitAggSample::default()
    };
    assert!(rollup_super_leaf(&[missing_sums], true).is_none());

    let ovf = UnitAggSample {
        nvals: 1,
        zflags: SUPER_LEAF_COLZ_OVERFLOW,
        has_sums: true,
        ..UnitAggSample::default()
    };
    assert!(rollup_super_leaf(&[ovf], false).is_none());

    let inl = UnitAggSample {
        nvals: 1,
        zflags: SUPER_LEAF_COLZ_INLINE,
        has_sums: true,
        ..UnitAggSample::default()
    };
    assert!(rollup_super_leaf(&[inl], false).is_none());

    let big_sq = UnitAggSample {
        min: 1,
        max: 2,
        nvals: 2,
        sum: 3,
        sumsq: i128::MAX,
        has_sums: true,
        ..UnitAggSample::default()
    };
    let out = rollup_super_leaf(&[big_sq, big_sq], true).expect("sumsq overflow degrades cleanly");
    assert_eq!(out.flags, SUPER_LEAF_OK | SUPER_LEAF_SUMSQ_OVF);
    assert_eq!(out.sumsq_lo, 0);
    assert_eq!(out.sumsq_hi, 0);
}
