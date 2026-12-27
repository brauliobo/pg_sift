//! Shared PG C-API leaf bridge for `src/host_pg/agg_exec_pg_tgv.c`:
//! `order` (BlockSort + RankSort), `vexpr` + `vexpr_ext` + `group/order`,
//! `gpu` + `fuse`, and `two-level` planner/executor.
//!
//! All PostgreSQL throwing calls in `agg_exec_pg_tgv.c` are wrapped in `SIFT_HOST_TRY`
//! so zero `siglongjmp` ever unwinds across a Rust stack frame.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostBufFile, PgExplainState, SiftErrBuf, SiftStatus};

use crate::c_host::{sift_host_alloc, sift_host_free};

unsafe extern "C" {
    pub fn sift_crt_pg_explain_text(
        es: *mut PgExplainState,
        label: *const c_char,
        val: *const c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_crt_pg_explain_int(
        es: *mut PgExplainState,
        label: *const c_char,
        unit: *const c_char,
        val: i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_crt_pg_explain_uint(
        es: *mut PgExplainState,
        label: *const c_char,
        unit: *const c_char,
        val: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_explain_open_group(
        es: *mut PgExplainState,
        grp: *const c_char,
        label: *const c_char,
        labeled: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_explain_close_group(
        es: *mut PgExplainState,
        grp: *const c_char,
        label: *const c_char,
        labeled: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

pub use sift_crt_pg_explain_int as explain_int;
pub use sift_crt_pg_explain_text as explain_text;
pub use sift_crt_pg_explain_uint as explain_uint;

#[inline]
pub unsafe fn mcxt_alloc(
    cx: *mut sift_abi::HostMemCtx,
    bytes: usize,
    zero: bool,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `sift_host_alloc` runs under `SIFT_HOST_TRY` and populates `err` on failure.
    let p = unsafe { sift_host_alloc(cx, ptr::null_mut(), bytes, 0, zero, err) };
    if p.is_null() {
        return SiftStatus::ErrOom;
    }
    // SAFETY: `out` is valid writable pointer.
    unsafe { *out = p };
    SiftStatus::Ok
}

#[inline]
pub unsafe fn mcxt_pfree(ptr: *mut c_void) {
    if !ptr.is_null() {
        // SAFETY: `sift_host_free` delegates to `pfree`.
        unsafe { sift_host_free(ptr) };
    }
}

unsafe extern "C" {
    #[link_name = "sift_pg_mcxt_reset_if"]
    pub fn sift_ord_reset(cx: *mut c_void);
    #[link_name = "sift_pg_mcxt_delete_if"]
    pub fn sift_ord_delete(cx: *mut c_void);
    #[link_name = "MemoryContextMemAllocated"]
    pub fn sift_ord_ctx_mem(cx: *mut c_void, recurse: bool) -> u64;
    pub fn sift_ord_work_mem_bytes() -> usize;
    pub fn sift_ord_buffile_tell(f: *mut HostBufFile, fileno: *mut c_int, offset: *mut i64);
    pub fn sift_ord_buffile_create(
        cx: *mut c_void,
        out: *mut *mut HostBufFile,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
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
    // SAFETY: the caller supplies live ExplainState and group strings.
    unsafe { group(es, grp, label, labeled, err) }
}

pub use sift_pg_base::pg::pg_special_vars;
