//! Thin Rust wrappers routing `r3_apc_ffi::{bsort*,rank*}` PG host calls
//! through `crate::tgv_host` (`src/host_pg/agg_exec_pg_tgv.c`).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{HostBufFile, SiftErrBuf, SiftStatus};

use super::bsort::CSiftBlockSort;
use crate::tgv_host::{
    CTgvIo, ORD_BSORT_CTX_NEW, ORD_BSORT_TUPLE_FREE, ORD_BSORT_TUPLE_INIT, ORD_PAR_RUN,
    ORD_RANK_APPLY_CMP, ORD_RANK_CXT_NEW, ORD_RANK_DETOAST, ORD_RANK_EXEC_CHILD,
    ORD_RANK_RSTAT_SKIP, ORD_RANK_SLOT_GETATTR, ORD_RANK_TOAST_RAW_SIZE, ORD_SLOT_DROP,
    ORD_SLOT_NEW, mcxt_alloc, mcxt_delete, mcxt_pfree, mcxt_reset, ord_buffile_create,
    ord_buffile_tell, ord_ctx_mem, ord_phase_visit, ord_work_mem_bytes, sift_par_pool_threads,
    sift_par_pool_usable, sift_tgv_bsort_put_slot_extract, sift_tgv_bsort_tuple_cmp,
    sift_tgv_clear_slot, sift_tgv_order_op, sift_tgv_store_min_tuple,
};

pub(super) unsafe fn sift_apc_bsort_ctx_new(
    parent: *mut c_void,
    cx_out: *mut *mut c_void,
    run_rows_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut io = CTgvIo::default();
    io.p[0] = parent;
    // SAFETY: `ORD_BSORT_CTX_NEW` is wrapped in `SIFT_HOST_TRY`.
    let st = unsafe { sift_tgv_order_op(ORD_BSORT_CTX_NEW, &mut io, err) };
    if st == SiftStatus::Ok {
        // SAFETY: output pointers are valid writable pointers.
        unsafe {
            *cx_out = io.p[1];
            *run_rows_out = io.u[0] as u32;
        }
    }
    st
}

#[inline]
pub(super) unsafe fn sift_apc_bsort_ctx_mem(cx: *mut c_void) -> u64 {
    // SAFETY: `cx` is a valid PG MemoryContext.
    unsafe { ord_ctx_mem(cx, true) }
}

#[inline]
pub(super) unsafe fn sift_apc_bsort_ctx_delete(cx: *mut c_void) {
    // SAFETY: `cx` is a valid PG MemoryContext or null.
    unsafe { mcxt_delete(cx) };
}

#[inline]
pub(super) unsafe fn sift_apc_bsort_alloc(
    cx: *mut c_void,
    bytes: usize,
    zero: bool,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to `sift_host_alloc`.
    unsafe { mcxt_alloc(cx, bytes, zero, out, err) }
}

