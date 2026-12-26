//! Shared C-ABI helpers, allocators, constants, and extern declarations for `f2::agg`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::c_host::{sift_host_alloc, sift_host_free, sift_host_realloc};

pub(crate) use crate::guard::{
    opt_slice as slice_from_raw_opt, opt_slice_mut as slice_from_raw_mut_opt,
};
pub use sift_abi::pg::PG_MAX_ALLOC_SIZE;
pub(crate) use sift_f2_agg::pred_ext::fnv1a_64;

/// Allocates `bytes` (at least 1 byte) in host memory context `cx` (or `CurrentMemoryContext`
/// when null) without ever `longjmp`ing across Rust frames.
///
/// # Safety
/// `cx` must be null or a valid host `MemoryContext`.
#[inline]
pub(crate) unsafe fn host_alloc_in(
    cx: *mut HostMemCtx,
    bytes: usize,
    align: usize,
    zero: bool,
) -> *mut c_void {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_host_alloc` wraps host memory allocation in `SIFT_HOST_TRY` / `SQ_TRY`.
    unsafe { sift_host_alloc(cx, ptr::null_mut(), bytes.max(1), align, zero, &mut eb) }
}

/// Reallocates `ptr` to `new_bytes` (at least 1 byte) without `longjmp`ing across Rust frames.
///
/// # Safety
/// `ptr` must be a live pointer previously returned by the host allocator.
#[inline]
pub(crate) unsafe fn host_realloc_ptr(ptr_arg: *mut c_void, new_bytes: usize) -> *mut c_void {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_host_realloc` wraps `repalloc` in `SIFT_HOST_TRY`.
    unsafe { sift_host_realloc(ptr_arg, ptr::null_mut(), new_bytes.max(1), &mut eb) }
}

/// Frees a host-allocated pointer (no-op when null).
///
/// # Safety
/// `p` must be null or a live pointer allocated by the host allocator.
#[inline]
pub(crate) unsafe fn host_free_ptr(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: caller guarantees `p` was allocated by the host allocator.
        unsafe { sift_host_free(p) };
    }
}

/// SplitMix64 / Murmur3 fmix64 finalizer (`sift_fmix64` in `src/core/hash.h`).
#[inline]
pub(crate) const fn fmix64(mut k: u64) -> u64 {
    k ^= k >> 33;
    k = k.wrapping_mul(0xff51_afd7_ed55_8ccd);
    k ^= k >> 33;
    k = k.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    k ^ (k >> 33)
}

/// PostgreSQL total float8 order: NaN is greatest and equal to itself.
#[inline]
pub(crate) fn pg_f8_cmp(a: f64, b: f64) -> i32 {
    if a.is_nan() {
        return if b.is_nan() { 0 } else { 1 };
    }
    if b.is_nan() {
        return -1;
    }
    if a < b {
        -1
    } else if a > b {
        1
    } else {
        0
    }
}

/// Allocates a typed array of `n` elements in `cx` via `host_alloc_in`.
///
/// # Safety
/// Caller must pass a valid host memory context (or null for `CurrentMemoryContext`).
#[inline]
pub(crate) unsafe fn host_alloc_typed<T>(
    cx: *mut HostMemCtx,
    n: usize,
    align: usize,
    zero: bool,
) -> *mut T {
    // SAFETY: delegates to `host_alloc_in`.
    unsafe { host_alloc_in(cx, n * core::mem::size_of::<T>(), align, zero) }.cast::<T>()
}

/// Constructs a `CSiftVec` with zeroed optional fields.
#[inline]
pub(crate) const fn make_sift_vec(
    data: *mut c_void,
    valid: *mut u64,
    len: u16,
    all_valid: bool,
    dense: bool,
    r#type: u32,
    dict: *const c_void,
) -> crate::agg_exec_f2_ffi::CSiftVec {
    crate::agg_exec_f2_ffi::CSiftVec {
        data,
        valid,
        sel: ptr::null_mut(),
        len,
        all_valid,
        dense,
        r#type,
        scale: 0,
        nan: ptr::null(),
        dict,
        typid: 0,
        typlen: 0,
        typbyval: false,
    }
}

