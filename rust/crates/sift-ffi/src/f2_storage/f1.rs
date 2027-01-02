use sift_pg_f2_storage::host::F1Host;
pub(super) const F1_HOST: F1Host = F1Host {
    sift_ctest_key: crate::f1::core::ctest::sift_ctest_key,
    ref_cmp: crate::f1::order::ref_cmp,
    sift_col_track_on: crate::f1::root::rowkey::sift_col_track_on,
    sift_col_track_orphan_fired: sift_pg_f1::track::orphan_worker::sift_col_track_orphan_fired,
    sift_maint_standby_streams: crate::f1::store::space_ops::sift_maint_standby_streams,
};
