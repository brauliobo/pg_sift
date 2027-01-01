use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};
sift_pg_base::pg_status! {
    pub fn sift_pg_f2exec_agg_star_open_raw(p_0: *mut c_void, p_1: *mut c_void);
    pub fn sift_pg_f2exec_agg_star_next_raw(p_0: *mut c_void, b_0: *mut bool);
    pub fn sift_pg_f2exec_agg_star_attach(p_0: *mut c_void, p_1: *mut c_void);
    #[link_name = "sift_pg_f2scan_agg_vet_begin"]
    pub fn sift_pg_f2exec_agg_vet_begin(p_0: *mut c_void, p_1: *mut sift_abi::HostRel, p_2: *mut sift_abi::HostSnap, p_3: *mut c_void);
    pub fn sift_pg_f2exec_agg_json_float_int(i_0: *mut i64, w_1: u32, s_1: *mut i32, f_0: f64);
    pub fn sift_pg_f2exec_agg_json_exception_read(p_0: *mut c_void, p_1: *mut c_void, p_2: *mut *mut c_void, i_0: *mut i64, w_1: u32, w_2: u32, w_3: *mut u32, s_1: *mut i32, s_2: i32, b_0: bool, f_0: *mut f64);
}
leaf_try!(CreateExecutorState, |r| r.arg0 = sift_pg_base::pg::server::CreateExecutorState());
leaf_try!(FreeExecutorState, |r| sift_pg_base::pg::externs::FreeExecutorState(r.state));
