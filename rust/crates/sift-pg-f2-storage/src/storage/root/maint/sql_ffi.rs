use core::ffi::CStr;
use sift_abi::{HostCallInfo, HostRel};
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