#[inline]
pub(super) unsafe fn sift_apc_bsort_pfree(ptr: *mut c_void) {
    // SAFETY: delegates to `sift_host_free`.
    unsafe { mcxt_pfree(ptr) };
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn sift_apc_bsort_tuple_init(
    cx: *mut c_void,
    desc: *mut c_void,
    nkeys: c_int,
    attnos: *const i16,
    sortops: *const u32,
    collations: *const u32,
    nulls_first: *const bool,
    tuple_ctx_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut io = CTgvIo::default();
    io.p[0] = cx;
    io.p[1] = desc;
    io.p[2] = attnos.cast_mut().cast();
    io.p[3] = sortops.cast_mut().cast();
    io.p[4] = collations.cast_mut().cast();
    io.p[5] = nulls_first.cast_mut().cast();
    io.i[0] = i64::from(nkeys);
    // SAFETY: `ORD_BSORT_TUPLE_INIT` is wrapped in `SIFT_HOST_TRY`.
    let st = unsafe { sift_tgv_order_op(ORD_BSORT_TUPLE_INIT, &mut io, err) };
    if st == SiftStatus::Ok {
        // SAFETY: `tuple_ctx_out` is writable.
        unsafe { *tuple_ctx_out = io.p[0] };
    }
    st
}

pub(super) unsafe fn sift_apc_bsort_tuple_free(tuple_ctx: *mut c_void) {
    let mut io = CTgvIo::default();
    io.p[0] = tuple_ctx;
    // SAFETY: `ORD_BSORT_TUPLE_FREE` drops comparator slots and tuple desc.
    let _ = unsafe { sift_tgv_order_op(ORD_BSORT_TUPLE_FREE, &mut io, ptr::null_mut()) };
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn sift_apc_bsort_tuple_cmp(
    tuple_ctx: *mut c_void,
    a: *const u8,
    ak0: u64,
    anull: bool,
    b: *const u8,
    bk0: u64,
    bnull: bool,
    cmp_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to hot-path `sift_tgv_bsort_tuple_cmp`.
    unsafe { sift_tgv_bsort_tuple_cmp(tuple_ctx, a, ak0, anull, b, bk0, bnull, cmp_out, err) }
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn sift_apc_bsort_put_slot_extract(
    tuple_ctx: *mut c_void,
    cx: *mut c_void,
    slot: *mut c_void,
    k0_out: *mut u64,
    flags_out: *mut u32,
    mt_out: *mut *mut u8,
    len_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to hot-path `sift_tgv_bsort_put_slot_extract`.
    unsafe {
        sift_tgv_bsort_put_slot_extract(
            tuple_ctx, cx, slot, k0_out, flags_out, mt_out, len_out, err,
        )
    }
}

#[inline]
pub(super) unsafe fn sift_apc_bsort_store_slot(slot: *mut c_void, row: *const u8) {
    // SAFETY: delegates to `sift_tgv_store_min_tuple`.
    unsafe { sift_tgv_store_min_tuple(slot, row) };
}

#[inline]
pub(super) unsafe fn sift_apc_bsort_clear_slot(slot: *mut c_void) {
    // SAFETY: delegates to `sift_tgv_clear_slot`.
    unsafe { sift_tgv_clear_slot(slot) };
}

#[inline]
pub(super) unsafe fn sift_apc_bsort_par_usable() -> bool {
    sift_par_pool_usable()
}

#[inline]
pub(super) unsafe fn sift_apc_bsort_par_threads() -> c_int {
    sift_par_pool_threads()
}

pub(super) unsafe fn sift_apc_bsort_par_run(
    nt: c_int,
    worker: unsafe extern "C" fn(c_int, *mut c_void),
    stop: unsafe extern "C" fn(*mut c_void),
    ctx: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut io = CTgvIo::default();
    io.p[0] = worker as *mut c_void;
    io.p[1] = stop as *mut c_void;
    io.p[2] = ctx;
    io.i[0] = i64::from(nt);
    // SAFETY: `ORD_PAR_RUN` wraps `sift_par_pool_start`/`wait` in `SIFT_HOST_TRY`.
    unsafe { sift_tgv_order_op(ORD_PAR_RUN, &mut io, err) }
}

#[inline]
pub(super) unsafe fn sift_apc_bsort_buffile_tell(
    f: *mut HostBufFile,
    fileno: *mut c_int,
    offset: *mut i64,
) {
    // SAFETY: delegates to `ord_buffile_tell`.
    unsafe { ord_buffile_tell(f, fileno, offset) };
}

#[inline]
pub(super) unsafe fn sift_apc_bsort_phase_visit(which: u32) {
    // SAFETY: delegates to `ord_phase_visit`.
    unsafe { ord_phase_visit(which) };
}

#[inline]
pub(super) unsafe fn sift_apc_bsort_buffile_create(
    cx: *mut c_void,
    out: *mut *mut HostBufFile,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to `ord_buffile_create`.
    unsafe { ord_buffile_create(cx, out, err) }
}

pub(super) unsafe fn sift_apc_rank_cxt_new(
    parent: *mut c_void,
    name: *const c_char,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut io = CTgvIo::default();
    io.p[0] = parent;
    io.p[1] = name.cast_mut().cast();
    // SAFETY: `ORD_RANK_CXT_NEW` is wrapped in `SIFT_HOST_TRY`.
    let st = unsafe { sift_tgv_order_op(ORD_RANK_CXT_NEW, &mut io, err) };
    if st == SiftStatus::Ok {
        // SAFETY: `out` is writable.
        unsafe { *out = io.p[1] };
    }
    st
}

#[inline]
pub(super) unsafe fn sift_apc_rank_cxt_alloc(
    cxt: *mut c_void,
    bytes: usize,
    out: *mut *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut raw: *mut c_void = ptr::null_mut();
    // SAFETY: delegates to `sift_host_alloc`.
    let st = unsafe { mcxt_alloc(cxt, bytes, false, &mut raw, err) };
    if st == SiftStatus::Ok {
        // SAFETY: `out` is writable.
        unsafe { *out = raw.cast::<u8>() };
    }
    st
}

#[inline]
pub(super) unsafe fn sift_apc_rank_cxt_reset(cxt: *mut c_void) {
    // SAFETY: delegates to `sift_r3_mcxt_reset`.
    unsafe { mcxt_reset(cxt) };
}

#[inline]
pub(super) unsafe fn sift_apc_rank_cxt_delete(cxt: *mut c_void) {
    // SAFETY: delegates to `sift_r3_mcxt_delete`.
    unsafe { mcxt_delete(cxt) };
}

#[inline]
pub(super) unsafe fn sift_apc_rank_cxt_mem(cxt: *mut c_void) -> usize {
    // SAFETY: `cxt` is a valid PG MemoryContext.
    unsafe { ord_ctx_mem(cxt, false) as usize }
}

#[inline]
pub(super) unsafe fn sift_apc_rank_pfree(ptr: *mut c_void) {
    // SAFETY: delegates to `sift_host_free`.
    unsafe { mcxt_pfree(ptr) };
}

pub(super) unsafe fn sift_apc_rank_apply_cmp(
    ssup: *mut c_void,
    da: usize,
    db: usize,
    cmp_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut io = CTgvIo::default();
    io.p[0] = ssup;
    io.u[0] = da as u64;
    io.u[1] = db as u64;
    // SAFETY: `ORD_RANK_APPLY_CMP` is wrapped in `SIFT_HOST_TRY`.
    let st = unsafe { sift_tgv_order_op(ORD_RANK_APPLY_CMP, &mut io, err) };
    if st == SiftStatus::Ok {
        // SAFETY: `cmp_out` is writable.
        unsafe { *cmp_out = io.i[0] as c_int };
    }
    st
}

pub(super) unsafe fn sift_apc_rank_detoast(
    cxt: *mut c_void,
    d: usize,
    out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut io = CTgvIo::default();
    io.p[0] = cxt;
    io.u[0] = d as u64;
    // SAFETY: `ORD_RANK_DETOAST` is wrapped in `SIFT_HOST_TRY`.
    let st = unsafe { sift_tgv_order_op(ORD_RANK_DETOAST, &mut io, err) };
    if st == SiftStatus::Ok {
        // SAFETY: `out` is writable.
        unsafe { *out = io.u[1] as usize };
    }
    st
}

pub(super) unsafe fn sift_apc_rank_toast_raw_size(
    d: usize,
    out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut io = CTgvIo::default();
    io.u[0] = d as u64;
    // SAFETY: `ORD_RANK_TOAST_RAW_SIZE` is wrapped in `SIFT_HOST_TRY`.
    let st = unsafe { sift_tgv_order_op(ORD_RANK_TOAST_RAW_SIZE, &mut io, err) };
    if st == SiftStatus::Ok {
        // SAFETY: `out` is writable.
        unsafe { *out = io.u[1] as usize };
    }
    st
}

pub(super) unsafe fn sift_apc_rank_slot_new(
    desc: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut io = CTgvIo::default();
    io.p[0] = desc;
    io.b[0] = false;
    // SAFETY: `ORD_SLOT_NEW` is wrapped in `SIFT_HOST_TRY`.
    let st = unsafe { sift_tgv_order_op(ORD_SLOT_NEW, &mut io, err) };
    if st == SiftStatus::Ok {
        // SAFETY: `out` is writable.
        unsafe { *out = io.p[1] };
    }
    st
}

pub(super) unsafe fn sift_apc_rank_slot_drop(slot: *mut c_void) {
    let mut io = CTgvIo::default();
    io.p[0] = slot;
    // SAFETY: `ORD_SLOT_DROP` drops a single tuple table slot.
    let _ = unsafe { sift_tgv_order_op(ORD_SLOT_DROP, &mut io, ptr::null_mut()) };
}

pub(super) unsafe fn sift_apc_rank_slot_getattr(
    slot: *mut c_void,
    tup: *mut u8,
    att: i16,
    val_out: *mut usize,
    null_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut io = CTgvIo::default();
    io.p[0] = slot;
    io.p[1] = tup.cast();
    io.i[0] = i64::from(att);
    // SAFETY: `ORD_RANK_SLOT_GETATTR` is wrapped in `SIFT_HOST_TRY`.
    let st = unsafe { sift_tgv_order_op(ORD_RANK_SLOT_GETATTR, &mut io, err) };
    if st == SiftStatus::Ok {
        // SAFETY: output pointers are writable.
        unsafe {
            *val_out = io.u[0] as usize;
            *null_out = io.b[0];
        }
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn sift_apc_rank_exec_child(
    child: *mut c_void,
    maxatt: i16,
    tupcxt: *mut c_void,
    ts: *mut CSiftBlockSort,
    nkeys: c_int,
    atts: *const i16,
    tup_out: *mut *mut u8,
    tup_len_out: *mut u32,
    vals_out: *mut usize,
    nulls_out: *mut bool,
    got_row_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut io = CTgvIo::default();
    io.p[0] = child;
    io.p[1] = tupcxt;
    io.p[2] = ts.cast();
    io.p[4] = atts.cast_mut().cast();
    io.p[5] = vals_out.cast();
    io.i[0] = i64::from(maxatt);
    io.i[1] = i64::from(nkeys);
    io.u[1] = nulls_out as usize as u64;
    // SAFETY: `ORD_RANK_EXEC_CHILD` is wrapped in `SIFT_HOST_TRY`.
    let st = unsafe { sift_tgv_order_op(ORD_RANK_EXEC_CHILD, &mut io, err) };
    if st == SiftStatus::Ok {
        // SAFETY: output pointers are writable.
        unsafe {
            *got_row_out = io.b[0];
            if io.b[0] && ts.is_null() {
                *tup_out = io.p[3].cast();
                *tup_len_out = io.u[0] as u32;
            }
        }
    }
    st
}

#[inline]
pub(super) unsafe fn sift_apc_rank_store_tuple(slot: *mut c_void, tup: *mut u8) {
    // SAFETY: delegates to `sift_tgv_store_min_tuple`.
    unsafe { sift_tgv_store_min_tuple(slot, tup) };
}

#[inline]
pub(super) unsafe fn sift_apc_rank_clear_slot(slot: *mut c_void) {
    // SAFETY: delegates to `sift_tgv_clear_slot`.
    unsafe { sift_tgv_clear_slot(slot) };
}

#[inline]
pub(super) unsafe fn sift_apc_rank_work_mem_bytes() -> usize {
    // SAFETY: queries PG `work_mem`.
    unsafe { ord_work_mem_bytes() }
}

#[inline]
pub(super) unsafe fn sift_apc_rank_rstat_skip() {
    let mut io = CTgvIo::default();
    // SAFETY: increments preagg rank-sort-skip rstat.
    let _ = unsafe { sift_tgv_order_op(ORD_RANK_RSTAT_SKIP, &mut io, ptr::null_mut()) };
}
