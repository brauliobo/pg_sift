use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};
unsafe extern "C" {
    pub(super) fn sift_pg_f2exec_agg_genkeys_new(
        p_0: *mut *mut c_void,
        p_1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2exec_agg_genkeys_intern(
        p_0: *mut c_void,
        i_0: *mut i64,
        u_0: u64,
        s_1: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2exec_batch_iter_init(
        p_0: *mut *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        p_4: *mut c_void,
        u_0: u64,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2exec_agg_star_open(
        p_0: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2exec_pg_capture_error(
        p_0: *mut c_void,
        p_1: *mut *mut c_void,
        p_2: *mut c_void,
        w_0: u32,
        s_0: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
