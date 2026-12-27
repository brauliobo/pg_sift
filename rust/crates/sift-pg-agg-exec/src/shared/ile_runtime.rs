use super::*;
unsafe extern "C" {
    pub(super) fn sift_ile_const_string(arg0: *mut c_void, out: *mut u64) -> SiftStatus;
    pub(super) fn sift_ile_text(
        arg0: *mut c_void,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_uuid(arg0: u64, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_ile_const_value(arg0: *mut c_void, out: *mut u64) -> SiftStatus;
    pub(super) fn sift_ile_time_limits(out: *mut u64) -> SiftStatus;
    pub(super) fn sift_ile_commute(arg0: u64, out: *mut u64) -> SiftStatus;
    pub(super) fn sift_ile_switch(arg0: *mut c_void, out: *mut u64) -> SiftStatus;
    pub(super) fn sift_ile_alloc(
        ctx: *mut c_void,
        size: u64,
        zero: bool,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_free(
        arg0: *mut c_void,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_owned(
        arg0: u64,
        arg1: *mut c_void,
        arg2: u64,
        arg3: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_reset(
        arg0: u64,
        arg1: u64,
        arg2: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_hooks(
        arg0: u64,
        arg1: *mut c_void,
        arg2: u64,
        arg3: *mut c_void,
        arg4: u64,
        arg5: *mut c_void,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_store_stats(
        arg0: u64,
        arg1: u64,
        arg2: u64,
        arg3: u64,
        arg4: u64,
        arg5: u64,
        arg6: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_card(arg0: *mut c_void, arg1: u64, out: *mut u64) -> SiftStatus;
    pub(super) fn sift_ile_unpack(
        arg0: u64,
        arg1: u64,
        arg2: u64,
        arg3: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_bind(
        arg0: u64,
        arg1: u64,
        arg2: u64,
        arg3: u64,
        arg4: u64,
        arg5: u64,
        arg6: *mut c_void,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_close(
        arg0: u64,
        arg1: u64,
        arg2: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_custom_state(
        arg0: u64,
        arg1: u64,
        arg2: *mut c_void,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_slot(
        arg0: u64,
        arg1: u64,
        arg2: u64,
        arg3: u64,
        arg4: *mut c_void,
        arg5: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_explain(
        arg0: u64,
        arg1: u64,
        arg2: u64,
        arg3: u64,
        arg4: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_rank(
        arg0: u64,
        arg1: u64,
        arg2: u64,
        arg3: u64,
        arg4: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_visibility(
        arg0: u64,
        arg1: u64,
        arg2: u64,
        arg3: u64,
        arg4: u64,
        arg5: u64,
        arg6: u64,
        arg7: u64,
        arg8: u64,
        arg9: *mut c_void,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
