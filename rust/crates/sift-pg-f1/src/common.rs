//! Shared Format 1 error constructors, PostgreSQL memory allocation wrappers,
//! and common utility helpers.

use core::ptr;
#[cfg(feature = "host-pg")]
use sift_abi::bits::{RowMask, mask_words};

#[cfg(feature = "host-pg")]
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
#[cfg(feature = "host-pg")]
use sift_host::SiftError;

#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn append_bitmap(dst: &mut [u64], at: u32, src: &[u64], bits: u32) {
    let shift = at % 64;
    let tail = bits % 64;
    let dst = &mut dst[at as usize / 64..];
    for (i, &word) in src.iter().enumerate() {
        let value = if tail != 0 && i + 1 == src.len() { word & ((1 << tail) - 1) } else { word };
        dst[i] |= value << shift;
        if shift != 0 {
            dst[i + 1] |= value >> (64 - shift);
        }
    }
}

#[cfg(feature = "host-pg")]
pub(crate) fn cache_room(need: usize) -> Result<bool, SiftError> {
    let mut ok = false;
    unsafe { sift_pg_base::host_result!(crate::host::sift_rs_r3_cache_room(need, &mut ok)) }?;
    Ok(ok)
}

#[cfg(feature = "host-pg")]
pub(crate) fn cache_commit() -> Result<bool, SiftError> {
    let mut ok = false;
    unsafe { sift_pg_base::host_result!(crate::host::sift_rs_r3_cache_commit(&mut ok)) }?;
    Ok(ok)
}

#[cfg(feature = "host-pg")]
pub(crate) unsafe fn cache_adopt_in(cx: *mut HostMemCtx, parent: *mut HostMemCtx) -> Result<(), SiftError> {
    unsafe { sift_pg_base::host_result!(crate::host::sift_rs_r3_cache_adopt_in(cx, parent)) }
}

#[cfg(feature = "host-pg")]
#[inline]
pub fn corrupt_err(msg: impl Into<String>) -> SiftError {
    SiftError::corrupt_data(msg)
}

#[cfg(feature = "host-pg")]
pub use self::corrupt_err as corrupt_data_err;

#[cfg(feature = "host-pg")]
#[inline]
pub fn corrupt_other_err(msg: impl Into<String>) -> SiftError {
    SiftError::corrupt_other_data(msg)
}

#[cfg(feature = "host-pg")]
#[inline]
pub fn corrupt_index_err(msg: impl Into<String>, detail: impl Into<String>) -> SiftError {
    SiftError::corrupt_index(msg).with_detail(detail.into())
}

#[cfg(feature = "host-pg")]
#[inline]
pub fn limit_err(msg: impl Into<String>, detail: impl Into<String>, hint: impl Into<String>) -> SiftError {
    SiftError::limit(msg, hint).with_detail(detail.into())
}

#[cfg(feature = "host-pg")]
#[inline]
pub fn invalid_err(msg: impl Into<String>) -> SiftError {
    SiftError::invalid(msg)
}

#[cfg(feature = "host-pg")]
#[inline]
pub fn invariant_err(msg: impl Into<String>) -> SiftError {
    SiftError::invariant(msg)
}

#[cfg(feature = "host-pg")]
#[inline]
pub fn unsupported_err(msg: impl Into<String>, hint: impl Into<String>) -> SiftError {
    SiftError::unsupported(msg, hint)
}

#[cfg(feature = "host-pg")]
#[inline]
pub fn err_from_buf(st: SiftStatus, eb: &SiftErrBuf) -> SiftError {
    crate::guard::err_from_buf(st, eb)
}

#[cfg(feature = "host-pg")]
#[inline]
pub fn check_host_st(st: SiftStatus, eb: &SiftErrBuf) -> Result<(), SiftError> {
    if st == SiftStatus::Ok { Ok(()) } else { Err(err_from_buf(st, eb)) }
}

#[cfg(feature = "host-pg")]
fn check_pg_alloc_ptr(p: *mut u8, eb: &SiftErrBuf) -> Result<*mut u8, SiftError> {
    if p.is_null() {
        if eb.status == 0 {
            return Err(SiftError::oom("out of memory", String::new()));
        }
        return Err(err_from_buf(SiftStatus::from_u32(eb.status), eb));
    }
    Ok(p)
}

