//! Shared Format 1 error constructors, PostgreSQL memory allocation wrappers,
//! and common utility helpers.

#[cfg(feature = "host-pg")]
use core::ptr;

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
        let value = if tail != 0 && i + 1 == src.len() {
            word & ((1 << tail) - 1)
        } else {
            word
        };
        dst[i] |= value << shift;
        if shift != 0 {
            dst[i + 1] |= value >> (64 - shift);
        }
    }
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
pub fn limit_err(
    msg: impl Into<String>,
    detail: impl Into<String>,
    hint: impl Into<String>,
) -> SiftError {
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
    if st == SiftStatus::Ok {
        Ok(())
    } else {
        Err(err_from_buf(st, eb))
    }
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
pub unsafe fn pg_alloc_u8(
    cx: *mut HostMemCtx,
    bytes: usize,
    zero: bool,
) -> Result<*mut u8, SiftError> {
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
    let p = unsafe {
        crate::c::sift_host_alloc(cx, ptr::null_mut(), bytes.max(1), align, zero, &mut eb)
    };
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
    let p =
        unsafe { crate::c::sift_host_realloc(ptr_in, ptr::null_mut(), new_bytes.max(1), &mut eb) };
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
        let st = if eb.status != 0 {
            SiftStatus::from_u32(eb.status)
        } else {
            SiftStatus::ErrOom
        };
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
pub unsafe fn alloc_huge_in(
    cx: *mut HostMemCtx,
    bytes: usize,
    zero: bool,
) -> Result<*mut u8, SiftError> {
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
pub unsafe fn regrow_huge_in(
    cx: *mut HostMemCtx,
    cur: *mut u8,
    bytes: usize,
) -> Result<*mut u8, SiftError> {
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
pub fn allocset_create(
    parent: *mut HostMemCtx,
    name: &'static core::ffi::CStr,
) -> Result<*mut HostMemCtx, SiftError> {
    // SAFETY: creates a child AllocSet under `SIFT_HOST_TRY`.
    host_out(ptr::null_mut(), |output, err| unsafe {
        crate::abi::ws::allocset_create(parent, name.as_ptr(), output, err)
    })
}

/// Allocates `count` items of type `T` via `scan::palloc_try`.
///
/// # Safety
/// `err` must be a valid writable `SiftErrBuf`.
#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn palloc_typed<T>(count: usize, err: &mut SiftErrBuf) -> Result<*mut T, SiftStatus> {
    let mut raw = ptr::null_mut();
    // SAFETY: allocates `count * size_of::<T>()` bytes under `SIFT_HOST_TRY`.
    let st = unsafe { crate::scan::palloc_try(count * core::mem::size_of::<T>(), &mut raw, err) };
    if st == SiftStatus::Ok {
        Ok(raw.cast::<T>())
    } else {
        Err(st)
    }
}

/// Allocates `count` zeroed items of type `T` via `scan::palloc0_try`.
///
/// # Safety
/// `err` must be a valid writable `SiftErrBuf`.
#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn palloc0_typed<T>(count: usize, err: &mut SiftErrBuf) -> Result<*mut T, SiftStatus> {
    let mut raw = ptr::null_mut();
    // SAFETY: allocates `count * size_of::<T>()` zeroed bytes under `SIFT_HOST_TRY`.
    let st = unsafe { crate::scan::palloc0_try(count * core::mem::size_of::<T>(), &mut raw, err) };
    if st == SiftStatus::Ok {
        Ok(raw.cast::<T>())
    } else {
        Err(st)
    }
}

/// Allocates `count` items of type `T` in `cx` via `scan::alloc_in_try`.
///
/// # Safety
/// `cx` and `err` must be valid.
#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn alloc_in_typed<T>(
    cx: *mut HostMemCtx,
    count: usize,
    err: &mut SiftErrBuf,
) -> Result<*mut T, SiftStatus> {
    let mut raw = ptr::null_mut();
    // SAFETY: allocates `count * size_of::<T>()` bytes in `cx` under `SIFT_HOST_TRY`.
    let st =
        unsafe { crate::scan::alloc_in_try(cx, count * core::mem::size_of::<T>(), &mut raw, err) };
    if st == SiftStatus::Ok {
        Ok(raw.cast::<T>())
    } else {
        Err(st)
    }
}

/// Allocates `count` zeroed items of type `T` in `cx` via `scan::alloc_zero_in_try`.
///
/// # Safety
/// `cx` and `err` must be valid.
#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn alloc_zero_in_typed<T>(
    cx: *mut HostMemCtx,
    count: usize,
    err: &mut SiftErrBuf,
) -> Result<*mut T, SiftStatus> {
    let mut raw = ptr::null_mut();
    // SAFETY: allocates `count * size_of::<T>()` zeroed bytes in `cx` under `SIFT_HOST_TRY`.
    let st = unsafe {
        crate::scan::alloc_zero_in_try(cx, count * core::mem::size_of::<T>(), &mut raw, err)
    };
    if st == SiftStatus::Ok {
        Ok(raw.cast::<T>())
    } else {
        Err(st)
    }
}

pub use sift_abi::align::align8;

pub use sift_abi::align::align8_u64;

pub use sift_abi::xid::{xid_is_normal, xid_precedes, xid_precedes_or_equals};

/// RAII guard for a pinned and locked PostgreSQL buffer.
/// Calls `UnlockReleaseBuffer` on drop unless released via `into_raw`.
#[cfg(feature = "host-pg")]
pub(crate) struct LockedBuf {
    pub buf: i32,
    pub page: *mut u8,
}

#[cfg(feature = "host-pg")]
impl LockedBuf {
    #[inline]
    pub const fn new(buf: i32, page: *mut u8) -> Self {
        Self { buf, page }
    }

    #[inline]
    pub const fn invalid() -> Self {
        Self {
            buf: sift_abi::pg::INVALID_BUFFER,
            page: ptr::null_mut(),
        }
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
            unsafe { crate::pg::buf::unlock_release_buffer(self.buf) };
        }
    }
}

#[inline]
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
pub(crate) fn eb_msg(eb: &SiftErrBuf) -> &str {
    let n = (eb.msg_len as usize).min(eb.msg.len());
    core::str::from_utf8(&eb.msg[..n]).unwrap_or("")
}

#[cfg(feature = "host-pg")]
#[inline]
pub const fn zero_si() -> crate::table::col::gorder::StringInfoDataC {
    crate::table::col::gorder::StringInfoDataC {
        data: ptr::null_mut(),
        len: 0,
        maxlen: 0,
        cursor: 0,
    }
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
    rsi: *mut sift_abi::handles::ReturnSetInfo,
    vals: [usize; N],
    nulls: [bool; N],
) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::host_result!(crate::col::pg_prim::sift_cpg_srf_put(
            rsi,
            vals.as_ptr(),
            nulls.as_ptr()
        ))
    }
}

#[cfg(feature = "host-pg")]
pub(crate) unsafe fn cstr_ptr_datum(s: *const core::ffi::c_char) -> Result<usize, SiftError> {
    let bytes = unsafe { core::ffi::CStr::from_ptr(s) }.to_bytes();
    host_out(0usize, |output, err| unsafe {
        crate::col::pg_prim::sift_cpg_cstr_to_text(s, bytes.len() as core::ffi::c_int, output, err)
    })
}
