use sift_abi::col::{SIFT_COLD_NET, SIFT_COLD_SHAPE, SIFT_COLT_BOOL, SIFT_COLT_VARLENA};
use sift_pg_base::abi::agg_types::{CSiftAggCall, CSiftAggSpec};
use sift_pg_base::abi::consts::{SIFT_COL_SHAPE_INET, SIFT_COL_SHAPE_RANGE};
use sift_pg_base::abi::counted::BorrowedCountedArray;
use sift_pg_base::abi::sift_types::SiftColDef;
use sift_pg_base::zero::FromZeros;

#[test]
fn argument_vectors_follow_two_per_aggregate_then_extras_then_filters() {
    let mut calls: [CSiftAggCall; 3] = FromZeros::new_zeroed();
    (calls[0].nxcols, calls[2].nxcols) = (2, 1);
    let mut spec: Box<CSiftAggSpec> = Box::new(FromZeros::new_zeroed());
    assert_eq!((spec.filter_vec(), spec.vectors()), (0, 0));
    // SAFETY: `calls` outlives `spec` and does not change.
    spec.calls = unsafe { BorrowedCountedArray::from_slice(&calls).unwrap().into_raw() };
    spec.nfcols = 4;
    assert_eq!([0, 1, 2].map(|j| spec.extra_vec(j)), [6, 8, 8]);
    assert_eq!((spec.filter_vec(), spec.vectors()), (9, 13));
}

#[test]
fn only_the_first_lane_of_a_shaped_column_has_a_shape() {
    let range = SiftColDef { col_type: SIFT_COLT_VARLENA, flags: SIFT_COLD_SHAPE, lanes: 3, ..Default::default() };
    let net = SiftColDef { flags: SIFT_COLD_SHAPE | SIFT_COLD_NET, ..range };
    for (def, shape) in [
        (range, SIFT_COL_SHAPE_RANGE),
        (net, SIFT_COL_SHAPE_INET),
        (SiftColDef { lane: 1, ..net }, 0),
        (SiftColDef { col_type: SIFT_COLT_BOOL, ..net }, 0),
        (SiftColDef { flags: SIFT_COLD_NET, ..net }, 0),
        (SiftColDef { lanes: 2, ..range }, 0),
    ] {
        assert_eq!(def.shape(), shape, "{def:?}");
    }
}

#[test]
fn presence_columns_end_in_present_after_a_member_name() {
    for (path, present) in [(c"a#present", true), (c"#present", false), (c"a", false), (c"a#presents", false)] {
        // SAFETY: `path` is a C string.
        assert_eq!(
            unsafe { SiftColDef { path: path.as_ptr(), ..Default::default() }.is_present() },
            present,
            "{path:?}"
        );
    }
    // SAFETY: a null path is allowed.
    assert!(!unsafe { SiftColDef::default().is_present() });
}
