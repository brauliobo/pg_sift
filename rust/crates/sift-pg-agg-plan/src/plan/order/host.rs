//! Thin Rust wrappers routing `bsort*` / `rank*` PG host calls
//! through `crate::tgv_host` (`src/host_pg/agg_exec_pg_tgv.c`).

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{HostBufFile, HostSlot, SiftErrBuf, SiftStatus};

use super::bsort::CSiftBlockSort;
use crate::hooks::{
    mcxt_alloc, mcxt_delete, mcxt_pfree, mcxt_reset, ord_buffile_create, ord_buffile_tell,
    ord_ctx_mem, ord_phase_visit, ord_work_mem_bytes, sift_par_pool_threads, sift_par_pool_usable,
};
use sift_pg_agg_abi::externs::{
    sift_tgv_bsort_put_slot_extract, sift_tgv_bsort_tuple_cmp, sift_tgv_clear_slot,
    sift_tgv_store_min_tuple,
};

#[inline]
pub unsafe fn sift_apc_bsort_ctx_mem(cx: *mut c_void) -> u64 {
    // SAFETY: `cx` is a valid PG MemoryContext.
    unsafe { ord_ctx_mem(cx, true) }
}

#[inline]
pub unsafe fn sift_apc_bsort_ctx_delete(cx: *mut c_void) {
    // SAFETY: `cx` is a valid PG MemoryContext or null.
    unsafe { mcxt_delete(cx) };
}

#[inline]
pub unsafe fn sift_apc_bsort_alloc(
    cx: *mut c_void,
    bytes: usize,
    zero: bool,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to `sift_host_alloc`.
    unsafe { mcxt_alloc(cx.cast(), bytes, zero, out, err) }
}

#[inline]
pub unsafe fn sift_apc_bsort_pfree(ptr: *mut c_void) {
    // SAFETY: delegates to `sift_host_free`.
    unsafe { mcxt_pfree(ptr) };
}

unsafe extern "C" {
    pub fn sift_apc_bsort_ctx_new(
        parent: *mut c_void,
        cx_out: *mut *mut c_void,
        run_rows_out: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_apc_bsort_tuple_free(tuple_ctx: *mut c_void);
    pub fn sift_apc_bsort_par_run(
        nt: c_int,
        worker: unsafe extern "C" fn(c_int, *mut c_void),
        stop: unsafe extern "C" fn(*mut c_void),
        ctx: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_apc_rank_apply_cmp(
        ssup: *mut c_void,
        da: usize,
        db: usize,
        cmp_out: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_apc_rank_detoast(
        cxt: *mut c_void,
        d: usize,
        out: *mut usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_apc_rank_toast_raw_size(
        d: usize,
        out: *mut usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_apc_rank_slot_new(
        desc: *mut c_void,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_apc_rank_slot_drop(slot: *mut HostSlot);
    pub fn sift_apc_rank_slot_getattr(
        slot: *mut HostSlot,
        tup: *mut u8,
        att: i16,
        val_out: *mut usize,
        null_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_apc_rank_exec_child(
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
    ) -> SiftStatus;
    pub fn sift_apc_rank_rstat_skip();
    pub fn sift_bsort_tuple_init(
        cx: *mut c_void,
        desc: *mut c_void,
        nkeys: c_int,
        attnos: *const i16,
        sortops: *const u32,
        collations: *const u32,
        nulls_first: *const bool,
        tuple_ctx_out: *mut *mut c_void,
        key: *mut sift_pg_agg_exec::shared::plan::order_bsort::BsFirstKey,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

#[inline]
pub unsafe fn sift_apc_bsort_tuple_cmp(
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
pub unsafe fn sift_apc_bsort_put_slot_extract(
    tuple_ctx: *mut c_void,
    cx: *mut c_void,
    slot: *mut HostSlot,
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
pub unsafe fn sift_apc_bsort_store_slot(slot: *mut HostSlot, row: *const u8) {
    // SAFETY: delegates to `sift_tgv_store_min_tuple`.
    unsafe { sift_tgv_store_min_tuple(slot, row) };
}

#[inline]
pub unsafe fn sift_apc_bsort_clear_slot(slot: *mut HostSlot) {
    // SAFETY: delegates to `sift_tgv_clear_slot`.
    unsafe { sift_tgv_clear_slot(slot) };
}

#[inline]
pub unsafe fn sift_apc_bsort_par_usable() -> bool {
    sift_par_pool_usable()
}

#[inline]
pub unsafe fn sift_apc_bsort_par_threads() -> c_int {
    sift_par_pool_threads()
}

#[inline]
pub unsafe fn sift_apc_bsort_buffile_tell(
    f: *mut HostBufFile,
    fileno: *mut c_int,
    offset: *mut i64,
) {
    // SAFETY: delegates to `ord_buffile_tell`.
    unsafe { ord_buffile_tell(f, fileno, offset) };
}

#[inline]
pub unsafe fn sift_apc_bsort_phase_visit(which: u32) {
    // SAFETY: delegates to `ord_phase_visit`.
    unsafe { ord_phase_visit(which) };
}

#[inline]
pub unsafe fn sift_apc_bsort_buffile_create(
    cx: *mut c_void,
    out: *mut *mut HostBufFile,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to `ord_buffile_create`.
    unsafe { ord_buffile_create(cx, out, err) }
}

pub use sift_pg_agg_exec::shared::externs::sift_apc_rank_cxt_new;

#[inline]
pub unsafe fn sift_apc_rank_cxt_alloc(
    cxt: *mut c_void,
    bytes: usize,
    out: *mut *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut raw = ptr::null_mut();
    // SAFETY: delegates to `sift_host_alloc`.
    let st = unsafe { mcxt_alloc(cxt.cast(), bytes, false, &mut raw, err) };
    if st == SiftStatus::Ok {
        // SAFETY: `out` is writable.
        unsafe { *out = raw.cast::<u8>() };
    }
    st
}

#[inline]
pub unsafe fn sift_apc_rank_cxt_reset(cxt: *mut c_void) {
    // SAFETY: delegates to `sift_r3_mcxt_reset`.
    unsafe { mcxt_reset(cxt) };
}

#[inline]
pub unsafe fn sift_apc_rank_cxt_delete(cxt: *mut c_void) {
    // SAFETY: delegates to `sift_r3_mcxt_delete`.
    unsafe { mcxt_delete(cxt) };
}

#[inline]
pub unsafe fn sift_apc_rank_cxt_mem(cxt: *mut c_void) -> usize {
    // SAFETY: `cxt` is a valid PG MemoryContext.
    unsafe { ord_ctx_mem(cxt, false) as usize }
}

#[inline]
pub unsafe fn sift_apc_rank_pfree(ptr: *mut c_void) {
    // SAFETY: delegates to `sift_host_free`.
    unsafe { mcxt_pfree(ptr) };
}

#[inline]
pub unsafe fn sift_apc_rank_store_tuple(slot: *mut HostSlot, tup: *mut u8) {
    // SAFETY: delegates to `sift_tgv_store_min_tuple`.
    unsafe { sift_tgv_store_min_tuple(slot, tup) };
}

#[inline]
pub unsafe fn sift_apc_rank_clear_slot(slot: *mut HostSlot) {
    // SAFETY: delegates to `sift_tgv_clear_slot`.
    unsafe { sift_tgv_clear_slot(slot) };
}

#[inline]
pub unsafe fn sift_apc_rank_work_mem_bytes() -> usize {
    // SAFETY: queries PG `work_mem`.
    unsafe { ord_work_mem_bytes() }
}
