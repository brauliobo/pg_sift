use sift_agg_exec::win_datebin_calc::{
    SDB_INTERVAL_RANGE, SDB_OK_CODE, SDB_ORIGIN_RANGE, SDB_STRIDE_MONTHS, SDB_STRIDE_NOT_POSITIVE,
    calendar_date_timestamp, timestamp_to_calendar_date, ts_finite, validate_datebin_stride,
};
use sift_agg_vexpr::USECS_PER_DAY;

#[test]
fn datebin_stride_validation_and_calendar_conversions() {
    assert!(ts_finite(0));
    assert!(!ts_finite(i64::MIN));
    assert!(!ts_finite(i64::MAX));

    assert_eq!(validate_datebin_stride(i64::MIN, 0, 1, 0), (SDB_ORIGIN_RANGE, 0));
    assert_eq!(validate_datebin_stride(0, 1, 0, 0), (SDB_STRIDE_MONTHS, 0));
    assert_eq!(validate_datebin_stride(0, 0, 0, 0), (SDB_STRIDE_NOT_POSITIVE, 0));
    assert_eq!(
        validate_datebin_stride(0, 0, i32::MAX, i64::MAX),
        (SDB_INTERVAL_RANGE, 0)
    );
    assert_eq!(
        validate_datebin_stride(0, 0, 1, 3_600_000_000),
        (SDB_OK_CODE, USECS_PER_DAY + 3_600_000_000)
    );

    assert_eq!(calendar_date_timestamp(0), Some(0));
    assert_eq!(calendar_date_timestamp(10), Some(10 * USECS_PER_DAY));
    assert_eq!(calendar_date_timestamp(i64::from(i32::MIN)), Some(i64::MIN));
    assert_eq!(calendar_date_timestamp(i64::from(i32::MAX)), Some(i64::MAX));

    assert_eq!(timestamp_to_calendar_date(USECS_PER_DAY * 3), 3);
    assert_eq!(timestamp_to_calendar_date(-1), -1);
    assert_eq!(timestamp_to_calendar_date(i64::MIN), i64::from(i32::MIN));
    assert_eq!(timestamp_to_calendar_date(i64::MAX), i64::from(i32::MAX));
}
