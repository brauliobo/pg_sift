use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};
sift_pg_base::pg_status! {
    #[link_name = "sift_pg_f2scan_un_emit_pg_pairs"]
    pub fn sift_pg_f2store_un_emit_pg_pairs(p_0: *mut c_void, s_1: i32);
    #[link_name = "sift_pg_f2scan_un_emit_arith_pairs"]
    pub fn sift_pg_f2store_un_emit_arith_pairs(p_0: *mut c_void, w_1: u32, s_1: i32);
}
