use core::ffi::c_void;
use sift_abi::handles::{
    SiftAggGenKeys, SiftAggSpec, SiftAggState, SiftBatchIter, SiftBatchSel, UnRun,
};
use sift_abi::{SiftErrBuf, SiftStatus};
sift_pg_base::pg_status! {
    pub(super) fn sift_pg_f2exec_agg_genkeys_new(p_0: *mut *mut sift_abi::HostMemCtx, p_1: *mut SiftAggSpec);
    pub(super) fn sift_pg_f2exec_agg_genkeys_intern(p_0: *mut SiftAggGenKeys, i_0: *mut i64, u_0: u64, s_1: i32);
    pub(super) fn sift_pg_f2exec_batch_iter_init(p_0: *mut *mut c_void, p_1: *mut SiftBatchSel, p_2: *mut *mut sift_abi::handles::SiftVec, p_3: *mut SiftBatchIter, p_4: *mut SiftBatchSel, u_0: u64, b_0: *mut bool);
    pub(super) fn sift_pg_f2exec_agg_star_open(p_0: *mut SiftAggState, b_0: *mut bool, b_1: bool);
    pub(super) fn sift_pg_f2exec_pg_capture_error(p_0: *mut UnRun, p_1: *mut *mut sift_abi::PgErrorData, p_2: *mut c_void, w_0: u32, s_0: i32);
}
