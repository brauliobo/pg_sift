use sift_vec::moments::{MomKind, WelfordAcc};

fn moments(n: i64, value: f64) -> WelfordAcc {
    let mut m = WelfordAcc::EMPTY;
    for _ in 0..n {
        m.add(value);
    }
    m
}

#[test]
fn welford_merge_handles_wide_mean_gap_and_real_overflow() {
    let big = 2e153_f64;
    let mut one = moments(1, 0.0);
    let many = moments(1000, big);
    one.merge(&many);
    let var = one.finalize(MomKind::VarPop).expect("must not overflow").expect("1001 rows have a variance");
    let expected = big * big / 1001.0 * (1000.0 / 1001.0);
    assert!((var / expected - 1.0).abs() < 1e-12, "variance {var} vs {expected}");

    let mut one_huge = moments(1, 0.0);
    let huge = moments(1000, 1e300);
    one_huge.merge(&huge);
    assert!(one_huge.finalize(MomKind::VarPop).is_err(), "means 1e300 apart must overflow");
}
