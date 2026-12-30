use sift_f2_part::promo_codec::{
    PromoShape, SIFT_PROMO_BOOL, SIFT_PROMO_DATE, SIFT_PROMO_FLAG_TS_T_SEP,
    SIFT_PROMO_FLAG_TS_Z_SUFFIX, SIFT_PROMO_INT64, SIFT_PROMO_NSLOTS, SIFT_PROMO_NUM64,
    SIFT_PROMO_TIMESTAMPTZ, civil_from_days, days_from_civil, f64_key, format_non_float_value,
    key_f64, pick_slot, promo_valid, promo_value, slot_promo_shape,
};

#[test]
fn promo_codec_roundtrips() {
    assert_eq!(
        civil_from_days(days_from_civil(2026, 12, 30)),
        (2026, 12, 30)
    );
    assert_eq!(civil_from_days(days_from_civil(1970, 1, 1)), (1970, 1, 1));
    assert_eq!(key_f64(f64_key(-123.5)), -123.5);
    assert!(f64_key(-10.0) < f64_key(0.0));
    assert!(f64_key(0.0) < f64_key(10.0));

    let cases: &[(PromoShape, &[u8])] = &[
        (
            PromoShape {
                kind: SIFT_PROMO_BOOL,
                flags: 0,
                param: 0,
                orig_tag: 0,
            },
            b"true",
        ),
        (
            PromoShape {
                kind: SIFT_PROMO_BOOL,
                flags: 0,
                param: 0,
                orig_tag: 0,
            },
            b"false",
        ),
        (
            PromoShape {
                kind: SIFT_PROMO_INT64,
                flags: 0,
                param: 0,
                orig_tag: 0,
            },
            b"-9876543210",
        ),
        (
            PromoShape {
                kind: SIFT_PROMO_NUM64,
                flags: 0,
                param: 2,
                orig_tag: 0,
            },
            b"123.45",
        ),
        (
            PromoShape {
                kind: SIFT_PROMO_DATE,
                flags: 0,
                param: 0,
                orig_tag: 0,
            },
            b"2026-07-04",
        ),
        (
            PromoShape {
                kind: SIFT_PROMO_TIMESTAMPTZ,
                flags: SIFT_PROMO_FLAG_TS_T_SEP | SIFT_PROMO_FLAG_TS_Z_SUFFIX,
                param: 3,
                orig_tag: 0,
            },
            b"2026-07-04T12:34:56.789Z",
        ),
    ];
    let mut out = [0u8; 40];
    for &(pm, raw) in cases {
        assert!(promo_valid(pm));
        let v = promo_value(pm, raw);
        assert!(v.is_some());
        if let Some(val) = v {
            let len = format_non_float_value(pm, val, &mut out);
            assert!(len.is_ok());
            if let Ok(n) = len {
                assert_eq!(&out[..n], raw);
            }
        }
    }

    let mut counts = [0usize; SIFT_PROMO_NSLOTS];
    counts[1] = 100;
    assert_eq!(pick_slot(&counts, 100), Some(1));
    assert_eq!(slot_promo_shape(1).kind, SIFT_PROMO_INT64);
}
