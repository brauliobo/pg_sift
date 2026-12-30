use sift_scope_plan::{
    BinBandFinalizeArgs, bin_band_arm_eff, bin_band_finalize, bin_band_remainder, memo_ring_oldest_idx,
};

#[test]
fn an_arm_takes_the_bins_that_earlier_arms_left() {
    let mut seen = 0;
    assert_eq!(bin_band_arm_eff(0b00_0111, false, &mut seen), 0b00_0111);
    assert_eq!((seen, bin_band_remainder(false, seen)), (0b00_0111, 0b11_1000));
}

#[test]
fn a_bin_condition_masks_every_band() {
    let mut band_masks = [0b00_0111, 0b11_1000];
    assert!(bin_band_finalize(BinBandFinalizeArgs {
        nbin_bands: 2,
        bin_qual_meas: 1,
        bin_band_meas: 1,
        bin_qual_mask: 0b00_0111,
        map_each: false,
        has_dim_usage: false,
        nlookups: 0,
        has_distinct_agg: false,
        has_keys_col: false,
        map_agg_mask: 0,
        agg_kinds: &[0],
        agg_fclauses: &[0],
        agg_attnos: &[1],
        band_masks: &mut band_masks,
    }));
    assert_eq!(band_masks, [0b00_0111, 0]);
}

#[test]
fn the_oldest_memo_outside_the_transaction_is_replaced() {
    assert_eq!(memo_ring_oldest_idx(&[true, true, false], &[true, false, false], &[10, 20, 5]), Some(1));
}
