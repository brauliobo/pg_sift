use sift_agg_group::osa::{TDigest, pct_cont_positions};

#[test]
fn pct_positions_match_exact_boundaries() {
    let cases = [
        (0.0, 4, 0, 0),
        (0.5, 4, 1, 2),
        (0.5, 5, 2, 2),
        (1.0, 4, 3, 3),
        (0.5, 1, 0, 0),
        (0.5, 1usize << 40, (1usize << 39) - 1, 1usize << 39),
    ];
    for (fraction, n, lo, hi) in cases {
        assert_eq!(pct_cont_positions(fraction, n), (lo, hi));
    }
}

#[test]
fn tdigest_uniform_with_null_slots() {
    const TOTAL: usize = 100_000;
    let mut td = TDigest::new(200.0);
    let mut produced = 0usize;
    while produced < TOTAL {
        let mut vals = [0.0f64; 2048];
        let mut valid = [0u64; 2048 / 64];
        let mut n = 0usize;
        for i in 0..2048 {
            if produced >= TOTAL {
                break;
            }
            if i % 5 == 0 {
                vals[i] = f64::NAN;
            } else {
                let x = ((produced as u64).wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1)) % (TOTAL as u64);
                vals[i] = x as f64;
                valid[i >> 6] |= 1u64 << (i & 63);
                produced += 1;
            }
            n = i + 1;
        }
        for i in 0..n {
            if ((valid[i >> 6] >> (i & 63)) & 1) != 0 {
                td.add(vals[i]);
            }
        }
    }
    assert_eq!(td.count(), TOTAL as u64);
    let q0 = td.quantile(0.0).unwrap();
    let q1 = td.quantile(1.0).unwrap();
    assert!((0.0..=10.0).contains(&q0));
    assert!(q1 >= (TOTAL as f64) - 10.0);
    for q in [0.01, 0.05, 0.25, 0.50, 0.75, 0.95, 0.99, 0.999] {
        let got = td.quantile(q).unwrap();
        let want = q * (TOTAL as f64);
        assert!((got - want).abs() / (TOTAL as f64) < 0.005, "q={q} got={got} want={want}");
    }
}

#[test]
fn tdigest_merge_and_wire_roundtrip() {
    const PER_PART: usize = 25_000;
    let mut parts = [TDigest::new(200.0), TDigest::new(200.0), TDigest::new(200.0), TDigest::new(200.0)];
    for i in 0..PER_PART * 4 {
        let x = if (i & 1) != 0 { (i % 1000) as f64 } else { 10_000.0 + (i % 5000) as f64 };
        parts[i & 3].add(x);
    }
    let mut merged = TDigest::new(200.0);
    for p in &mut parts {
        let buf = p.encode();
        let decoded = TDigest::decode(&buf).expect("valid wire payload");
        merged.merge(&decoded);
    }
    assert_eq!(merged.count(), (PER_PART * 4) as u64);
    assert!((merged.quantile(0.25).unwrap() - 500.0).abs() < 30.0);
    assert!((merged.quantile(0.75).unwrap() - 12_500.0).abs() < 100.0);
    assert!((merged.disc(0.25).unwrap() - 500.0).abs() < 30.0);
}

#[test]
fn tdigest_special_values_order() {
    let mut td = TDigest::new(100.0);
    for _ in 0..10 {
        td.add(f64::NEG_INFINITY);
    }
    for i in 0..80 {
        td.add(i as f64);
    }
    for _ in 0..5 {
        td.add(f64::INFINITY);
    }
    for _ in 0..5 {
        td.add(f64::NAN);
    }
    assert_eq!(td.count(), 100);
    assert_eq!(td.quantile(0.0), Some(f64::NEG_INFINITY));
    assert_eq!(td.quantile(0.05), Some(f64::NEG_INFINITY));
    assert!((td.quantile(0.50).unwrap() - 40.0).abs() < 2.0);
    assert_eq!(td.quantile(0.92), Some(f64::INFINITY));
    assert!(td.quantile(0.98).unwrap().is_nan());
    assert!(td.quantile(1.0).unwrap().is_nan());
}
