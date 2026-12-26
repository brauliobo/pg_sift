use super::*;
fn host() -> &'static AmHost {
    &super::host().am
}
sift_pg_base::host_table! {
AmHost;
c_unsafe fn sift_col_rel_private(idx: *mut c_void, cx: *mut c_void) -> *mut c_void;
c_unsafe fn sift_col_plan_memo(p: *mut u64) -> *mut c_void;
}
