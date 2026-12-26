//! Shared host-allocator, PostgreSQL frame/error, and byte helpers for `f2_store`.

#[cfg(feature = "host-pg")]
use core::cmp::Ordering;
#[cfg(feature = "host-pg")]
use core::ffi::c_char;
#[cfg(feature = "host-pg")]
use core::ffi::c_int;
use core::ffi::c_void;
use core::ptr;
#[cfg(feature = "host-pg")]
use core::slice;

#[cfg(feature = "host-pg")]
use sift_abi::SiftStatus;
use sift_abi::{HostMemCtx, SiftErrBuf};
use sift_host::SiftError;

use crate::c_host::{sift_host_alloc, sift_host_free, sift_host_realloc};
#[cfg(feature = "host-pg")]
use crate::f2::preagg::pdl_pg::derived_ops::sift_host_derived_seg_corrupt;
#[cfg(feature = "host-pg")]
use crate::f2::storage::abi::{
    CSiftFfiFrame, SiftPartBuf, sift_ffi_frame_pop, sift_ffi_frame_push, sift_host_pg_mcxt_delete,
    sift_host_pg_mcxt_reset, sift_pg_raise_status,
};

/// Allocates `bytes` (zeroed when `zero` is true) in `cx` (or `CurrentMemoryContext`
/// when `cx` is null) via `sift_host_alloc`, never unwinding or longjmping through Rust.
pub(crate) unsafe fn host_alloc_raw(
    cx: *mut HostMemCtx,
    bytes: usize,
    align: usize,
    zero: bool,
) -> *mut c_void {
    let mut eb = SiftErrBuf::zeroed();
    let sz = bytes.max(1);
    // SAFETY: `sift_host_alloc` wraps host allocation in `SIFT_HOST_TRY` and never longjmps.
    unsafe { sift_host_alloc(cx, ptr::null_mut(), sz, align, zero, &mut eb) }
}

/// Allocates `bytes` (at least 1) in `CurrentMemoryContext` via `sift_host_alloc`.
pub(crate) unsafe fn host_palloc(bytes: usize, zero: bool) -> *mut u8 {
    // SAFETY: delegates to `host_alloc_raw` in `CurrentMemoryContext`.
    unsafe { host_alloc_raw(ptr::null_mut(), bytes, 8, zero) }.cast::<u8>()
}

/// Allocates `bytes` in the active host memory context (`CurrentMemoryContext` in PG).
///
/// # Safety
/// Must be called on a host thread with an active memory context.
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn host_alloc_bytes(bytes: usize, zero: bool) -> *mut u8 {
    // SAFETY: delegates to `host_alloc_raw` in `CurrentMemoryContext`.
    unsafe { host_alloc_raw(ptr::null_mut(), bytes, 0, zero) }.cast::<u8>()
}

/// Allocates `bytes` in `CurrentMemoryContext` and copies `src` into it.
pub(crate) unsafe fn host_palloc_copy(src: &[u8]) -> *mut u8 {
    // SAFETY: delegates to `host_palloc` and copies `src.len()` bytes.
    let out = unsafe { host_palloc(src.len(), false) };
    if out.is_null() {
        return ptr::null_mut();
    }
    if !src.is_empty() {
        // SAFETY: `out` has at least `src.len()` writable bytes and is disjoint from `src`.
        unsafe {
            ptr::copy_nonoverlapping(src.as_ptr(), out, src.len());
        }
    }
    out
}

/// Reallocates `ptr` in `CurrentMemoryContext` via `sift_host_realloc`.
pub(crate) unsafe fn host_repalloc(ptr_arg: *mut c_void, new_bytes: usize) -> *mut u8 {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `ptr_arg` was allocated by `sift_host_alloc` / `palloc`.
    unsafe { sift_host_realloc(ptr_arg, ptr::null_mut(), new_bytes.max(1), &mut eb).cast::<u8>() }
}

/// Frees `ptr` previously allocated in the host context.
pub(crate) unsafe fn host_pfree(ptr_arg: *mut c_void) {
    if !ptr_arg.is_null() {
        // SAFETY: `ptr_arg` is a non-null host allocation.
        unsafe { sift_host_free(ptr_arg) };
    }
}

