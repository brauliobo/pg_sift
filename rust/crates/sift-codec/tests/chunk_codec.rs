#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{MockCompressHost, Rng};
use sift_abi::SiftStatus;
use sift_codec::kernels::{cc_words, pack32, rows_for};
use sift_codec::*;
use sift_host::MemHost;

fn pad8_vec(out: &mut Vec<u8>) {
    let rem = out.len() & 7;
    if rem != 0 {
        out.resize(out.len() + (8 - rem), 0);
    }
}

#[test]
fn float_key_order_and_roundtrip() {
    let vals = [
        f64::NEG_INFINITY,
        -f64::MAX,
        -1e100,
        -1.0,
        -f64::MIN_POSITIVE,
        -f64::from_bits(1),
        -0.0,
        0.0,
        f64::from_bits(1),
        f64::MIN_POSITIVE,
        1.0,
        1e100,
        f64::MAX,
        f64::INFINITY,
        f64::NAN,
    ];
    let keys: Vec<i64> = vals.iter().map(|&v| f8_key(v)).collect();
    for w in keys.windows(2) {
        assert!(
            w[0] < w[1],
            "keys not strictly ordered: {} >= {}",
            w[0],
            w[1]
        );
    }
    assert_eq!(f8_key(-0.0), -1);
    assert_eq!(f8_key(0.0), 0);
    for (&v, &k) in vals.iter().zip(keys.iter()) {
        let back = f8_from_key(k);
        if v.is_nan() {
            assert!(back.is_nan());
            assert_eq!(back.to_bits(), 0x7FF8_0000_0000_0000);
        } else {
            assert_eq!(back.to_bits(), v.to_bits());
        }
    }
}