/// Allocates `bytes` in `cx` (or `CurrentMemoryContext` when null) via `sift_host_alloc`,
/// returning `*mut u8`.
///
/// # Safety
/// `cx` must be null or a valid PostgreSQL `MemoryContext`.
#[cfg(feature = "host-pg")]
pub unsafe fn pg_alloc_u8(cx: *mut HostMemCtx, bytes: usize, zero: bool) -> Result<*mut u8, SiftError> {
    // SAFETY: forwarded from caller.
    unsafe { pg_alloc_aligned(cx, bytes, 8, zero) }
}

/// Allocates `bytes` with `align` in `cx` (or `CurrentMemoryContext` when null)
/// via `sift_host_alloc`, never allowing a `longjmp` across Rust.
///
/// # Safety
/// `cx` must be null or a valid PostgreSQL `MemoryContext`.
#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn pg_alloc_aligned(
    cx: *mut HostMemCtx,
    bytes: usize,
    align: usize,
    zero: bool,
) -> Result<*mut u8, SiftError> {
    let mut eb = SiftErrBuf::default();
    // SAFETY: `cx` is null or valid `MemoryContext`; `eb` is a valid stack `SiftErrBuf`.
    let p = unsafe { crate::c::sift_host_alloc(cx, ptr::null_mut(), bytes.max(1), align, zero, &mut eb) };
    check_pg_alloc_ptr(p, &eb)
}

/// Reallocates a PostgreSQL palloc'd block via `sift_host_realloc`.
///
/// # Safety
/// `ptr_in` must be a valid pointer previously returned by PostgreSQL `palloc`/`MemoryContextAlloc`.
#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn pg_realloc(ptr_in: *mut u8, new_bytes: usize) -> Result<*mut u8, SiftError> {
    let mut eb = SiftErrBuf::default();
    // SAFETY: `ptr_in` is a valid PG allocation; `eb` is valid stack memory.
    let p = unsafe { crate::c::sift_host_realloc(ptr_in, ptr::null_mut(), new_bytes.max(1), &mut eb) };
    check_pg_alloc_ptr(p, &eb)
}

/// Frees a PostgreSQL `palloc` pointer when non-null via `sift_host_free`.
///
/// # Safety
/// `ptr` must be null or a valid pointer allocated by PG `palloc`/`MemoryContextAlloc`.
#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn pg_free<T>(ptr: *mut T) {
    if !ptr.is_null() {
        // SAFETY: forwarded to `pfree`.
        unsafe { crate::c::sift_host_free(ptr) };
    }
}

#[cfg(feature = "host-pg")]
#[inline]
fn huge_allocation_result(p: *mut u8, eb: &SiftErrBuf) -> Result<*mut u8, SiftError> {
    if p.is_null() {
        let st = if eb.status != 0 { SiftStatus::from_u32(eb.status) } else { SiftStatus::ErrOom };
        return Err(err_from_buf(st, eb));
    }
    Ok(p)
}

/// Allocates `bytes` in `cx` (or `CurrentMemoryContext` when null) via `sift_host_alloc_huge`.
///
/// # Safety
/// `cx` must be null or a valid PostgreSQL `MemoryContext`.
#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn alloc_huge_in(cx: *mut HostMemCtx, bytes: usize, zero: bool) -> Result<*mut u8, SiftError> {
    let mut eb = SiftErrBuf::default();
    // SAFETY: `sift_host_alloc_huge` wraps PG allocation in `SIFT_HOST_TRY`.
    let p = unsafe { sift_pg_agg_exec::sift_host_alloc_huge(cx, bytes.max(1), 0, zero, &mut eb) };
    huge_allocation_result(p, &eb)
}

/// Allocates in `cx` when `cur` is null, else grows `cur` via `sift_host_realloc_huge`.
///
/// # Safety
/// `cx` must be null or valid `MemoryContext`; `cur` must be null or a live PG allocation.
#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn regrow_huge_in(cx: *mut HostMemCtx, cur: *mut u8, bytes: usize) -> Result<*mut u8, SiftError> {
    if cur.is_null() {
        // SAFETY: forwarded from caller.
        return unsafe { alloc_huge_in(cx, bytes, false) };
    }
    let mut eb = SiftErrBuf::default();
    // SAFETY: `sift_host_realloc_huge` wraps `repalloc_huge` in `SIFT_HOST_TRY`.
    let p = unsafe { sift_pg_agg_exec::sift_host_realloc_huge(cur, bytes.max(1), &mut eb) };
    huge_allocation_result(p, &eb)
}

