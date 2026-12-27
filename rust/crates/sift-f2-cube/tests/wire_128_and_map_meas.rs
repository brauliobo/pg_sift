#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::TestLz4Host;
use sift_f2_cube::SiftMeasMask;
use sift_f2_cube::map_meas::{
    SiftScopeMapMeasure, SiftScopeMapMeasures, base_bins_of, decode_base_bins, decode_map_meas,
    encode_base_bins, encode_map_meas,
};
use sift_f2_cube::shape::{SIFT_SCOPE_ROLLUPS_CAP, USECS_PER_DAY, scope_day_start, scope_month_of};

fn make_cuts(nmeas: usize) -> Vec<[f64; 2]> {
    (0..nmeas)
        .map(|m| {
            let base = (m as f64) * 2.0 + 10.0;
            [base, base + 20.0]
        })
        .collect()
}

#[test]
fn base_bins_pad_zero_below_32_and_pad_two_at_or_above_32() {
    // Below 32 measures -> pad == 0 (8-byte header + cuts only).
    let mut mask_lo = SiftMeasMask::ZERO;
    mask_lo.set(0);
    mask_lo.set(31);
    let cuts = make_cuts(128);
    let bins_lo = base_bins_of(mask_lo, Some(&cuts), None);
    let wire_lo = encode_base_bins(&bins_lo);
    let hdr_mask = u32::from_le_bytes(wire_lo[0..4].try_into().unwrap());
    let hdr_pad = u32::from_le_bytes(wire_lo[4..8].try_into().unwrap());
    assert_eq!(hdr_mask, (1u32 << 0) | (1u32 << 31));
    assert_eq!(hdr_pad, 0);
    assert_eq!(wire_lo.len(), 8 + 2 * 16);
    let dec_lo = decode_base_bins(&wire_lo, None).unwrap();
    assert_eq!(dec_lo.bin_meas, mask_lo);
    assert_eq!(dec_lo.bin_cut[31], cuts[31]);

    // At/above 32 measures -> bin_meas == 0, pad == 2 (SIFT_SCOPE_MEAS_WORDS), followed by w[0..2].
    let mut mask_hi = SiftMeasMask::ZERO;
    mask_hi.set(3);
    mask_hi.set(32);
    mask_hi.set(99);
    let bins_hi = base_bins_of(mask_hi, Some(&cuts), None);
    let wire_hi = encode_base_bins(&bins_hi);
    let hi_hdr_mask = u32::from_le_bytes(wire_hi[0..4].try_into().unwrap());
    let hi_hdr_pad = u32::from_le_bytes(wire_hi[4..8].try_into().unwrap());
    assert_eq!(hi_hdr_mask, 0);
    assert_eq!(hi_hdr_pad, 2);
    assert_eq!(wire_hi.len(), 8 + 16 + 3 * 16);
    let dec_hi = decode_base_bins(&wire_hi, None).unwrap();
    assert_eq!(dec_hi.bin_meas, mask_hi);
    assert_eq!(dec_hi.bin_cut[32], cuts[32]);
    assert_eq!(dec_hi.bin_cut[99], cuts[99]);
}
