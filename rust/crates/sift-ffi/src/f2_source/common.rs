//! Shared F2 source/scan/preagg C-ABI helpers, constants, and extern declarations.

use core::ffi::{c_char, c_int, c_void};

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

unsafe extern "C" {
    pub(crate) fn sift_host_pg_mcxt_delete(cx: *mut HostMemCtx, err: *mut SiftErrBuf)
    -> SiftStatus;
    pub(crate) fn sift_host_pg_mcxt_reset(cx: *mut HostMemCtx, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn RecoveryInProgress() -> bool;
    pub(crate) fn TransactionIdDidCommit(xid: u32) -> bool;
    pub(crate) fn bms_is_member(x: c_int, a: *const c_void) -> bool;
    pub(crate) fn bms_is_subset(a: *const c_void, b: *const c_void) -> bool;
    pub(crate) fn bms_next_member(b: *const c_void, prev: c_int) -> c_int;
    pub(crate) fn get_rel_relam(relid: u32) -> u32;
    pub(crate) fn get_rel_relkind(relid: u32) -> c_char;
    pub(crate) fn pfree(ptr: *mut c_void);
    pub(crate) fn sift_col_index_stale(relid: u32) -> bool;
    pub(crate) fn sift_f2_agg_strip_relabel_node(e: *const c_void) -> *const c_void;
    pub(crate) fn sift_f2agg_mcxt_create(
        parent: *mut HostMemCtx,
        name: *const c_char,
        err: *mut SiftErrBuf,
    ) -> *mut HostMemCtx;
    pub(crate) fn sift_f2e_pg_pdel_idx_has(px: *const c_void, tid: u64) -> bool;
    pub(crate) fn two_preagg_batch_flush(arg: *mut c_void);
    pub(crate) fn two_preagg_close_stored(ctx: *mut c_void);
    pub(crate) fn two_preagg_open_stored(ctx: *mut c_void);
    pub(crate) fn two_preagg_try_granule(
        arg: *mut c_void,
        o: *const crate::f2e_f2agg_ffi::preagg_elem_month::CSiftF2GranOffer,
    ) -> bool;
}

/// Reads the captured [`SiftStatus`] from `err` (`SiftStatus::Ok` when null).
#[inline]
pub(crate) fn err_status(err: *const SiftErrBuf) -> SiftStatus {
    if err.is_null() {
        return SiftStatus::Ok;
    }
    // SAFETY: caller passes null or a valid readable `SiftErrBuf` header.
    SiftStatus::from_u32(unsafe { (*err).status })
}

/// Returns `true` when `err` already holds a non-`Ok` status.
#[inline]
pub(crate) fn err_failed(err: *const SiftErrBuf) -> bool {
    !err_status(err).is_ok()
}

/// Writes `val` to `out` when `err` succeeded and `out` is non-null, returning `err_status(err)`.
///
/// # Safety
/// `out` must be null or valid and writable; `err` must be null or a valid readable `SiftErrBuf`.
#[inline]
pub(crate) unsafe fn finish_out<T>(out: *mut T, err: *const SiftErrBuf, val: T) -> SiftStatus {
    let st = err_status(err);
    if st.is_ok() && !out.is_null() {
        // SAFETY: caller guarantees `out` is valid and writable.
        unsafe { *out = val };
    }
    st
}

/// C-ABI mirror of `SiftProjVisIn` shared across F2 projection modules.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct CSiftProjVisIn {
    pub(crate) inserts_settled: bool,
    pub(crate) has_dv: bool,
    pub(crate) dv_settled: bool,
    pub(crate) heap_host: bool,
    pub(crate) sort_kind: bool,
    pub(crate) has_envelope: bool,
    pub(crate) dirty_vm: bool,
}

pub(crate) use crate::agg_core::plan::pb::refuse::sift_agg_arms_noted;
pub(crate) use crate::agg_core::plan::qual_exports::sift_agg_json_text_unambiguous;
pub(crate) use crate::f2d_storage_ffi::stor_pg::proj_pg::sift_derived_proj_orderable;
pub(crate) use crate::r3_apv_ffi::s1_exports::sift_agg_pgexpr_exec;

#[inline]
pub(crate) unsafe fn sift_agg_key_generic(spec: *const c_void, col: *const c_void) -> bool {
    unsafe { crate::r3_apv_ffi::core_a::datum::sift_agg_key_generic(spec.cast(), col.cast()) }
}

#[inline]
pub(crate) unsafe fn sift_agg_par_end(par: *mut c_void) {
    unsafe { crate::agg_pwt_ffi::par_threads_run::sift_agg_par_end(par.cast()) }
}

#[inline]
#[allow(non_snake_case)]
pub(crate) unsafe fn MemoryContextReset(cx: *mut HostMemCtx) {
    unsafe { crate::pg::externs::MemoryContextReset(cx.cast()) }
}

#[inline]
pub(crate) unsafe fn sift_f2pg_two_sort_stored(ctx: *mut c_void, err: *mut SiftErrBuf) {
    unsafe { crate::f2e_f2agg_ffi::leaf_f2e::g3_two_a::sift_f2pg_two_sort_stored(ctx.cast(), err) }
}
