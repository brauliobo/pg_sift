use super::*;
#[derive(Debug)]
pub struct F1Host {
    pub sift_ctest_key: sift_pg_base::host_type!(rs_unsafe, (&sift_pg_col::host::types::CCTest, i64), bool),
    pub ref_cmp: sift_pg_base::host_type!(rs_unsafe, (&RowRefC, &RowRefC, &OrderCtxC), core::cmp::Ordering),
    pub sift_col_track_on: sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::HostRel), bool),
    pub sift_col_track_orphan_fired: sift_pg_base::host_type!(c_safe, (), ()),
    pub sift_maint_standby_streams: sift_pg_base::host_type!(c_safe, (), bool),
}
