#![cfg(feature = "host-pg")]

use core::cell::Cell;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_agg::scan::fill::{F2ScanBatch, SIFT_BATCH_HAS_COL_DELTA};
use sift_pg_f2_agg::source::pred::CColView;
use sift_pg_f2_agg::views::ScanBatchView;

#[test]
fn deferred_columns_keep_the_batch_width_and_flags() {
    let mut column = CColView::new_zeroed();
    let storage = [Cell::new(column), Cell::new(column)];
    let batch =
        F2ScanBatch { views: storage.as_ptr().cast(), batch_flags: SIFT_BATCH_HAS_COL_DELTA, ..Default::default() };
    let view = unsafe { ScanBatchView::from_ref(&batch, 1) };
    assert!(view.has_col_delta());
    assert!(view.column(1).is_none());
    assert!(view.column(0).unwrap().isnull.is_null());
    let nulls = [false];
    column.isnull = nulls.as_ptr();
    storage[0].set(column);
    assert_eq!(view.column(0).unwrap().isnull, nulls.as_ptr());
}
