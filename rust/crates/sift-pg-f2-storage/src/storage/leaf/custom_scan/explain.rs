use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};
sift_pg_base::pg_status! {
    pub fn sift_pg_f2exec_scope_legs(p_1: *mut sift_abi::HostRel, p_2: *mut c_void, p_3: *mut c_void, i_0: i64, b_0: *mut bool);
    pub fn sift_pg_f2exec_agg_route_keys(p_1: *mut i64, p_2: *mut c_void, p_3: *mut *mut i64, i_0: i64, w_0: *mut u32, w_1: u32);
    pub fn sift_pg_f2exec_preagg_stored_close(p_0: *mut c_void);
    pub fn sift_pg_f2exec_preagg_stored_close_list(p_0: *mut sift_abi::PgList);
    pub fn sift_pg_f2exec_derived_list_close(p_0: *mut c_void);
    pub fn sift_pg_f2exec_derived_list_unlock(p_0: *mut c_void);
    pub fn sift_pg_f2exec_derived_list_release(p_0: *mut *mut sift_abi::handles::SiftDerivedListPart);
    pub fn sift_pg_f2exec_derived_list_load_deps(p_0: *mut c_void);
    pub fn sift_pg_f2exec_derived_list_mvcc_bypass(p_0: *mut c_void, p_1: *mut sift_abi::HostSnap, b_0: *mut bool);
}
sift_pg_base::pg_try_status_fns! {
    pub sift_pg_f2exec_index_endscan(p_0: *mut c_void) => sift_pg_sys::pg::index_endscan(p_0.cast());
}
