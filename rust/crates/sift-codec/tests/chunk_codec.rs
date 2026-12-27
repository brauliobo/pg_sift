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

#[test]
fn alprd_estimates_match_sample_histograms() {
    let mut rng = Rng::new(123);
    let mut sample = [0.0; 128];
    for n in 0..=sample.len() {
        for distinct in [1, 8, 9, 16, 128] {
            for value in &mut sample[..n] {
                *value = f64::from_bits((u64::from(rng.below(distinct)) << 56) | rng.next() >> 8);
            }
            let tz = alprd_trailing_zeros(&sample[..n]);
            let mut best = u64::MAX;
            for left in 8..=16 {
                let right = 64 - left - u64::from(tz);
                if right == 0 || n == 0 {
                    continue;
                }
                let mut freq = std::collections::BTreeMap::new();
                for x in &sample[..n] {
                    *freq.entry(x.to_bits() >> (64 - left)).or_insert(0usize) += 1;
                }
                let mut counts = freq.into_values().collect::<Vec<_>>();
                counts.sort_unstable();
                let misses = n - counts.iter().rev().take(8).sum::<usize>();
                if misses <= n / 16 {
                    let bytes = 24
                        + (4097u64 * 3).div_ceil(8)
                        + (4097 * right).div_ceil(8)
                        + 4 * (4097 * misses / n) as u64;
                    best = best.min(bytes);
                }
            }
            assert_eq!(est_alprd(&sample, n as u32, 4097, tz), best);
        }
    }
}
