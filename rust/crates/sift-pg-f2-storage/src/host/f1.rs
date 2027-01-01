use super::*;
fn host() -> &'static F1Host {
    &super::host().f1
}
sift_pg_base::host_table! {
F1Host;
rs_unsafe fn sift_ctest_key(t: &sift_pg_col::host::types::CCTest, key: i64) -> bool;
rs_unsafe fn ref_cmp(x: &RowRefC, y: &RowRefC, c: &OrderCtxC) -> core::cmp::Ordering;
c_unsafe fn sift_col_track_on(index: *mut sift_abi::HostRel) -> bool;
c_safe fn sift_maint_standby_streams() -> bool;
}