/// Alias for `host_pfree` used by `SiftPartBuf` helpers.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn host_free_ptr(ptr_arg: *mut c_void) {
    // SAFETY: forwards to `host_pfree`.
    unsafe { host_pfree(ptr_arg) };
}

/// Allocates a `Copy` slice in `CurrentMemoryContext` and copies `items` into it.
pub(crate) unsafe fn host_palloc_slice<T: Copy>(items: &[T]) -> *mut T {
    if items.is_empty() {
        return ptr::null_mut();
    }
    let bytes = core::mem::size_of_val(items);
    // SAFETY: allocates `bytes` in `CurrentMemoryContext`.
    let out = unsafe { host_palloc(bytes, false) }.cast::<T>();
    if out.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `out` has capacity for `items.len()` values of `T`.
    unsafe {
        ptr::copy_nonoverlapping(items.as_ptr(), out, items.len());
    }
    out
}

/// Allocates and copies `old_len` bytes into a new `new_len`-byte host buffer in `cx`,
/// freeing `old_ptr` when non-null. Avoids depending on `sift_host_realloc` in C shims.
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn host_grow_copy(
    cx: *mut HostMemCtx,
    old_ptr: *mut c_void,
    old_len: usize,
    new_len: usize,
    align: usize,
) -> *mut c_void {
    // SAFETY: delegates to `host_alloc_raw` in `cx`.
    let dst = unsafe { host_alloc_raw(cx, new_len, align, false) };
    if dst.is_null() {
        return ptr::null_mut();
    }
    if !old_ptr.is_null() && old_len > 0 {
        let copy_len = old_len.min(new_len);
        // SAFETY: `old_ptr` holds at least `copy_len` bytes and `dst` is a disjoint allocation.
        unsafe {
            ptr::copy_nonoverlapping(old_ptr.cast::<u8>(), dst.cast::<u8>(), copy_len);
            sift_host_free(old_ptr);
        }
    } else if !old_ptr.is_null() {
        // SAFETY: `old_ptr` was allocated via host memory context.
        unsafe { sift_host_free(old_ptr) };
    }
    dst
}

/// Collects `n` `(ptr, len)` C byte-blob inputs into Rust slices, rejecting null/short blobs.
pub(crate) unsafe fn collect_c_blobs<'a>(
    blobs: *const *const c_void,
    lens: *const u64,
    n: i32,
    min_len: usize,
) -> Option<Vec<&'a [u8]>> {
    if n <= 0 || blobs.is_null() || lens.is_null() {
        return None;
    }
    let count = n as usize;
    let mut slices = Vec::with_capacity(count);
    for i in 0..count {
        // SAFETY: `blobs` and `lens` hold `count` entries.
        let (p, l) = unsafe { (*blobs.add(i), *lens.add(i)) };
        if p.is_null() || (l as usize) < min_len {
            return None;
        }
        // SAFETY: `p` is readable for `l` bytes.
        slices.push(unsafe { core::slice::from_raw_parts(p.cast::<u8>(), l as usize) });
    }
    Some(slices)
}

#[inline]
pub(crate) fn corrupt_data(msg: impl Into<String>) -> SiftError {
    SiftError::CorruptData {
        msg: msg.into(),
        detail: String::new(),
    }
}

#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn read_u64_le(buf: &[u8], off: usize) -> u64 {
    crate::guard::read_le_u64(buf, off)
}

#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn read_u32_le(buf: &[u8], off: usize) -> u32 {
    let mut b = [0u8; 4];
    b.copy_from_slice(&buf[off..off + 4]);
    u32::from_le_bytes(b)
}

/// Ensures `buf` has capacity for at least `buf.len + extra` bytes using `sift_host_alloc`.
///
/// # Safety
/// `buf` must point to a valid `SiftPartBuf` whose `data` is null or host-allocated.
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn part_buf_reserve(buf: &mut SiftPartBuf, extra: u64) -> bool {
    let Some(need) = buf.len.checked_add(extra) else {
        return false;
    };
    if need <= buf.cap {
        return true;
    }
    let grown = if buf.cap <= (1u64 << 20) {
        buf.cap.saturating_mul(2).max(1024)
    } else {
        buf.cap.saturating_add(buf.cap / 2)
    };
    let new_cap = grown.max(need);
    let Ok(new_cap_usize) = usize::try_from(new_cap) else {
        return false;
    };
    // SAFETY: allocates in host memory context; never longjmps.
    let new_data = unsafe { host_alloc_bytes(new_cap_usize, false) };
    if new_data.is_null() {
        return false;
    }
    if !buf.data.is_null() {
        if buf.len > 0 {
            // SAFETY: `buf.data` is valid for `buf.len` readable bytes; `new_data` is distinct.
            unsafe { ptr::copy_nonoverlapping(buf.data, new_data, buf.len as usize) };
        }
        // SAFETY: `buf.data` was allocated by the host allocator.
        unsafe { host_free_ptr(buf.data.cast()) };
    }
    buf.data = new_data;
    buf.cap = new_cap;
    true
}

