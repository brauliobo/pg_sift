//! F2 Preagg, Derived, Lookup, Proj, Compact, Vacuum, Drop & Tier live
//! C-ABI FFI cutovers (`r3_f2_pc_ffi`), backed by `sift-f2-{preagg,derived,compact,tier}`.
//!
//! Zero `longjmp` ever crosses a Rust stack frame. Every `unsafe` block is
//! Documented with `// SAFETY:`, and no fused multiply-add is used.

use crate::f2c_preagg_derived_ffi::pdl_pg::derived_ops::sift_host_derived_seg_corrupt;
pub mod compact_lineage;
pub mod compact_plan;
pub mod compact_skip_ffi;
pub mod compact_xform_ffi;
pub mod derived_apply;
pub mod derived_split;
pub mod lookup_build_read_ffi;
pub mod lookup_codecs_ffi;
pub mod lookup_decl_cache_ffi;
pub mod lookup_deps_writer_ffi;
pub mod lookup_dict_ffi;
pub mod lookup_impact_ffi;
pub mod lookup_raw_map;
pub mod lookup_raw_remap;
pub mod lookup_route_ffi;
pub mod preagg_engine;
pub mod preagg_v2_add;
pub mod preagg_v2_join;
pub mod preagg_v2_read;
pub mod preagg_v2_stage;
pub mod preagg_v2_wire;
pub mod tier_cache_api;
pub mod tier_cache_batch_ffi;
pub mod tier_cache_ffi;
pub mod tier_cache_io_ffi;
pub mod tier_curl_cb;
pub mod tier_curl_policy_ffi;
pub mod tier_fc_api;
pub mod tier_fc_shm_ffi;
pub mod tier_io;
pub mod tier_misc_ffi;
pub mod tier_nvmeseg;
pub mod tier_policy_ffi;
pub mod tier_prefetch;
pub mod tier_remote;
pub mod tier_remote_api;
pub mod tier_remote_batch;
pub mod tier_s3;
pub mod tier_s3_api;
pub mod tier_s3_multi;
pub mod tier_s3_open;
pub mod tier_step_ffi;
pub mod tier_step_run;
pub mod tier_sweep;
pub mod tier_upload;
pub mod tier_vac_ffi;
pub mod vacuum_vm;

use core::ffi::{CStr, c_char, c_void};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::sift_host_alloc;

/// C-ABI mirror of `SiftFfiFrame` in `src/host_pg/ffi_pg.h` (32 bytes).
#[repr(C)]
pub(crate) struct CSiftFfiFrame {
    pub prev: *mut CSiftFfiFrame,
    pub caller_cx: *mut c_void,
    pub saved_err: *mut c_void,
    pub rel: *mut c_void,
}

unsafe extern "C" {
    pub(crate) fn sift_ffi_frame_push(f: *mut CSiftFfiFrame, rel: *mut c_void);
    pub(crate) fn sift_ffi_frame_pop(f: *mut CSiftFfiFrame);
    pub(crate) fn sift_pg_raise_status(
        frame: *mut c_void,
        st: SiftStatus,
        err: *const SiftErrBuf,
    ) -> !;
    pub(crate) fn sift_host_pg_mcxt_delete(cx: *mut HostMemCtx, err: *mut SiftErrBuf)
    -> SiftStatus;
    pub(crate) fn sift_host_pg_mcxt_reset(cx: *mut HostMemCtx, err: *mut SiftErrBuf) -> SiftStatus;

}

/// Resets a PostgreSQL `MemoryContext` via `host_pg/primitives.c`.
#[inline]
pub(crate) unsafe fn pg_mcxt_reset(cx: *mut c_void) {
    if !cx.is_null() {
        let mut eb = sift_abi::SiftErrBufUninit::new();
        // SAFETY: `cx` is a valid PG `MemoryContext`; `sift_host_pg_mcxt_reset` uses `SIFT_HOST_TRY`.
        let _ = unsafe { sift_host_pg_mcxt_reset(cx.cast(), eb.as_mut_ptr()) };
    }
}

/// Deletes a PostgreSQL `MemoryContext` via `host_pg/primitives.c`.
#[inline]
pub(crate) unsafe fn pg_mcxt_delete(cx: *mut c_void) {
    if !cx.is_null() {
        let mut eb = sift_abi::SiftErrBufUninit::new();
        // SAFETY: `cx` is a valid PG `MemoryContext`; `sift_host_pg_mcxt_delete` uses `SIFT_HOST_TRY`.
        let _ = unsafe { sift_host_pg_mcxt_delete(cx.cast(), eb.as_mut_ptr()) };
    }
}

/// Rust equivalent of `SIFT_RS_CALL(rel, expr)`: pushes/pops `SiftFfiFrame` and
/// raises via `sift_pg_raise_status` only after `f` returns and drops all Rust locals.
#[inline]
pub(crate) unsafe fn pg_rs_call<F: FnOnce(*mut SiftErrBuf) -> SiftStatus>(rel: *mut c_void, f: F) {
    // SAFETY: delegates to `pg_rs_seg_call` with null `part`.
    unsafe { pg_rs_seg_call(rel, ptr::null(), f) };
}

