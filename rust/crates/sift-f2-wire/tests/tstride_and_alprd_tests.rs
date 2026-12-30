use sift_f2_wire::alprd_encode::{encode_alp_rd_body, f8_take_sample_slice};
use sift_f2_wire::tstride::{
    TimeStride, build_tstrides, decode_tstride_section, encode_tstride_section,
};

#[test]
fn tstride_build_encode_decode_roundtrip() {
    let times: Vec<i64> = (0..600).map(|i| 1_000_000 + i * 1000).collect();
    let mut built = [TimeStride::default(); 32];
    let ns = build_tstrides(&times, None, &mut built);
    assert_eq!(ns, 3);
    assert_eq!(built[0].time_min, 1_000_000);
    assert_eq!(built[0].time_max, 1_000_000 + 255 * 1000);

    let g1 = [
        TimeStride {
            time_min: i64::MAX,
            time_max: i64::MIN,
        },
        TimeStride {
            time_min: -5000,
            time_max: -1000,
        },
    ];
    let sec = encode_tstride_section(&[&built[..ns as usize], &[], &g1]);
    let mut out = [TimeStride::default(); 32];
    let got0 = decode_tstride_section(&sec, 0, &mut out);
    assert_eq!(got0, Some(3));
    assert_eq!(&out[..3], &built[..3]);

    let got1 = decode_tstride_section(&sec, 1, &mut out);
    assert_eq!(got1, Some(0));

    let got2 = decode_tstride_section(&sec, 2, &mut out);
    assert_eq!(got2, Some(2));
    assert_eq!(&out[..2], &g1);
    assert_eq!(decode_tstride_section(&sec, 3, &mut out), None);
}

#[test]
fn alprd_sample_and_encode() {
    let vals: Vec<f64> = (0..200).map(|i| 100.0 + (i as f64) * 0.25).collect();
    let mut samp = [0.0f64; 128];
    let sn = f8_take_sample_slice(&vals, &mut samp, 32);
    assert_eq!(sn, 128);
    assert_eq!(samp[0], 100.0);
    let dict = [vals[0].to_bits() >> 56; 8].map(|x| x as u16);
    let body = encode_alp_rd_body(&vals, 8, 0, &dict, 1);
    assert!(body.len() > 8 + 16);
    assert_eq!(body[0], 8);
    assert_eq!(body[1], 1);
}