/// Appends `bytes` to a C `SiftPartBuf`.
///
/// # Safety
/// `buf` must point to a valid `SiftPartBuf`.
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn part_buf_append(buf: &mut SiftPartBuf, bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return true;
    }
    // SAFETY: caller guarantees `buf` is valid.
    if !unsafe { part_buf_reserve(buf, bytes.len() as u64) } {
        return false;
    }
    // SAFETY: `part_buf_reserve` ensured `buf.len + bytes.len() <= buf.cap`.
    unsafe {
        ptr::copy_nonoverlapping(bytes.as_ptr(), buf.data.add(buf.len as usize), bytes.len());
    }
    buf.len += bytes.len() as u64;
    true
}

/// Frees and zeroes a C `SiftPartBuf`.
///
/// # Safety
/// `buf` must point to a valid `SiftPartBuf`.
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn part_buf_free(buf: &mut SiftPartBuf) {
    if !buf.data.is_null() {
        // SAFETY: `buf.data` was allocated by the host allocator.
        unsafe { host_free_ptr(buf.data.cast()) };
    }
    *buf = SiftPartBuf {
        data: ptr::null_mut(),
        len: 0,
        cap: 0,
    };
}

/// Resets a PostgreSQL `MemoryContext` via `host_pg/primitives.c`.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn pg_mcxt_reset(cx: *mut c_void) {
    if !cx.is_null() {
        let mut eb = sift_abi::SiftErrBufUninit::new();
        // SAFETY: `cx` is a valid PG `MemoryContext`; `sift_host_pg_mcxt_reset` uses `SIFT_HOST_TRY`.
        let _ = unsafe { sift_host_pg_mcxt_reset(cx.cast(), eb.as_mut_ptr()) };
    }
}

/// Deletes a PostgreSQL `MemoryContext` via `host_pg/primitives.c`.
#[cfg(feature = "host-pg")]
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
#[cfg(feature = "host-pg")]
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
#[cfg(feature = "host-pg")]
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
                let pgen = (*part.cast::<crate::f2::preagg::api::abi::CPart>())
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
#[cfg(feature = "host-pg")]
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

/// Allocates `bytes` (at least 1) in `cx` (or `CurrentMemoryContext` when null).
#[cfg(feature = "host-pg")]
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

/// Allocates `bytes` (at least 1) in the current PostgreSQL `MemoryContext` via
/// `sift_host_alloc` (which catches PG OOM under `SIFT_HOST_TRY`).
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn pg_alloc_cur(bytes: usize, zero: bool) -> Result<*mut u8, SiftError> {
    pg_alloc_in(ptr::null_mut(), bytes, zero)
}

/// Converts a failed host callback `(SiftStatus, SiftErrBuf)` into a `SiftError`.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn err_from_buf(st: SiftStatus, eb: &SiftErrBuf) -> SiftError {
    crate::guard::err_from_buf(st, eb)
}

/// Copies a slice of `Copy` values into a PG-allocated buffer (`>= 1` element when `alloc_min_one`).
#[cfg(feature = "host-pg")]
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
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn opt_cstr_str<'a>(p: *const c_char) -> &'a str {
    // SAFETY: forwards to `crate::guard::cstr_or_empty`.
    unsafe { crate::guard::cstr_or_empty(p) }
}

/// Checks for pending host interrupts and returns `Err` when cancelled.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn check_interrupts() -> Result<(), SiftError> {
    crate::guard::host_try(|eb| {
        // SAFETY: `sift_host_check_interrupts` runs under `SIFT_HOST_TRY`.
        unsafe { crate::c_host::sift_host_check_interrupts(eb) }
    })
}

