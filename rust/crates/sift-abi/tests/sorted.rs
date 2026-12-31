use sift_abi::sorted::{set_meets_i64, sort_dedup};

#[test]
fn sort_dedup_moves_distinct_keys_to_the_front() {
    for (keys, distinct) in [
        (vec![], vec![]),
        (vec![7], vec![7]),
        (vec![3, 1, 3, 2, 1], vec![1, 2, 3]),
        (vec![i64::MAX, i64::MIN, i64::MAX], vec![i64::MIN, i64::MAX]),
    ] {
        let mut sorted = keys.clone();
        let n = sort_dedup(&mut sorted);
        assert_eq!(sorted[..n], distinct, "{keys:?}");
    }
}

#[test]
fn set_meets_includes_both_bounds() {
    let set = [10, 20, 30];
    for (lo, hi, meets) in
        [(15, 25, true), (21, 29, false), (30, 40, true), (0, 10, true), (31, 99, false), (25, 15, false)]
    {
        assert_eq!(set_meets_i64(&set, lo, hi), meets, "{lo}..={hi}");
    }
    assert!(!set_meets_i64(&[], i64::MIN, i64::MAX));
}
