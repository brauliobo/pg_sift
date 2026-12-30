mod common;

use common::Rng;
use sift_codec::*;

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

#[test]
fn filter_live_two_parity_across_codecs() {
    use sift_host::MemHost;

    let assert_two = |vals: &[i64], ranges: &[(i64, i64, i64, i64)], live: Option<&[u64]>| {
        let host = MemHost::default();
        let mut blob = Vec::new();
        encode_chunk(
            &mut blob,
            CcKind::Int,
            vals,
            None,
            &CcPolicy::default(),
            &host,
        )
        .unwrap();
        let chunk = CcChunk::open(&blob, true, &host).unwrap();
        let nw = vals.len().div_ceil(64);
        let (mut got, mut b1, mut b2) = (vec![0u64; nw], vec![0u64; nw], vec![0u64; nw]);
        for &(lo1, hi1, lo2, hi2) in ranges {
            chunk
                .filter_live_two(lo1, hi1, lo2, hi2, live, &mut got)
                .unwrap();
            chunk.filter_live(lo1, hi1, live, &mut b1).unwrap();
            chunk.filter_live(lo2, hi2, live, &mut b2).unwrap();
            for w in 0..nw {
                let mask = live.map_or(u64::MAX, |l| l[w]);
                assert_eq!(got[w] & mask, (b1[w] | b2[w]) & mask);
            }
        }
    };

    let cases: &[Vec<i64>] = &[
        vec![500; 256],
        (0..2500).map(|i| 9000 + ((i * 7) % 730)).collect(),
        (0..2500).map(|i| 10000 + i * 3).collect(),
        (0..2500).map(|i| 100 + (i / 50) * 10).collect(),
        (0..2500).map(|i| [10, 50, 200, 900, 1500][i % 5]).collect(),
        (0..2500).map(|i| 1000 + ((i * 13) % 50) * 100).collect(),
    ];
    let ranges = [
        (9100, 9130, 9465, 9495),
        (100, 200, 900, 1500),
        (10050, 10200, 16000, 16500),
        (100, 300, 250, 400),
        (99999, 100000, -100, -50),
    ];
    for vals in cases {
        assert_two(vals, &ranges, None);
        let nw = vals.len().div_ceil(64);
        let mut live = vec![0u64; nw];
        live[0] = 0x5555_5555_5555_5555;
        if nw > 16 {
            live[16] = 0xAAAA_AAAA_AAAA_AAAA;
        }
        assert_two(vals, &ranges, Some(&live));
    }
}
