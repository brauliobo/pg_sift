#![allow(clippy::unwrap_used, clippy::expect_used)]

use sift_shred::{
    JsonbContainer, ShredDec, ShredType, f8_exact_int, int_fits, ovf_flags, shred_held_int,
};

#[test]
fn dec_float_and_integral_edge_cases() {
    let cases = [
        ("1.2345678901234567", false),
        ("-0.000012345678901234567", false),
        ("123456789012345678e-3", false),
        ("3.4028234e38", true),
        ("1.1754944e-38", true),
        ("16777217", true),
    ];
    for (text, is4) in cases {
        let d = ShredDec::parse(text.as_bytes()).unwrap();
        let got = d.to_float(text.as_bytes(), is4).unwrap();
        let want: f64 = if is4 {
            f64::from(text.parse::<f32>().unwrap())
        } else {
            text.parse::<f64>().unwrap()
        };
        assert_eq!(got.to_bits(), want.to_bits(), "text={text}");
    }

    let mut wide = String::from("0.");
    for i in 2..600 {
        wide.push(char::from(b'0' + (i % 10) as u8));
    }
    let d = ShredDec::parse(wide.as_bytes()).unwrap();
    let got = d.to_float(wide.as_bytes(), false).unwrap();
    assert_eq!(got.to_bits(), wide.parse::<f64>().unwrap().to_bits());

    let under = ShredDec::parse(b"1e-500").unwrap();
    assert_eq!(under.to_float(b"1e-500", false), None);
    let neg_zero = ShredDec::parse(b"-0.0").unwrap();
    assert_eq!(
        neg_zero.to_float(b"-0.0", false).unwrap().to_bits(),
        0.0f64.to_bits()
    );

    let near_one = b"1.00000000000000000000001";
    let d_near = ShredDec::parse(near_one).unwrap();
    assert_eq!(d_near.to_float(near_one, false), None);
    assert!(f8_exact_int(42.0));
    assert!(!f8_exact_int(42.5));
    assert!(!f8_exact_int(9_007_199_254_740_992.0));

    assert_eq!(
        int_fits(ShredType::Int2, true, 32768),
        Some(i64::from(i16::MIN))
    );
    assert_eq!(int_fits(ShredType::Int2, false, 32768), None);
    assert_eq!(
        int_fits(ShredType::Int8, true, (i64::MAX as u64) + 1),
        Some(i64::MIN)
    );
    assert_eq!(
        int_fits(ShredType::Int8, false, (i64::MAX as u64) + 1),
        None
    );
}
