use sift_planner::{agg2::star_period_ranges, star_write_int_keys};

#[test]
fn integer_push_initializes_only_the_matching_prefix() {
    let mut keys = [42; 5];
    let values = [i64::MIN, -2, 0, 1, i64::MAX];
    let n = star_write_int_keys(values, -2, 1, &mut keys);
    assert_eq!(n, 3);
    assert_eq!(keys, [-2, 0, 1, 42, 42]);
    assert_eq!(star_write_int_keys(values, 2, 3, &mut keys), 0);
    assert_eq!(star_write_int_keys([], 0, 1, &mut []), 0);
}

#[test]
fn period_push_closes_bounds_before_merging_and_budgeting() {
    let lo = [i64::MIN, 0, 2, 7, 10, i64::MAX];
    let hi = [i64::MIN, 3, 5, 9, 13, i64::MAX];
    assert_eq!(
        star_period_ranges(&lo, &hi, false, false, 3),
        [(1, 4), (8, 8), (11, 12)]
    );
    assert_eq!(
        star_period_ranges(&lo, &hi, false, false, 2),
        [(1, 4), (8, 12)]
    );
    assert_eq!(
        star_period_ranges(&lo, &hi, true, true, 1),
        [(i64::MIN, i64::MAX)]
    );
}

#[test]
fn unbudgeted_period_union_preserves_membership() {
    for mask in 0u32..256 {
        let lo: Vec<i64> = (0..8).filter(|i| mask & (1 << i) != 0).collect();
        let hi: Vec<_> = lo.iter().map(|x| x + x % 4).collect();
        for (left, right) in [(false, false), (false, true), (true, false), (true, true)] {
            let ranges = star_period_ranges(&lo, &hi, left, right, 8);
            for x in -1..12 {
                let expected = lo
                    .iter()
                    .zip(&hi)
                    .any(|(&a, &b)| (x > a || left && x == a) && (x < b || right && x == b));
                assert_eq!(ranges.iter().any(|&(a, b)| (a..=b).contains(&x)), expected);
            }
        }
    }
}
