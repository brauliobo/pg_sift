use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};

unsafe extern "C" {
    pub(crate) fn f2e_close(rel: *mut sift_abi::HostRel, is_index: bool, ctx: *mut c_void);
    pub(crate) fn f2e_verify(
        rel: *mut sift_abi::HostRel,
        heap: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn f2e_diagnostic_open(
        fcinfo: *mut sift_abi::HostCallInfo,
        indexoid: u32,
        ctx: *mut c_void,
        index: *mut *mut sift_abi::HostRel,
        heap: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn f2e_worker_state(
        rel: *mut sift_abi::HostRel,
        derived: bool,
        failures: u32,
        last_error: u32,
        message: *const core::ffi::c_char,
        parts: *mut i64,
        slabs: *mut i64,
        retry: *mut i64,
        code: *mut u32,
        running: *mut bool,
        skipped: *mut bool,
        detail: *mut *const core::ffi::c_char,
        sqlstate: *mut *const core::ffi::c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn f2e_maint_status(
        rel: *mut sift_abi::HostRel,
        heap: *mut u32,
        blockers: *mut u64,
        has_stats: *mut bool,
        vacuumed: *mut bool,
        last_vacuum: *mut i64,
        changes: *mut i64,
        threshold: *mut i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn f2e_text(
        name: *const core::ffi::c_char,
        result: *mut usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn f2e_set_null(fcinfo: *mut sift_abi::HostCallInfo);
    pub(crate) fn f2e_plan_cut(
        rel: *mut sift_abi::HostRel,
        parts: *mut c_void,
        n: i32,
        part_id: u64,
        crowded: bool,
        groups: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn f2e_schema(
        rel: *mut sift_abi::HostRel,
        ncols: *mut i32,
        simd: *mut *const core::ffi::c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn f2e_tracking(
        rel: *mut sift_abi::HostRel,
        enabled: *mut bool,
        active: *mut bool,
        sealed: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn f2e_check_maintain(
        rel: *mut sift_abi::HostRel,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn f2e_job_name(job: i32, name: *mut *const core::ffi::c_char);
    pub(crate) fn f2e_shrink_name(reason: i32, name: *mut *const core::ffi::c_char);
    pub(crate) fn f2e_clustering(
        fcinfo: *mut sift_abi::HostCallInfo,
        result: *mut usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn f2e_maintain(
        fcinfo: *mut sift_abi::HostCallInfo,
        result: *mut usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn f2e_unguard(rel: *mut sift_abi::HostRel, guarded: bool);
    pub(crate) fn f2e_derived_parts(
        rel: *mut sift_abi::HostRel,
        visit: unsafe extern "C" fn(
            *mut sift_abi::HostRel,
            u64,
            *const crate::f2::storage::abi::structs::CSiftPartDesc,
            *mut c_void,
        ),
        arg: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn f2e_guard(
        rel: *mut sift_abi::HostRel,
        derived: bool,
        guarded: *mut bool,
        blocks: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn f2e_shrink(
        fcinfo: *mut sift_abi::HostCallInfo,
        rel: *mut sift_abi::HostRel,
        empty: bool,
        blocks: *mut u64,
        min_safe: *mut u64,
        horizon: *mut u64,
        standby_hz: *mut u64,
        vac_reading: *mut bool,
        standby_blocks: *mut bool,
        blocker: *mut *const core::ffi::c_char,
        tail: *mut *const core::ffi::c_char,
        policy: *mut *const core::ffi::c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn f2e_column_name(
        rel: *mut sift_abi::HostRel,
        col: i32,
        name: *mut *const core::ffi::c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn f2e_leaf(
        rel: *mut sift_abi::HostRel,
        col: i32,
        scalar: *mut bool,
        path: *mut *const core::ffi::c_char,
        type_name: *mut *const core::ffi::c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn f2e_result_info(fcinfo: *mut sift_abi::HostCallInfo, result: *mut *mut c_void);
    pub(crate) fn f2e_open(
        fcinfo: *mut sift_abi::HostCallInfo,
        mode: i32,
        index: *mut *mut c_void,
        blocks: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn f2e_srf(
        fcinfo: *mut sift_abi::HostCallInfo,
        shape: i32,
        result: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn f2e_emit(
        fcinfo: *mut sift_abi::HostCallInfo,
        rsi: *mut c_void,
        fields: *const crate::storage::root::maint::sql::F2eField,
        n: usize,
        result: *mut usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
