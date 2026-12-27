use sift_f1_col::wide_num::{
    encode_nan_numeric, encode_w128_numeric, wide_cmp, wide_join, wide_zone_keeps,
};

#[test]
fn wide_join_and_cmp_respect_signed_low_lane_bias() {
    let sign_bit = i64::MIN;
    assert_eq!(wide_join(0, sign_bit), 0);
    assert_eq!(wide_join(0, sign_bit + 7692), 7692);
    assert_eq!(wide_join(-1, sign_bit.wrapping_sub(525_000)), -525_000);
    assert_eq!(wide_cmp(0, -10, 0, 5), -1);
    assert_eq!(wide_cmp(0, 5, 0, -10), 1);
    assert_eq!(wide_cmp(0, 5, 0, 5), 0);
}

#[test]
fn encode_w128_and_nan_numeric_formats() {
    let mut buf = [0u8; 64];
    let nan_len = encode_nan_numeric(&mut buf);
    assert_eq!(nan_len, 6);
    assert_eq!(u16::from_ne_bytes([buf[4], buf[5]]), 0xC000);

    let zero_len = encode_w128_numeric(0, 5, &mut buf);
    assert_eq!(zero_len, 6);

    let neg_len = encode_w128_numeric(-525_000, 5, &mut buf);
    assert!(neg_len >= 8);
    let hdr = u16::from_ne_bytes([buf[4], buf[5]]);
    assert_ne!(hdr & 0x2000, 0);
}

#[test]
fn wide_zone_keeps_prunes_disjoint_ranges() {
    const EQ: i32 = 1;
    const GE: i32 = 6;
    assert!(wide_zone_keeps(0, 0, 10, 0, 0, -100, 100, 0, EQ, 0, 0));
    assert!(!wide_zone_keeps(0, 0, 10, 0, 0, -100, -10, 0, EQ, 0, 5));
    assert!(!wide_zone_keeps(0, 0, 10, 0, 0, -100, -10, 0, GE, 0, 5));
    assert!(wide_zone_keeps(0, 0, 10, 0, 8, -100, -10, 0, EQ, 0, 5));
}