/// Creates a child PostgreSQL `AllocSetContext` under `parent` (or current context when null).
#[cfg(feature = "host-pg")]
pub fn allocset_create(parent: *mut HostMemCtx, name: &'static core::ffi::CStr) -> Result<*mut HostMemCtx, SiftError> {
    // SAFETY: creates a child AllocSet under `SIFT_HOST_TRY`.
    host_out(ptr::null_mut(), |output, err| unsafe {
        crate::col::pg_prim::sift_cpg_mcxt_create(parent, name.as_ptr(), false, output, err)
    })
}

/// Allocates `count` items of type `T` in `CurrentMemoryContext` via `pg_alloc_aligned`.
///
/// # Safety
/// Must be called on a PostgreSQL backend thread with an active `CurrentMemoryContext`.
#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn palloc_typed<T>(count: usize) -> Result<*mut T, SiftError> {
    // SAFETY: forwarded from caller.
    sift_pg_base::pg::mem::alloc_typed(count, false)
}

/// Allocates `count` zeroed items of type `T` in `CurrentMemoryContext` via `pg_alloc_aligned`.
///
/// # Safety
/// Must be called on a PostgreSQL backend thread with an active `CurrentMemoryContext`.
#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn palloc0_typed<T>(count: usize) -> Result<*mut T, SiftError> {
    // SAFETY: forwarded from caller.
    sift_pg_base::pg::mem::alloc_typed(count, true)
}

/// Allocates `count` items of type `T` in `cx` via `pg_alloc_aligned`.
///
/// # Safety
/// `cx` must be null or a valid PostgreSQL `MemoryContext`.
#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn alloc_in_typed<T>(cx: *mut HostMemCtx, count: usize) -> Result<*mut T, SiftError> {
    // SAFETY: `cx` is null or valid `MemoryContext`.
    sift_pg_base::pg::mem::alloc_typed_in(cx, count, false)
}

/// Allocates `count` zeroed items of type `T` in `cx` via `pg_alloc_aligned`.
///
/// # Safety
/// `cx` must be null or a valid PostgreSQL `MemoryContext`.
#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn alloc_zero_in_typed<T>(cx: *mut HostMemCtx, count: usize) -> Result<*mut T, SiftError> {
    // SAFETY: `cx` is null or valid `MemoryContext`.
    sift_pg_base::pg::mem::alloc_typed_in(cx, count, true)
}

pub use sift_abi::align::align8;

pub use sift_abi::align::align8_u64;

pub use sift_abi::xid::{xid_is_normal, xid_precedes, xid_precedes_or_equals};

/// Releases the pin and any content lock still held at drop.
#[cfg(feature = "host-pg")]
#[derive(Debug)]
pub struct LockedBuf {
    pub(crate) buf: i32,
    pub(crate) page: *mut u8,
    pub(crate) locked: bool,
}

#[cfg(feature = "host-pg")]
impl LockedBuf {
    #[inline]
    pub(crate) const fn new(buf: i32, page: *mut u8) -> Self {
        Self { buf, page, locked: true }
    }

    #[inline]
    pub(crate) const fn invalid() -> Self {
        Self::new(sift_abi::pg::INVALID_BUFFER, ptr::null_mut())
    }

    /// The page of the locked buffer.
    #[inline]
    pub(crate) fn bytes(&self) -> &sift_abi::bytes::PageBytes {
        assert!(self.locked);
        // SAFETY: the guard holds the pin and the content lock of a buffer, which maps one page.
        unsafe { &*crate::store::host::buf_page_info(self.buf).page.cast() }
    }

    #[inline]
    pub fn into_raw(mut self) -> (i32, *mut u8) {
        let out = (self.buf, self.page);
        self.buf = sift_abi::pg::INVALID_BUFFER;
        out
    }
}

