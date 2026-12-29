use crate::c::{sift_host_alloc, sift_host_free};
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::{HostBufFile, PgExplainState, SiftErrBuf, SiftStatus};
sift_pg_base::pg_status! {
    fn sift_explain_open_group(es: *mut PgExplainState, grp: *const c_char, label: *const c_char, labeled: bool);
    fn sift_explain_close_group(es: *mut PgExplainState, grp: *const c_char, label: *const c_char, labeled: bool);
}
#[inline]
pub unsafe fn explain_text(
    es: *mut PgExplainState,
    label: *const c_char,
    val: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_pg_base::pg::pg_try_eb(err, || {
            sift_pg_base::pg::server::ExplainPropertyText(label, val, es)
        })
    }
}
#[inline]
pub unsafe fn explain_int(
    es: *mut PgExplainState,
    label: *const c_char,
    unit: *const c_char,
    val: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_pg_base::pg::pg_try_eb(err, || {
            sift_pg_base::pg::server::ExplainPropertyInteger(label, unit, val, es)
        })
    }
}
#[inline]
pub unsafe fn explain_uint(
    es: *mut PgExplainState,
    label: *const c_char,
    unit: *const c_char,
    val: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_pg_base::pg::pg_try_eb(err, || {
            sift_pg_base::pg::server::ExplainPropertyUInteger(label, unit, val, es)
        })
    }
}
#[inline]
pub unsafe fn mcxt_alloc(
    cx: *mut sift_abi::HostMemCtx,
    bytes: usize,
    zero: bool,
    out: *mut *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let p = sift_host_alloc(cx, ptr::null_mut(), bytes, 0, zero, err);
        if p.is_null() {
            return SiftStatus::ErrOom;
        }
        *out = p;
        SiftStatus::Ok
    }
}
#[inline]
pub unsafe fn mcxt_pfree(ptr: *mut u8) {
    if !ptr.is_null() {
        unsafe { sift_host_free(ptr) };
    }
}
sift_pg_base::pg_extern! {
    #[link_name = "sift_pg_mcxt_reset_if"]
    pub fn sift_ord_reset(cx: *mut sift_abi::HostMemCtx);
    #[link_name = "sift_pg_mcxt_delete_if"]
    pub fn sift_ord_delete(cx: *mut sift_abi::HostMemCtx);
    #[link_name = "MemoryContextMemAllocated"]
    pub fn sift_ord_ctx_mem(cx: *mut sift_abi::HostMemCtx, recurse: bool) -> u64;
    pub fn sift_ord_work_mem_bytes() -> usize;
    pub fn sift_ord_buffile_tell(f: *mut HostBufFile, fileno: *mut c_int, offset: *mut i64);
    pub fn sift_ord_buffile_create(cx: *mut sift_abi::HostMemCtx, out: *mut *mut HostBufFile, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_ord_phase_visit(which: u32);
}
pub use sift_ord_buffile_create as ord_buffile_create;
pub use sift_ord_buffile_tell as ord_buffile_tell;
pub use sift_ord_ctx_mem as ord_ctx_mem;
pub use sift_ord_delete as mcxt_delete;
pub use sift_ord_phase_visit as ord_phase_visit;
pub use sift_ord_reset as mcxt_reset;
pub use sift_ord_work_mem_bytes as ord_work_mem_bytes;
#[inline]
pub unsafe fn explain_group(
    open: bool,
    es: *mut PgExplainState,
    grp: *const c_char,
    label: *const c_char,
    labeled: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let group = if open {
        sift_explain_open_group
    } else {
        sift_explain_close_group
    };
    unsafe { group(es, grp, label, labeled, err) }
}
pub use sift_pg_base::pg::pg_special_vars;
