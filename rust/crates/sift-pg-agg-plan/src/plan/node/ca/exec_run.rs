use crate::plan::node::ca::*;
unsafe extern "C" {
    pub(super) fn sift_ca_execution(
        flag0: *mut bool,
        flag1: *mut bool,
        flag2: *mut bool,
        flag3: *mut bool,
        flag4: *mut bool,
        arg0: *mut *mut c_void,
        arg1: *mut *mut c_void,
        arg2: *mut *mut c_void,
        arg3: *mut *mut c_void,
        arg4: *mut *mut c_void,
        arg5: *mut *mut c_void,
        arg6: *mut *mut c_void,
        arg7: *mut *mut c_void,
        index0: *mut i32,
        index1: *mut i32,
        index2: *mut i32,
    ) -> SiftStatus;
    pub(super) fn sift_ca_outputs(
        arg0: *mut *mut c_void,
        arg1: *mut *mut c_void,
        arg2: *mut *mut c_void,
        arg3: *mut *mut c_void,
        arg4: *mut *mut c_void,
        arg5: *mut *mut c_void,
        arg6: *mut *mut c_void,
        index0: *mut i32,
        index1: *mut i32,
    ) -> SiftStatus;
    pub(super) fn sift_ca_release(
        arg0: *mut c_void,
        arg1: *mut *mut c_void,
        arg2: *mut *mut c_void,
    ) -> SiftStatus;
    pub(super) fn sift_ca_keys(
        arg0: *mut *mut c_void,
        arg1: *mut *mut c_void,
        arg2: *mut *mut c_void,
        arg3: *mut *mut c_void,
        index0: *mut i32,
        index1: *mut i32,
    ) -> SiftStatus;
    pub(super) fn sift_ca_source_info(
        arg0: *mut *mut c_void,
        arg1: *mut *mut c_void,
        index0: *mut i32,
        index1: *mut i32,
        index2: *mut i32,
        input_s1: i32,
    ) -> SiftStatus;
    pub(super) fn sift_ca_set_keys(arg0: *mut c_void, arg1: *mut c_void) -> SiftStatus;
    pub(super) fn sift_ca_sources(
        arg0: *mut c_void,
        arg1: *mut *mut c_void,
        index1: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_entered(arg0: *mut c_void) -> SiftStatus;
    pub(super) fn sift_ca_scan_route(
        enabled: bool,
        deferred: *mut bool,
        state: *mut c_void,
    ) -> SiftStatus;
    pub(super) fn sift_ca_avgs(arg0: *mut c_void, index1: i32) -> SiftStatus;
    pub(super) fn sift_ca_ran(
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: *mut c_void,
    ) -> SiftStatus;
    pub(super) fn sift_ca_keep_ctx(
        flag0: *mut bool,
        arg0: *mut c_void,
        arg1: *mut c_void,
        index1: i32,
    ) -> SiftStatus;
    pub(super) fn sift_ca_skipped(
        flag0: *mut bool,
        arg0: *mut *mut c_void,
        arg1: *mut *mut c_void,
        arg2: *mut *mut c_void,
        arg3: *mut *mut c_void,
        value0: *mut u64,
    ) -> SiftStatus;
    pub(super) fn sift_ca_totals(
        arg0: *mut c_void,
        arg1: *mut c_void,
        arg2: *mut c_void,
    ) -> SiftStatus;
    pub(super) fn sift_ca_values(
        arg0: *mut *mut c_void,
        arg1: *mut *mut c_void,
        arg2: *mut *mut c_void,
        arg3: *mut *mut c_void,
        arg4: *mut *mut c_void,
        arg5: *mut *mut c_void,
        arg6: *mut *mut c_void,
        input_p1: *mut c_void,
    ) -> SiftStatus;
    pub(super) fn sift_ca_deferred(arg0: *mut c_void) -> SiftStatus;
    pub(super) fn sift_ca_done(
        flag0: *mut bool,
        arg0: *mut *mut c_void,
        arg1: *mut *mut c_void,
    ) -> SiftStatus;
}
