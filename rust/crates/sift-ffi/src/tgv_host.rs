//! Shared PG C-API leaf bridge for `src/host_pg/agg_exec_pg_tgv.c`:
//! `order` (BlockSort + RankSort), `vexpr` + `vexpr_ext` + `group/order`,
//! `gpu` + `fuse`, and `two-level` planner/executor.
//!
//! All PostgreSQL throwing calls in `agg_exec_pg_tgv.c` are wrapped in `SIFT_HOST_TRY`
//! so zero `siglongjmp` ever unwinds across a Rust stack frame.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
#[cfg(feature = "host-pg")]
pub use sift_pg_agg_exec::shared::externs::{
    sift_tgv_gpu_built, sift_tgv_gpu_op, sift_tgv_order_op, sift_tgv_two_op,
    sift_tgv_two_state_tail, sift_tgv_vx_op,
};
pub use sift_pg_agg_exec::shared::pg_host::CTgvIo;

use sift_abi::{HostBufFile, HostMemCtx, SiftErrBuf, SiftStatus};

use crate::c_host::{sift_host_alloc, sift_host_free};

unsafe extern "C" {
    pub(crate) fn sift_tgv_explain_op(
        op: u32,
        es: *mut c_void,
        label: *const c_char,
        unit: *const c_char,
        text: *const c_char,
        ival: i64,
        uval: u64,
        bval: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
#[allow(unused_imports)]
pub(crate) use crate::pg::externs::sift_host_pg_mcxt_create_small;

/// Rust equivalent of `SIFT_RS_CALL(rel, expr)`: delegates to `r3_f2_pc_ffi::pg_rs_call`
/// (with fallback for non-`host-pg` builds) so there is zero code duplication.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn tgv_pg_rs_call<F: FnOnce(*mut SiftErrBuf) -> SiftStatus>(
    rel: *mut c_void,
    f: F,
) {
    // SAFETY: forwards to canonical `pg_rs_call`.
    unsafe { crate::r3_f2_pc_ffi::pg_rs_call(rel, f) };
}

#[cfg(not(feature = "host-pg"))]
#[inline]
pub(crate) unsafe fn tgv_pg_rs_call<F: FnOnce(*mut SiftErrBuf) -> SiftStatus>(
    _rel: *mut c_void,
    f: F,
) {
    let mut eb = SiftErrBuf::zeroed();
    let _ = f(&mut eb);
}

// ---- Order / BlockSort / RankSort opcodes ----

pub(crate) const ORD_CTX_MEM: u32 = 2;
pub(crate) const ORD_BUFFILE_TELL: u32 = 4;
pub(crate) const ORD_BUFFILE_CREATE: u32 = 5;
pub(crate) const ORD_PHASE_VISIT: u32 = 6;
pub(crate) const ORD_WORK_MEM_BYTES: u32 = 17;

// ---- Explain opcodes ----

pub(crate) const EXP_TEXT: u32 = 1;
pub(crate) const EXP_INT: u32 = 2;
pub(crate) const EXP_UINT: u32 = 3;
pub(crate) const EXP_OPEN_GROUP: u32 = 4;
pub(crate) const EXP_CLOSE_GROUP: u32 = 5;

#[inline]
pub(crate) unsafe fn mcxt_alloc(
    cx: *mut c_void,
    bytes: usize,
    zero: bool,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `sift_host_alloc` runs under `SIFT_HOST_TRY` and populates `err` on failure.
    let p = unsafe {
        sift_host_alloc(
            cx.cast::<HostMemCtx>(),
            ptr::null_mut(),
            bytes,
            0,
            zero,
            err,
        )
    };
    if p.is_null() {
        return SiftStatus::ErrOom;
    }
    // SAFETY: `out` is valid writable pointer.
    unsafe { *out = p };
    SiftStatus::Ok
}

#[inline]
pub(crate) unsafe fn mcxt_pfree(ptr: *mut c_void) {
    if !ptr.is_null() {
        // SAFETY: `sift_host_free` delegates to `pfree`.
        unsafe { sift_host_free(ptr) };
    }
}

#[inline]
pub(crate) unsafe fn mcxt_reset(cx: *mut c_void) {
    if !cx.is_null() {
        let mut io = CTgvIo::default();
        io.p[0] = cx;
        let _ = unsafe { sift_tgv_order_op(25, &mut io, ptr::null_mut()) };
    }
}

#[inline]
pub(crate) unsafe fn mcxt_delete(cx: *mut c_void) {
    if !cx.is_null() {
        let mut io = CTgvIo::default();
        io.p[0] = cx;
        let _ = unsafe { sift_tgv_order_op(26, &mut io, ptr::null_mut()) };
    }
}

#[inline]
pub(crate) unsafe fn ord_ctx_mem(cx: *mut c_void, recurse: bool) -> u64 {
    let mut io = CTgvIo::default();
    io.p[0] = cx;
    io.b[0] = recurse;
    // SAFETY: `ORD_CTX_MEM` does not throw and writes allocated bytes into `io.u[0]`.
    let _ = unsafe { sift_tgv_order_op(ORD_CTX_MEM, &mut io, ptr::null_mut()) };
    io.u[0]
}

#[inline]
pub(crate) unsafe fn ord_work_mem_bytes() -> usize {
    let mut io = CTgvIo::default();
    // SAFETY: `ORD_WORK_MEM_BYTES` reads PG `work_mem`.
    let _ = unsafe { sift_tgv_order_op(ORD_WORK_MEM_BYTES, &mut io, ptr::null_mut()) };
    io.u[0] as usize
}

#[inline]
pub(crate) unsafe fn ord_buffile_tell(f: *mut HostBufFile, fileno: *mut c_int, offset: *mut i64) {
    let mut io = CTgvIo::default();
    io.p[0] = f.cast::<c_void>();
    // SAFETY: `ORD_BUFFILE_TELL` calls `BufFileTell`.
    let _ = unsafe { sift_tgv_order_op(ORD_BUFFILE_TELL, &mut io, ptr::null_mut()) };
    // SAFETY: output pointers are writable.
    unsafe {
        *fileno = io.i[0] as c_int;
        *offset = io.i[1];
    }
}

#[inline]
pub(crate) unsafe fn ord_buffile_create(
    cx: *mut c_void,
    out: *mut *mut HostBufFile,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut io = CTgvIo::default();
    io.p[0] = cx;
    // SAFETY: `ORD_BUFFILE_CREATE` runs under `SIFT_HOST_TRY`.
    let st = unsafe { sift_tgv_order_op(ORD_BUFFILE_CREATE, &mut io, err) };
    if st == SiftStatus::Ok {
        // SAFETY: `out` is writable.
        unsafe { *out = io.p[1].cast::<HostBufFile>() };
    }
    st
}

#[inline]
pub(crate) unsafe fn ord_phase_visit(which: u32) {
    let mut io = CTgvIo::default();
    io.u[0] = u64::from(which);
    // SAFETY: `ORD_PHASE_VISIT` invokes `sift_phase_visit`.
    let _ = unsafe { sift_tgv_order_op(ORD_PHASE_VISIT, &mut io, ptr::null_mut()) };
}

#[inline]
pub(crate) unsafe fn explain_text(
    es: *mut c_void,
    label: *const c_char,
    val: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: wrapped in `SIFT_HOST_TRY` in `agg_exec_pg_tgv.c`.
    unsafe { sift_tgv_explain_op(EXP_TEXT, es, label, ptr::null(), val, 0, 0, false, err) }
}

#[inline]
pub(crate) unsafe fn explain_int(
    es: *mut c_void,
    label: *const c_char,
    unit: *const c_char,
    val: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: wrapped in `SIFT_HOST_TRY` in `agg_exec_pg_tgv.c`.
    unsafe { sift_tgv_explain_op(EXP_INT, es, label, unit, ptr::null(), val, 0, false, err) }
}

#[inline]
pub(crate) unsafe fn explain_uint(
    es: *mut c_void,
    label: *const c_char,
    unit: *const c_char,
    val: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: wrapped in `SIFT_HOST_TRY` in `agg_exec_pg_tgv.c`.
    unsafe { sift_tgv_explain_op(EXP_UINT, es, label, unit, ptr::null(), 0, val, false, err) }
}

#[inline]
pub(crate) unsafe fn explain_group(
    open: bool,
    es: *mut c_void,
    grp: *const c_char,
    label: *const c_char,
    labeled: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let op = if open {
        EXP_OPEN_GROUP
    } else {
        EXP_CLOSE_GROUP
    };
    // SAFETY: wrapped in `SIFT_HOST_TRY` in `agg_exec_pg_tgv.c`.
    unsafe { sift_tgv_explain_op(op, es, grp, label, ptr::null(), 0, 0, labeled, err) }
}