/// Calls a `SiftStatus`-returning FFI helper, routing `ErrCorruptIndex` through
/// `SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, ...)` when `rel` and `part` are non-null.
///
/// # Safety
/// Must be called from a PostgreSQL thread with zero live Rust `Drop` values on the stack.
pub(crate) unsafe fn pg_rs_seg_call<F: FnOnce(*mut SiftErrBuf) -> SiftStatus>(
    rel: *mut c_void,
    part: *const c_void,
    f: F,
) {
    let mut frame = CSiftFfiFrame {
        prev: ptr::null_mut(),
        caller_cx: ptr::null_mut(),
        saved_err: ptr::null_mut(),
        rel: ptr::null_mut(),
    };
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: pushes/pops stack `SiftFfiFrame` matching `SIFT_RS_PREAGG_SEG_CALL`.
    let st = unsafe {
        sift_ffi_frame_push(&mut frame, rel);
        let st = f(&mut eb);
        sift_ffi_frame_pop(&mut frame);
        st
    };
    if st != SiftStatus::Ok {
        if st == SiftStatus::ErrCorruptIndex && !rel.is_null() && !part.is_null() {
            // SAFETY: `part` is a valid `SiftPart`; `sift_host_derived_seg_corrupt` diverges.
            unsafe {
                let pgen = (*part.cast::<crate::f2c_preagg_derived_ffi::preagg_api::abi::CPart>())
                    .hdr
                    .part_gen;
                sift_host_derived_seg_corrupt(rel, pgen, eb.msg.as_ptr().cast());
            }
        }
        // SAFETY: `f` has returned and dropped all Rust locals; `sift_pg_raise_status` diverges.
        unsafe { sift_pg_raise_status((&raw mut frame).cast::<c_void>(), st, &eb) };
    }
}

/// Rust equivalent of `T out = init; SIFT_RS_CALL(rel, expr(&out, &_sift_eb)); return out;`.
#[inline]
pub(crate) unsafe fn pg_rs_call_out<T, F: FnOnce(&mut T, *mut SiftErrBuf) -> SiftStatus>(
    rel: *mut c_void,
    mut out: T,
    f: F,
) -> T {
    // SAFETY: `pg_rs_call` guarantees `f` returns before any PG error raise.
    unsafe { pg_rs_call(rel, |eb| f(&mut out, eb)) };
    out
}

/// Allocates `bytes` (at least 1) in the current PostgreSQL `MemoryContext` via
/// `sift_host_alloc` (which catches PG OOM under `SIFT_HOST_TRY`).
pub(crate) fn pg_alloc_cur(bytes: usize, zero: bool) -> Result<*mut u8, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    let sz = bytes.max(1);
    // SAFETY: `sift_host_alloc` with null `cx` allocates in `CurrentMemoryContext`
    // under `SIFT_HOST_TRY` and never longjmps across Rust frames.
    let ptr = unsafe { sift_host_alloc(ptr::null_mut(), ptr::null_mut(), sz, 0, zero, &mut eb) };
    if ptr.is_null() {
        return Err(err_from_buf(SiftStatus::ErrOom, &eb));
    }
    Ok(ptr.cast::<u8>())
}

/// Allocates `bytes` (at least 1) in `cx` (or `CurrentMemoryContext` when null).
#[allow(dead_code)]
pub(crate) fn pg_alloc_in(cx: *mut c_void, bytes: usize, zero: bool) -> Result<*mut u8, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    let sz = bytes.max(1);
    // SAFETY: `sift_host_alloc` runs under `SIFT_HOST_TRY` and never longjmps.
    let ptr = unsafe { sift_host_alloc(cx.cast(), ptr::null_mut(), sz, 0, zero, &mut eb) };
    if ptr.is_null() {
        return Err(err_from_buf(SiftStatus::ErrOom, &eb));
    }
    Ok(ptr.cast::<u8>())
}

/// Converts a failed host callback `(SiftStatus, SiftErrBuf)` into a `SiftError`.
#[inline]
pub(crate) fn err_from_buf(st: SiftStatus, eb: &SiftErrBuf) -> SiftError {
    crate::guard::err_from_buf(st, eb)
}

/// Copies a slice of `Copy` values into a PG-allocated buffer (`>= 1` element when `alloc_min_one`).
pub(crate) fn copy_slice_to_pg<T: Copy>(
    src: &[T],
    alloc_min_one: bool,
) -> Result<*mut T, SiftError> {
    if src.is_empty() && !alloc_min_one {
        return Ok(ptr::null_mut());
    }
    let bytes = src.len().max(usize::from(alloc_min_one)) * core::mem::size_of::<T>();
    let raw = pg_alloc_cur(bytes, false)?.cast::<T>();
    if !src.is_empty() {
        // SAFETY: `raw` holds `src.len()` writable `T` elements.
        unsafe { ptr::copy_nonoverlapping(src.as_ptr(), raw, src.len()) };
    }
    Ok(raw)
}

/// Borrows an optional NUL-terminated C string as `&str` (empty when null or non-UTF-8).
///
/// # Safety
/// `p` must be null or point to a valid NUL-terminated C string for `'a`.
pub(crate) unsafe fn opt_cstr_str<'a>(p: *const c_char) -> &'a str {
    if p.is_null() {
        ""
    } else {
        // SAFETY: caller guarantees `p` is a valid NUL-terminated string.
        unsafe { CStr::from_ptr(p) }.to_str().unwrap_or("")
    }
}
