use sift_f1_col::engine_rules::{
    SF1O_EQ, SF1O_LT, sift_agg_vatt_is_json, sift_agg_vatt_leaf, sift_rs_eng_cmp_holds, sift_rs_eng_int_bound_narrow,
    sift_rs_eng_strat_range,
};
use sift_host::pg_consts_shared::SIFT_AGG_JVIRT_VATT;

#[test]
fn f1_engine_rules_bounds_and_vatts() {
    assert!(sift_rs_eng_cmp_holds(SF1O_LT, -1));
    assert!(sift_rs_eng_cmp_holds(SF1O_EQ, 0));
    let (mut has_lo, mut lo, mut has_hi, mut hi) = (false, 0, false, 0);
    sift_rs_eng_int_bound_narrow(5, 10, &mut has_lo, &mut lo, &mut has_hi, &mut hi);
    sift_rs_eng_int_bound_narrow(1, 20, &mut has_lo, &mut lo, &mut has_hi, &mut hi);
    assert!(has_lo && has_hi);
    assert_eq!((lo, hi), (11, 19));
    let (mut rlo, mut rhi) = (0, 0);
    assert!(sift_rs_eng_strat_range(3, 42, &mut rlo, &mut rhi));
    assert_eq!((rlo, rhi), (42, 42));
    assert!(sift_agg_vatt_is_json(SIFT_AGG_JVIRT_VATT + 3));
    assert_eq!(sift_agg_vatt_leaf(SIFT_AGG_JVIRT_VATT + 3), 3);
}
