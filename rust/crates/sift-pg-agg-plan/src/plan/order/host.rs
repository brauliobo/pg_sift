use super::bsort::CSiftBlockSort;
use crate::hooks::{
    mcxt_alloc, mcxt_delete, mcxt_pfree, mcxt_reset, ord_buffile_create, ord_buffile_tell,
    ord_ctx_mem, ord_phase_visit, ord_work_mem_bytes,
};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::handles::{BsTupleCtx, PlanState, SortSupportData};
use sift_abi::{HostBufFile, HostSlot, SiftErrBuf, SiftStatus};
use sift_pg_agg_abi::externs::{
    sift_tgv_bsort_put_slot_extract, sift_tgv_clear_slot, sift_tgv_store_min_tuple,
};
#[inline]
pub unsafe fn sift_apc_bsort_ctx_mem(cx: *mut sift_abi::HostMemCtx) -> u64 {
    unsafe { ord_ctx_mem(cx.cast(), true) }
}
#[inline]
pub unsafe fn sift_apc_bsort_ctx_delete(cx: *mut sift_abi::HostMemCtx) {
    unsafe { mcxt_delete(cx) };
}
#[inline]
pub unsafe fn sift_apc_bsort_alloc(
    cx: *mut sift_abi::HostMemCtx,
    bytes: usize,
    zero: bool,
    out: *mut *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { mcxt_alloc(cx.cast(), bytes, zero, out, err) }
}
#[inline]
pub unsafe fn sift_apc_bsort_pfree(ptr: *mut u8) {
    unsafe { mcxt_pfree(ptr) };
}
pub use sift_pg_base::pg::externs::sift_pg_minimal_slot;
unsafe extern "C" {
    pub fn sift_apc_bsort_tuple_free(tuple_ctx: *mut BsTupleCtx);
    pub fn sift_apc_bsort_par_run(
        nt: c_int,
        worker: unsafe extern "C" fn(c_int, *mut c_void),
        stop: unsafe extern "C" fn(*mut c_void),
        ctx: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_apc_rank_slot_drop(slot: *mut HostSlot);
    pub fn sift_apc_rank_rstat_skip();
}
sift_pg_base::pg_status! {
    pub fn sift_apc_bsort_ctx_new(parent: *mut sift_abi::HostMemCtx, cx_out: *mut *mut sift_abi::HostMemCtx, run_rows_out: *mut u32);
    pub fn sift_apc_rank_apply_cmp(ssup: *mut SortSupportData, da: usize, db: usize, cmp_out: *mut c_int);
    pub fn sift_apc_rank_detoast(cxt: *mut sift_abi::HostMemCtx, d: usize, out: *mut usize);
    pub fn sift_apc_rank_toast_raw_size(d: usize, out: *mut usize);
    pub fn sift_apc_rank_slot_new(desc: *mut sift_abi::PgTupleDesc, out: *mut *mut sift_abi::HostSlot);
    pub fn sift_apc_rank_slot_getattr(slot: *mut HostSlot, tup: *mut u8, att: i16, val_out: *mut usize, null_out: *mut bool);
    pub fn sift_apc_rank_exec_child(child: *mut PlanState, maxatt: i16, tupcxt: *mut sift_abi::HostMemCtx, ts: *mut CSiftBlockSort, nkeys: c_int, atts: *const i16, tup_out: *mut *mut u8, tup_len_out: *mut u32, vals_out: *mut usize, nulls_out: *mut bool, got_row_out: *mut bool);
    pub fn sift_bsort_tuple_init(cx: *mut sift_abi::HostMemCtx, desc: *mut sift_abi::PgTupleDesc, nkeys: c_int, attnos: *const i16, sortops: *const u32, collations: *const u32, nulls_first: *const bool, tuple_ctx_out: *mut *mut BsTupleCtx, key: *mut sift_pg_agg_exec::shared::plan::order_bsort::BsFirstKey);
}
#[derive(Debug)]
pub struct SiftApcBsortPutSlotExtractArgs<'a0> {
    pub tuple_ctx: *mut BsTupleCtx,
    pub cx: *mut sift_abi::HostMemCtx,
    pub slot: *mut HostSlot,
    pub k0_out: *mut u64,
    pub flags_out: *mut u32,
    pub mt_out: *mut *mut u8,
    pub len_out: *mut u32,
    pub err: &'a0 mut SiftErrBuf,
}
#[inline]
pub unsafe fn sift_apc_bsort_put_slot_extract(
    SiftApcBsortPutSlotExtractArgs {
        tuple_ctx,
        cx,
        slot,
        k0_out,
        flags_out,
        mt_out,
        len_out,
        err,
    }: SiftApcBsortPutSlotExtractArgs<'_>,
) -> SiftStatus {
    unsafe {
        sift_tgv_bsort_put_slot_extract(
            tuple_ctx,
            cx.cast(),
            slot,
            k0_out,
            flags_out,
            mt_out,
            len_out,
            err,
        )
    }
}
#[inline]
pub unsafe fn sift_apc_bsort_store_slot(slot: *mut HostSlot, row: *const u8) {
    unsafe { sift_tgv_store_min_tuple(slot, row) };
}
#[inline]
pub unsafe fn sift_apc_bsort_clear_slot(slot: *mut HostSlot) {
    unsafe { sift_tgv_clear_slot(slot) };
}
#[inline]
pub unsafe fn sift_apc_bsort_buffile_tell(
    f: *mut HostBufFile,
    fileno: *mut c_int,
    offset: *mut i64,
) {
    unsafe { ord_buffile_tell(f, fileno, offset) };
}
#[inline]
pub unsafe fn sift_apc_bsort_phase_visit(which: u32) {
    unsafe { ord_phase_visit(which) };
}
#[inline]
pub unsafe fn sift_apc_bsort_buffile_create(
    cx: *mut sift_abi::HostMemCtx,
    out: *mut *mut HostBufFile,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { ord_buffile_create(cx.cast(), out, err) }
}
pub use sift_pg_agg_exec::shared::externs::sift_apc_rank_cxt_new;
#[inline]
pub unsafe fn sift_apc_rank_cxt_alloc(
    cxt: *mut sift_abi::HostMemCtx,
    bytes: usize,
    out: &mut *mut u8,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut raw = ptr::null_mut();
        let st = mcxt_alloc(cxt.cast(), bytes, false, &mut raw, err);
        if st == SiftStatus::Ok {
            *out = raw.cast::<u8>();
        }
        st
    }
}
#[inline]
pub unsafe fn sift_apc_rank_cxt_reset(cxt: *mut sift_abi::HostMemCtx) {
    unsafe { mcxt_reset(cxt) };
}
#[inline]
pub unsafe fn sift_apc_rank_cxt_delete(cxt: *mut sift_abi::HostMemCtx) {
    unsafe { mcxt_delete(cxt) };
}
#[inline]
pub unsafe fn sift_apc_rank_cxt_mem(cxt: *mut sift_abi::HostMemCtx) -> usize {
    unsafe { ord_ctx_mem(cxt.cast(), false) as usize }
}
#[inline]
pub unsafe fn sift_apc_rank_pfree(ptr: *mut u8) {
    unsafe { mcxt_pfree(ptr) };
}
#[inline]
pub unsafe fn sift_apc_rank_store_tuple(slot: *mut HostSlot, tup: *mut u8) {
    unsafe { sift_tgv_store_min_tuple(slot, tup) };
}
#[inline]
pub unsafe fn sift_apc_rank_clear_slot(slot: *mut HostSlot) {
    unsafe { sift_tgv_clear_slot(slot) };
}
#[inline]
pub unsafe fn sift_apc_rank_work_mem_bytes() -> usize {
    unsafe { ord_work_mem_bytes() }
}