#[cfg(feature = "host-pg")]
impl Drop for LockedBuf {
    #[inline]
    fn drop(&mut self) {
        if self.buf != sift_abi::pg::INVALID_BUFFER {
            if self.locked {
                unsafe { crate::pg::buf::unlock_release_buffer(self.buf) };
            } else {
                unsafe { sift_pg_sys::pg::ReleaseBuffer(self.buf) };
            }
        }
    }
}

#[inline]
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn row_mask<'a>(words: *mut u64, rows: usize) -> Result<RowMask<'a>, SiftError> {
    // SAFETY: the caller passes a mask of `mask_words(rows)` words, or null.
    let words = unsafe { crate::guard::opt_slice_mut(words, mask_words(rows)) };
    RowMask::new(words, rows).ok_or_else(|| SiftError::invariant("short row mask"))
}
pub unsafe fn bit_test(bits: *const u64, i: u32) -> bool {
    !bits.is_null() && unsafe { (*bits.add((i >> 6) as usize) >> (i & 63)) & 1 != 0 }
}

#[inline]
pub unsafe fn bit_set(bits: *mut u64, i: u32) {
    unsafe { *bits.add((i >> 6) as usize) |= 1u64 << (i & 63) }
}

#[inline]
pub unsafe fn bit_clear(bits: *mut u64, i: u32) {
    unsafe { *bits.add((i >> 6) as usize) &= !(1u64 << (i & 63)) }
}

#[inline]
pub const fn key_to_tid(key: u64) -> crate::abi::CItemPointerData {
    crate::abi::CItemPointerData::new((key >> 16) as u32, key as u16)
}

#[inline]
pub const fn tid_to_key(tid: &crate::abi::CItemPointerData) -> u64 {
    let blk = (tid.bi_hi as u64) << 16 | (tid.bi_lo as u64);
    (blk << 16) | (tid.ip_posid as u64)
}

#[cfg(feature = "host-pg")]
#[inline]
pub const fn zero_si() -> crate::table::col::gorder::StringInfoDataC {
    crate::table::col::gorder::StringInfoDataC { data: ptr::null_mut(), len: 0, maxlen: 0, cursor: 0 }
}

#[cfg(feature = "host-pg")]
#[inline]
pub fn status_from_u32(v: u32) -> SiftStatus {
    match v {
        0 => SiftStatus::Ok,
        1 => SiftStatus::ErrCorruptData,
        2 => SiftStatus::ErrCorruptIndex,
        3 => SiftStatus::ErrLimit,
        4 => SiftStatus::ErrInvalidParam,
        5 => SiftStatus::ErrUnsupported,
        6 => SiftStatus::ErrOom,
        7 => SiftStatus::ErrCanceled,
        _ => SiftStatus::ErrHostPropagate,
    }
}

#[cfg(feature = "host-pg")]
pub(crate) use sift_pg_base::guard::host_out;

#[cfg(feature = "host-pg")]
pub(crate) fn put_row<const N: usize>(
    rsi: *mut sift_pg_base::sys::pg::ReturnSetInfo,
    vals: [usize; N],
    nulls: [bool; N],
) -> Result<(), SiftError> {
    unsafe { sift_pg_base::host_result!(crate::col::pg_prim::sift_cpg_srf_put(rsi, vals.as_ptr(), nulls.as_ptr())) }
}

#[cfg(feature = "host-pg")]
pub(crate) unsafe fn cstr_ptr_datum(s: *const core::ffi::c_char) -> Result<usize, SiftError> {
    let bytes = unsafe { sift_pg_base::cstr::cstr_bytes(s) };
    host_out(0usize, |output, err| unsafe {
        crate::col::pg_prim::sift_cpg_cstr_to_text(s, bytes.len() as core::ffi::c_int, output, err)
    })
}

#[cfg(feature = "host-pg")]
pub(crate) fn init_zero<T: sift_pg_base::zero::FromZeros>(slot: &mut core::mem::MaybeUninit<T>) -> &mut T {
    let dst = slot.as_mut_ptr();
    // SAFETY: the slot is exclusive and FromZeros guarantees a valid in-place value.
    unsafe {
        sift_pg_base::zero::zero_slice(dst, 1);
        &mut *dst
    }
}