/// Returns the active PostgreSQL `CurrentMemoryContext` via the preagg core host bridge.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn sift_f2c_current_mem_ctx() -> *mut HostMemCtx {
    // SAFETY: delegates to `preagg_core::sift_f2c_current_mem_ctx`.
    unsafe { crate::f2::preagg::pdl_pg::preagg_core::sift_f2c_current_mem_ctx().cast() }
}

/// Direct Rust call to `sift_part_open_desc` avoiding self-FFI.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn part_open_desc<P>(
    rel: *mut c_void,
    desc: *const crate::f2::storage::abi::SiftPartDesc,
    part_id: u32,
) -> *mut P {
    // SAFETY: `SiftPartDesc` and `CPartDesc` share the exact 312-byte C layout.
    unsafe {
        crate::f2::storage::part::base::api::sift_part_open_desc(rel, desc.cast(), part_id).cast()
    }
}

/// Direct Rust call to `sift_part_read_section` avoiding self-FFI.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn part_read_section<T>(
    rel: *mut c_void,
    part: *const c_void,
    tag: u16,
    len_out: *mut u64,
) -> *mut T {
    // SAFETY: forwards to `r3_f2_gp_ffi::f2_part_ffi::api::sift_part_read_section`.
    unsafe {
        crate::f2::storage::part::base::api::sift_part_read_section(rel, part, tag, len_out).cast()
    }
}

/// Direct Rust call to `sift_part_section_length` avoiding self-FFI.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn part_section_length(
    rel: *mut c_void,
    part: *const c_void,
    sec: *const crate::f2::storage::part::base::CSecDirEntry,
) -> u64 {
    // SAFETY: forwards to `r3_f2_gp_ffi::f2_part_ffi::api::sift_part_section_length`.
    unsafe { crate::f2::storage::part::base::api::sift_part_section_length(rel, part, sec) }
}

/// Direct Rust call to `sift_part_view_section` avoiding self-FFI.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn part_view_section(
    rel: *mut c_void,
    part: *const c_void,
    sec: *const crate::f2::storage::part::base::CSecDirEntry,
) -> *const c_void {
    // SAFETY: forwards to `r3_f2_gp_ffi::f2_part_ffi::api::sift_part_view_section`.
    unsafe { crate::f2::storage::part::base::api::sift_part_view_section(rel, part, sec) }
}

/// Direct Rust call to `sift_part_read_section_bytes` avoiding self-FFI.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn part_read_section_bytes(
    rel: *mut c_void,
    part: *const c_void,
    sec: *const crate::f2::storage::part::base::CSecDirEntry,
    off: u64,
    len: u64,
    dst: *mut c_void,
) {
    // SAFETY: forwards to `r3_f2_gp_ffi::f2_part_ffi::api::sift_part_read_section_bytes`.
    unsafe {
        crate::f2::storage::part::base::api::sift_part_read_section_bytes(
            rel, part, sec, off, len, dst,
        );
    }
}

/// Direct Rust call to `sift_part_write` avoiding self-FFI.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn part_write(
    rel: *mut c_void,
    input: *const c_void,
) -> crate::f2::storage::abi::SiftPartDesc {
    // SAFETY: `CPartDesc` and `SiftPartDesc` share the exact 312-byte C layout.
    let d = unsafe { crate::f2::storage::part::base::api::sift_part_write(rel, input.cast()) };
    // SAFETY: layout-identical `#[repr(C)]` mirrors of `SiftPartDesc`.
    unsafe { ptr::read((&raw const d).cast()) }
}

/// Direct Rust call to `sift_compact_lineage_read_for_ledger` avoiding self-FFI.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn compact_lineage_read_for_ledger(
    rel: *mut c_void,
    part: *const c_void,
    previous: *const c_void,
    lin_out: *mut c_void,
) -> bool {
    unsafe {
        crate::f2::storage::compact::exec_core::xform_lineage_api::sift_compact_lineage_read_for_ledger(
            rel,
            part.cast(),
            previous,
            lin_out.cast(),
        )
    }
}

