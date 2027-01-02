use core::ffi::{CStr, c_void};
use sift_abi::{HostCallInfo, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::abi::engine::CErrCtx;
use sift_pg_sys::pg;

pub(crate) fn close_rel(rel: &HostRel, is_index: bool, ctx: Option<&mut CErrCtx>) {
    // SAFETY: `rel` is an open relation held with `AccessShareLock`; `ctx` if present was pushed on `error_context_stack`.
    unsafe {
        if is_index {
            pg::index_close(rel.as_ptr().cast(), pg::AccessShareLock);
        } else {
            pg::relation_close(rel.as_ptr().cast(), pg::AccessShareLock);
        }
        if let Some(ctx) = ctx {
            (crate::host::bindings().crt.sift_errctx_pop)(ctx);
        }
    }
}

pub(crate) fn set_call_null(fcinfo: &HostCallInfo) {
    // SAFETY: `fcinfo` is a live `FunctionCallInfoBaseData` for the current SQL call.
    unsafe { (*fcinfo.as_ptr().cast::<pg::FunctionCallInfoBaseData>()).isnull = true };
}

pub(crate) fn text_datum(name: &CStr) -> Result<usize, SiftError> {
    // SAFETY: `name` is a valid NUL-terminated C string; `cstring_to_text` runs inside `pg_try_call`.
    unsafe { sift_pg_base::pg::pg_try_call(|| pg::PointerGetDatum(pg::cstring_to_text(name.as_ptr()))) }
}

pub(crate) fn guard_read(rel: &HostRel, derived: bool) -> Result<(bool, u32), SiftError> {
    // SAFETY: `rel` is an open relation; `sift_horizon_read_guard` and `RelationGetNumberOfBlocksInFork` run in `pg_try_call`.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let guarded = derived && sift_pg_table::host::sift_horizon_read_guard(rel.as_ptr());
            let blocks = pg::RelationGetNumberOfBlocksInFork(rel.as_ptr().cast(), pg::ForkNumber::MAIN_FORKNUM);
            (guarded, blocks)
        })
    }
}

pub(crate) fn unguard_read(rel: &HostRel, guarded: bool) {
    // SAFETY: `rel` matches the prior `guard_read` call.
    unsafe { (crate::host::bindings().crt.sift_horizon_read_unguard)(rel.as_ptr(), guarded) };
}

unsafe extern "C" {
    pub(crate) fn f2e_job_name(job: i32, name: *mut *const core::ffi::c_char);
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

}
sift_pg_base::pg_status! {
    pub(crate) fn f2e_verify(rel: *mut sift_abi::HostRel, heap: bool);
    pub(crate) fn f2e_diagnostic_open(fcinfo: *mut sift_abi::HostCallInfo, indexoid: u32, ctx: *mut c_void, index: *mut *mut sift_abi::HostRel, heap: *mut bool);
    pub(crate) fn f2e_worker_state(rel: *mut sift_abi::HostRel, caught: u32, reason: *const core::ffi::c_char, failures: u32, last_error: u32, message: *const core::ffi::c_char, retry: *mut i64, code: *mut u32, running: *mut bool, skipped: *mut bool, detail: *mut *const core::ffi::c_char, sqlstate: *mut *const core::ffi::c_char);
    pub(crate) fn f2e_maint_status(rel: *mut sift_abi::HostRel, heap: *mut u32, blockers: *mut u64, has_stats: *mut bool, vacuumed: *mut bool, last_vacuum: *mut i64, changes: *mut i64, threshold: *mut i64);
    pub(crate) fn f2e_plan_cut(rel: *mut sift_abi::HostRel, parts: *const c_void, n: i32, part_id: u64, crowded: bool, groups: *mut i32);
    pub(crate) fn f2e_schema(rel: *mut sift_abi::HostRel, ncols: *mut i32, simd: *mut *const core::ffi::c_char);
    pub(crate) fn f2e_tracking(rel: *mut sift_abi::HostRel, enabled: *mut bool, active: *mut bool, sealed: *mut bool);
    pub(crate) fn f2e_check_maintain(rel: *mut sift_abi::HostRel);
    pub(crate) fn f2e_clustering(fcinfo: *mut sift_abi::HostCallInfo, result: *mut usize);
    pub(crate) fn f2e_maintain(fcinfo: *mut sift_abi::HostCallInfo, result: *mut usize);
    pub(crate) fn f2e_shrink(fcinfo: *mut sift_abi::HostCallInfo, rel: *mut sift_abi::HostRel, empty: bool, blocks: *mut u64, min_safe: *mut u64, horizon: *mut u64, standby_hz: *mut u64, vac_reading: *mut bool, standby_blocks: *mut bool, blocker: *mut *const core::ffi::c_char, tail: *mut *const core::ffi::c_char, policy: *mut *const core::ffi::c_char);
    pub(crate) fn f2e_column_name(rel: *mut sift_abi::HostRel, col: i32, name: *mut *const core::ffi::c_char);
    pub(crate) fn f2e_leaf(rel: *mut sift_abi::HostRel, col: i32, scalar: *mut bool, path: *mut *const core::ffi::c_char, type_name: *mut *const core::ffi::c_char);
    pub(crate) fn f2e_open(fcinfo: *mut sift_abi::HostCallInfo, mode: i32, index: *mut *mut sift_abi::HostRel, blocks: *mut u32);
    pub(crate) fn f2e_srf(fcinfo: *mut sift_abi::HostCallInfo, shape: i32, result: *mut *mut c_void);
}