/// Ensures `*buf` holds at least `need` `u32` entries in `pcx`, updating `*cap`.
///
/// # Safety
/// `buf` and `cap` must be valid writable pointers; `pcx` valid or null.
pub(crate) unsafe fn ensure_u32_buf(
    pcx: *mut HostMemCtx,
    buf: *mut *mut u32,
    cap: *mut u32,
    need: u32,
) -> bool {
    // SAFETY: caller guarantees `cap` and `buf` are valid.
    let cur_cap = unsafe { *cap };
    if need <= cur_cap {
        return true;
    }
    let bytes = (need as usize) * core::mem::size_of::<u32>();
    // SAFETY: `buf` is valid.
    let old_ptr = unsafe { *buf };
    let new_ptr = if old_ptr.is_null() {
        // SAFETY: allocates in `pcx`.
        unsafe { host_alloc_in(pcx, bytes, 4, false) }
    } else {
        // SAFETY: reallocates existing host buffer.
        unsafe { host_realloc_ptr(old_ptr.cast::<c_void>(), bytes) }
    }
    .cast::<u32>();
    if new_ptr.is_null() {
        return false;
    }
    // SAFETY: updates caller pointers.
    unsafe {
        *buf = new_ptr;
        *cap = need;
    }
    true
}

/// Returns the bin stride for a truncated timestamp/date preagg dimension kind.
#[inline]
pub(crate) const fn preagg_trunc_stride(kind: u8) -> i64 {
    sift_f2_agg::preagg::source_rank::preagg_trunc_stride(kind)
}

/// Looks up `(ptr, len)` for dictionary key `key` in `dict`, returning `None` if out of range.
///
/// # Safety
/// `dict.off` and `dict.bytes` must be valid when non-null for `dict.n` entries.
#[inline]
pub(crate) unsafe fn dict_lookup_str(
    dict: &crate::flip5_agg_exec::CSiftGranuleDict,
    key: i64,
) -> Option<(*const c_char, u32)> {
    if key < 0 || (key as u64) >= u64::from(dict.n) || dict.off.is_null() || dict.bytes.is_null() {
        return None;
    }
    let code = key as usize;
    // SAFETY: `code + 1 <= dict.n`.
    unsafe {
        let off = *dict.off.add(code);
        let end = *dict.off.add(code + 1);
        Some((dict.bytes.add(off as usize), end - off))
    }
}

pub(crate) use crate::pg::externs::{RecoveryInProgress, bms_is_subset};

unsafe extern "C" {
    pub(crate) fn bms_is_member(x: c_int, a: *const c_void) -> bool;

    pub(crate) fn get_rel_relam(relid: u32) -> u32;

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
        o: *const crate::f2::agg::preagg::elem_month::CSiftF2GranOffer,
    ) -> bool;
}

#[inline]
pub(crate) unsafe fn sift_host_pg_mcxt_delete(
    cx: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::pg::externs::sift_host_pg_mcxt_delete(cx, err) }
}

#[inline]
pub(crate) unsafe fn sift_host_pg_mcxt_reset(
    cx: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::pg::externs::sift_host_pg_mcxt_reset(cx, err) }
}

#[allow(non_snake_case)]
#[inline]
pub(crate) unsafe fn TransactionIdDidCommit(xid: u32) -> bool {
    unsafe { crate::pg::externs::TransactionIdDidCommit(xid) }
}

#[inline]
pub(crate) unsafe fn bms_next_member(b: *const c_void, prev: c_int) -> c_int {
    unsafe { crate::pg::externs::bms_next_member(b, prev) }
}

#[inline]
pub(crate) unsafe fn get_rel_relkind(relid: u32) -> c_char {
    unsafe { crate::pg::externs::get_rel_relkind(relid) }
}

#[inline]
pub(crate) unsafe fn pfree(ptr: *mut c_void) {
    unsafe { crate::pg::externs::pfree(ptr) };
}

#[inline]
pub(crate) unsafe fn sift_col_index_stale(relid: u32) -> bool {
    unsafe { crate::r3_col_ffi::am_tramps_b::sift_col_index_stale(relid) }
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
pub(crate) use crate::f2::storage::root::stor_pg::proj_pg::sift_derived_proj_orderable;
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
    unsafe { crate::f2::agg::leaf::ops::g3_two_a::sift_f2pg_two_sort_stored(ctx.cast(), err) }
}