/// Direct Rust call to `sift_dv_read` avoiding self-FFI.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn dv_read(
    rel: *mut c_void,
    desc: *const crate::f2::storage::abi::SiftPartDesc,
    pid: u32,
    grows: *const u16,
) -> *mut c_void {
    unsafe {
        crate::f2::storage::l0::delvec::api::sift_dv_read(rel, desc.cast(), pid, grows).cast()
    }
}

#[cfg(feature = "host-pg")]
pub use crate::abi::consts::MAX_ALLOC_SIZE;

#[cfg(all(feature = "host-pg", feature = "testing"))]
unsafe extern "C" {
    fn sift_compact_phase_visit(visit: core::ffi::c_int);
}

#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn compact_visit(visit: sift_f2_compact::visit::CompactVisit) {
    #[cfg(feature = "testing")]
    // SAFETY: pure counter increment under `SIFT_TESTING`, never throws.
    unsafe {
        sift_compact_phase_visit(visit as core::ffi::c_int);
    }
    #[cfg(not(feature = "testing"))]
    let _ = visit;
}

#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn maxalign(n: usize) -> usize {
    (n + 7) & !7
}

#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn maxalign_u64(n: u64) -> u64 {
    (n + 7) & !7
}

#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn range_within(off: u64, len: u64, total: u64) -> bool {
    off <= total && len <= total - off
}

#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn corrupt_err(msg: impl Into<String>) -> SiftError {
    SiftError::CorruptIndex {
        msg: msg.into(),
        detail: String::new(),
    }
}

#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn corrupt_data_err(msg: impl Into<String>) -> SiftError {
    SiftError::CorruptData {
        msg: msg.into(),
        detail: String::new(),
    }
}

#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn limit_err(msg: impl Into<String>, hint: impl Into<String>) -> SiftError {
    SiftError::Limit {
        msg: msg.into(),
        detail: String::new(),
        hint: hint.into(),
    }
}

#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn invalid_err(msg: impl Into<String>) -> SiftError {
    SiftError::InvalidParam { msg: msg.into() }
}

#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn unsupported_err(msg: impl Into<String>, hint: impl Into<String>) -> SiftError {
    SiftError::Unsupported {
        msg: msg.into(),
        detail: String::new(),
        hint: hint.into(),
    }
}

#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn oom_err() -> SiftError {
    SiftError::Oom {
        msg: "out of memory".to_owned(),
        hint: String::new(),
    }
}

#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn check_eb(st: SiftStatus, eb: &SiftErrBuf) -> Result<(), SiftError> {
    if st == SiftStatus::Ok {
        Ok(())
    } else {
        Err(err_from_buf(st, eb))
    }
}

#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn status_from_eb(eb: &SiftErrBuf, fallback: SiftStatus) -> SiftStatus {
    if eb.status != 0 {
        SiftStatus::from_u32(eb.status)
    } else {
        fallback
    }
}

#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn scope_alloc(bytes: usize, zero: bool) -> Result<*mut c_void, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_f2d_scope_alloc` is arena-safe and never longjmps.
    let p = unsafe {
        crate::f2::storage::abi::granule::sift_f2d_scope_alloc(bytes.max(1), zero, &mut eb)
    };
    if p.is_null() {
        return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
    }
    Ok(p)
}

#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn mcxt_alloc(
    cx: *mut c_void,
    bytes: usize,
    zero: bool,
) -> Result<*mut c_void, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_host_alloc` runs under `SIFT_HOST_TRY` and populates `eb` on failure.
    let p = unsafe {
        crate::c_host::sift_host_alloc(cx.cast(), ptr::null_mut(), bytes, 0, zero, &mut eb)
    };
    if p.is_null() {
        return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
    }
    Ok(p)
}

#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn host_realloc(
    ptr_arg: *mut c_void,
    bytes: usize,
) -> Result<*mut c_void, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: caller guarantees `ptr_arg` was allocated by PG `palloc`; `sift_host_realloc` uses `SIFT_HOST_TRY`.
    let q = unsafe { crate::c_host::sift_host_realloc(ptr_arg, ptr::null_mut(), bytes, &mut eb) };
    if q.is_null() {
        return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
    }
    Ok(q)
}

#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn scope_alloc_huge(bytes: usize) -> Result<*mut c_void, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_f2d_scope_alloc_huge` is arena-safe and never longjmps.
    let p = unsafe {
        crate::f2::storage::abi::granule::sift_f2d_scope_alloc_huge(bytes.max(1), &mut eb)
    };
    if p.is_null() {
        return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
    }
    Ok(p)
}

