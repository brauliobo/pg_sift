use sift_agg_vexpr::datebin::{DATEBIN_INTERVAL_RANGE, datebin_fixed_row, recip_of};

#[test]
fn reciprocal_bins_match_euclidean_floor_on_both_sides_of_origin() {
    for stride in [1i64, 2, 7, 1_000_000] {
        for ts in [-100, -1, 0, 2, 3, 4, 100, i32::MAX as i64] {
            let expected = ts - (ts - 3).rem_euclid(stride);
            assert_eq!(
                datebin_fixed_row(ts, 3, stride, recip_of(stride as u64)),
                Ok(expected)
            );
        }
    }
}

#[test]
fn timestamp_difference_overflow_is_reported() {
    assert_eq!(
        datebin_fixed_row(i64::MAX - 1, -10, 7, 0),
        Err(DATEBIN_INTERVAL_RANGE)
    );
}
