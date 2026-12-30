use sift_f1_col::wide_codec::*;

#[test]
fn scaled_decimal_roundtrips_both_signed_limits() {
    let mut buf = [0; 64];
    for value in [i128::MIN, -1, 0, 1, i128::MAX] {
        for scale in [0, 1, 18, 38] {
            let n = w128_to_decimal(value, scale, &mut buf);
            assert_eq!(buf[n], 0);
            assert_eq!(decimal_to_w128(&buf[..n], scale), Ok(value));
        }
    }
}

#[test]
fn malformed_inexact_and_overflowing_decimals_are_distinct() {
    for (text, status) in [
        ("", SIFT_W128_BAD),
        (".", SIFT_W128_BAD),
        ("0.1", SIFT_W128_INEXACT),
        ("170141183460469231731687303715884105728", SIFT_W128_ABOVE),
    ] {
        assert_eq!(decimal_to_w128(text.as_bytes(), 0), Err(status));
    }
}