#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn scope_free(ptr_arg: *mut c_void) {
    if !ptr_arg.is_null() {
        // SAFETY: caller passes a pointer allocated by `scope_alloc` / `sift_alloc`.
        unsafe { crate::f2::storage::abi::granule::sift_f2d_scope_free(ptr_arg) };
    }
}

/// Maps IEEE 754 `f64` to its order-preserving signed `i64` key (`sift_col_f8_key`).
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn col_f8_key(f: f64) -> i64 {
    let b = if f.is_nan() {
        0x7FF8_0000_0000_0000u64
    } else {
        f.to_bits()
    };
    let mask = (((b as i64) >> 63) as u64) >> 1;
    (b ^ mask) as i64
}

/// Allocates a slice of `len` elements via `scope_alloc`.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn scope_alloc_t<T>(len: usize, zero: bool) -> Result<*mut T, SiftError> {
    let bytes = len
        .checked_mul(core::mem::size_of::<T>())
        .ok_or_else(|| limit_err("allocation size overflow", ""))?;
    scope_alloc(bytes, zero).map(|p| p.cast::<T>())
}

/// Null-safe conversion from raw C pointer + length to an immutable Rust slice.
///
/// # Safety
/// If `ptr` is non-null and `len > 0`, `ptr` must be properly aligned and valid
/// for reads of `len` elements of `T` for `'a`.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn raw_slice<'a, T>(ptr_arg: *const T, len: usize) -> &'a [T] {
    if ptr_arg.is_null() || len == 0 {
        &[]
    } else {
        // SAFETY: caller upholds non-null alignment and readability for `len` items.
        unsafe { core::slice::from_raw_parts(ptr_arg, len) }
    }
}

/// Null-safe conversion from raw C pointer + length to a mutable Rust slice.
///
/// # Safety
/// If `ptr` is non-null and `len > 0`, `ptr` must be properly aligned and valid
/// for exclusive reads/writes of `len` elements of `T` for `'a`.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn raw_slice_mut<'a, T>(ptr_arg: *mut T, len: usize) -> &'a mut [T] {
    if ptr_arg.is_null() || len == 0 {
        &mut []
    } else {
        // SAFETY: caller upholds non-null alignment and exclusivity for `len` items.
        unsafe { core::slice::from_raw_parts_mut(ptr_arg, len) }
    }
}

/// Null-safe optional conversion from raw C pointer + length to `Option<&[T]>`.
///
/// # Safety
/// If `ptr` is non-null and `len > 0`, `ptr` must be aligned and readable for `len` items.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn opt_raw_slice<'a, T>(ptr_arg: *const T, len: usize) -> Option<&'a [T]> {
    if ptr_arg.is_null() {
        None
    } else {
        // SAFETY: caller upholds non-null alignment and readability for `len` items.
        Some(unsafe { raw_slice(ptr_arg, len) })
    }
}

/// Null-safe write to a C output pointer.
///
/// # Safety
/// If `out` is non-null, it must be properly aligned and valid for a write of `T`.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn write_opt<T>(out: *mut T, val: T) {
    // SAFETY: caller upholds non-null validity and alignment for `out`.
    if let Some(p) = unsafe { out.as_mut() } {
        *p = val;
    }
}

/// Bytewise string comparison (`sift_f2_str_cmp`).
///
/// # Safety
/// `a` must be readable for `alen` bytes when `alen > 0`; `b` for `blen` bytes when `blen > 0`.
#[cfg(feature = "host-pg")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_str_cmp(
    a: *const c_char,
    alen: u32,
    b: *const c_char,
    blen: u32,
) -> c_int {
    let sa = if alen == 0 {
        &[][..]
    } else {
        // SAFETY: caller guarantees `a` is valid for `alen` bytes.
        unsafe { slice::from_raw_parts(a.cast::<u8>(), alen as usize) }
    };
    let sb = if blen == 0 {
        &[][..]
    } else {
        // SAFETY: caller guarantees `b` is valid for `blen` bytes.
        unsafe { slice::from_raw_parts(b.cast::<u8>(), blen as usize) }
    };
    match sa.cmp(sb) {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    }
}
