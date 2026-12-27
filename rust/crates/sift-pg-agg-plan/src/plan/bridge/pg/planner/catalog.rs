use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};
unsafe extern "C" {
    pub(super) fn sift_pg_plan_agg_doc_chain(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut *mut c_void,
        i_1: *mut i64,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_list_make5(
        p_0: *mut *mut c_void,
        i_1: i64,
        i_2: i64,
        i_3: i64,
        u_0: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_memory_context_alloc(
        p_0: *mut c_void,
        p_1: *mut c_void,
        i_1: *mut i64,
        u_0: u64,
        u_1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_direct_function_call1(
        p_0: *mut c_void,
        p_1: *mut c_void,
        u_0: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
