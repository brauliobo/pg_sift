#![allow(clippy::unwrap_used, clippy::expect_used)]

use sift_f2_wire::daymask::*;
use sift_f2_wire::key_marks::*;

#[test]
fn key_encoding_preserves_order_across_types() {
    // Int8 ASC & DESC + NULLS_FIRST/LAST
    let col_asc = SiftKeyCol::new(SiftKeyKind::Int8, false, false);
    let col_desc = SiftKeyCol::new(SiftKeyKind::Int8, true, true);
    let mut a = [0u8; 16];
    let mut b = [0u8; 16];
    let mut c = [0u8; 16];
    encode_key_val(&col_asc, SiftKeyVal::Int(-10), &mut a).unwrap();
    encode_key_val(&col_asc, SiftKeyVal::Int(0), &mut b).unwrap();
    encode_key_val(&col_asc, SiftKeyVal::Null, &mut c).unwrap();
    assert!(a < b && b < c);

    encode_key_val(&col_desc, SiftKeyVal::Null, &mut a).unwrap();
    encode_key_val(&col_desc, SiftKeyVal::Int(100), &mut b).unwrap();
    encode_key_val(&col_desc, SiftKeyVal::Int(-5), &mut c).unwrap();
    assert!(a < b && b < c);

    // Float8: -inf < -1.0 < -0.0 == +0.0 < 1.0 < +inf < NaN
    let col_f8 = SiftKeyCol::new(SiftKeyKind::Float8, false, false);
    let fvals = [
        f64::NEG_INFINITY,
        -1.5,
        -0.0,
        0.0,
        1.5,
        f64::INFINITY,
        f64::NAN,
    ];
    let encs: Vec<[u8; 9]> = fvals
        .iter()
        .map(|&v| {
            let mut out = [0u8; 9];
            encode_key_val(&col_f8, SiftKeyVal::Float(v), &mut out).unwrap();
            out
        })
        .collect();
    assert!(encs[0] < encs[1]);
    assert!(encs[1] < encs[2]);
    assert_eq!(encs[2], encs[3]); // -0.0 == +0.0
    assert!(encs[3] < encs[4]);
    assert!(encs[4] < encs[5]);
    assert!(encs[5] < encs[6]); // NaN greatest

    // Numeric: -Infinity < -100 < -0.5 < 0 < 0.05 < 10 < Infinity < NaN
    let col_num = SiftKeyCol::new(SiftKeyKind::Numeric, false, false);
    let nums: &[&[u8]] = &[
        b"-Infinity",
        b"-100",
        b"-0.50",
        b"0.00",
        b"0.05",
        b"10",
        b"Infinity",
        b"NaN",
    ];
    let nencs: Vec<Vec<u8>> = nums
        .iter()
        .map(|&s| {
            let mut out = vec![0u8; 32];
            let (n, trunc) = encode_key_val(&col_num, SiftKeyVal::Bytes(s), &mut out).unwrap();
            assert!(!trunc);
            out.truncate(n);
            out
        })
        .collect();
    for pair in nencs.windows(2) {
        assert!(pair[0] < pair[1]);
    }
}
