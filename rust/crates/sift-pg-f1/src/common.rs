//! Shared Format 1 error constructors, PostgreSQL memory allocation wrappers,
//! and common utility helpers.

#[cfg(feature = "host-pg")]
use crate::col::pg_prim::sift_cpg_srf_put;
#[cfg(feature = "host-pg")]
use core::ptr;
#[cfg(feature = "host-pg")]
use sift_abi::bits::RowMask;

#[cfg(feature = "host-pg")]
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
#[cfg(feature = "host-pg")]
use sift_host::SiftError;

#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn global_result(f: impl FnOnce() -> Result<(), SiftError>) {
    unsafe { sift_pg_base::pg::frame::global::result(f) }
}

#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn global_result_out<T>(default: T, f: impl FnOnce(&mut T) -> Result<(), SiftError>) -> T {
    unsafe { sift_pg_base::pg::frame::global::result_out(default, f) }
}

#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn rel_result(rel: Option<&sift_abi::HostRel>, f: impl FnOnce() -> Result<(), SiftError>) {
    unsafe { sift_pg_base::pg::frame::pg_result(rel.map_or(ptr::null_mut(), sift_abi::HostRel::as_ptr), f) }
}

#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn rel_result_out<T>(
    rel: Option<&sift_abi::HostRel>,
    default: T,
    f: impl FnOnce(&mut T) -> Result<(), SiftError>,
) -> T {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(rel.map_or(ptr::null_mut(), sift_abi::HostRel::as_ptr), default, f)
    }
}

#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn switch_mcxt(cx: &HostMemCtx) -> sift_pg_base::pg::PgMcxtGuard {
    unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx.as_ptr()) }
}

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
use core::mem::MaybeUninit;
#[cfg(feature = "host-pg")]
use sift_pg_base::pg::PgSlice;
#[cfg(feature = "host-pg")]
fn allocation_error(eb: &SiftErrBuf) -> SiftError {
    if eb.status == 0 {
        SiftError::oom("out of memory", String::new())
    } else {
        err_from_buf(SiftStatus::from_u32(eb.status), eb)
    }
}

/// Allocates `bytes` with `align` in `cx` (or `CurrentMemoryContext` when null)
/// via `sift_host_alloc`, never allowing a `longjmp` across Rust.
///
/// # Safety
/// `cx` must be null or a valid PostgreSQL `MemoryContext`.
#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn pg_alloc_aligned<'a>(
    cx: Option<&'a HostMemCtx>,
    bytes: usize,
    align: usize,
    zero: bool,
) -> Result<&'a mut [MaybeUninit<u8>], SiftError> {
    let mut eb = SiftErrBuf::default();
    // SAFETY: `cx` is null or valid `MemoryContext`; `eb` is a valid stack `SiftErrBuf`.
    let p = unsafe {
        crate::c::sift_host_alloc(
            cx.map_or(core::ptr::null_mut(), sift_abi::HostMemCtx::as_ptr),
            ptr::null_mut(),
            bytes.max(1),
            align,
            zero,
            &mut eb,
        )
    };
    unsafe { PgSlice::from_raw(ptr::slice_from_raw_parts_mut(p.cast(), bytes.max(1))) }
        .map(PgSlice::leak)
        .ok_or_else(|| allocation_error(&eb))
}

/// Reallocates a PostgreSQL palloc'd block via `sift_host_realloc`.
///
/// # Safety
/// `ptr_in` must be a valid pointer previously returned by PostgreSQL `palloc`/`MemoryContextAlloc`.
#[cfg(feature = "host-pg")]
#[inline]
pub fn pg_realloc<'a, T>(
    ptr_in: PgSlice<'a, MaybeUninit<T>>,
    new_bytes: usize,
) -> Result<PgSlice<'a, MaybeUninit<u8>>, SiftError> {
    let mut eb = SiftErrBuf::default();
    // SAFETY: `ptr_in` is a valid PG allocation; `eb` is valid stack memory.
    let p =
        unsafe { crate::c::sift_host_realloc(ptr_in.into_raw().cast(), ptr::null_mut(), new_bytes.max(1), &mut eb) };
    unsafe { PgSlice::from_raw(ptr::slice_from_raw_parts_mut(p.cast(), new_bytes.max(1))) }
        .ok_or_else(|| allocation_error(&eb))
}

/// Allocates `bytes` in `cx` (or `CurrentMemoryContext` when null) via `sift_host_alloc_huge`.
///
/// # Safety
/// `cx` must be null or a valid PostgreSQL `MemoryContext`.
#[cfg(feature = "host-pg")]
#[inline]
pub fn alloc_huge_in<'a>(
    cx: Option<&'a HostMemCtx>,
    bytes: usize,
    zero: bool,
) -> Result<PgSlice<'a, MaybeUninit<u8>>, SiftError> {
    let mut eb = SiftErrBuf::default();
    // SAFETY: `sift_host_alloc_huge` wraps PG allocation in `SIFT_HOST_TRY`.
    let p = unsafe {
        sift_pg_agg_exec::sift_host_alloc_huge(
            cx.map_or(core::ptr::null_mut(), sift_abi::HostMemCtx::as_ptr),
            bytes.max(1),
            0,
            zero,
            &mut eb,
        )
    };
    unsafe { PgSlice::from_raw(ptr::slice_from_raw_parts_mut(p.cast(), bytes.max(1))) }
        .ok_or_else(|| allocation_error(&eb))
}

/// Allocates in `cx` when `cur` is null, else grows `cur` via `sift_host_realloc_huge`.
///
/// # Safety
/// `cx` must be null or valid `MemoryContext`; `cur` must be null or a live PG allocation.
#[cfg(feature = "host-pg")]
#[inline]
pub fn regrow_huge_in<'a, T>(
    cx: Option<&'a HostMemCtx>,
    cur: Option<PgSlice<'a, T>>,
    bytes: usize,
) -> Result<PgSlice<'a, MaybeUninit<u8>>, SiftError> {
    let Some(cur) = cur else {
        // SAFETY: forwarded from caller.
        return alloc_huge_in(cx, bytes, false);
    };
    let mut eb = SiftErrBuf::default();
    // SAFETY: `sift_host_realloc_huge` wraps `repalloc_huge` in `SIFT_HOST_TRY`.
    let p = unsafe { sift_pg_agg_exec::sift_host_realloc_huge(cur.into_raw().cast(), bytes.max(1), &mut eb) };
    unsafe { PgSlice::from_raw(ptr::slice_from_raw_parts_mut(p.cast(), bytes.max(1))) }
        .ok_or_else(|| allocation_error(&eb))
}

/// Creates a child PostgreSQL `AllocSetContext` under `parent` (or current context when null).
#[cfg(feature = "host-pg")]
pub fn allocset_create<'p>(
    parent: Option<&'p HostMemCtx>,
    name: &'static core::ffi::CStr,
) -> Result<sift_pg_base::pg::PgMemCtx<'p>, SiftError> {
    // SAFETY: creates a child AllocSet under `SIFT_HOST_TRY`.
    let cx = host_out(ptr::null_mut(), |output, err| unsafe {
        crate::col::pg_prim::sift_cpg_mcxt_create(parent, name.as_ptr(), false, output, err)
    })?;
    unsafe { sift_pg_base::pg::PgMemCtx::from_owned(cx) }
        .ok_or_else(|| SiftError::invariant("memory context creation returned null"))
}

pub use sift_abi::align::align8;

pub use sift_abi::align::align8_u64;

pub use sift_abi::xid::{xid_is_normal, xid_precedes, xid_precedes_or_equals};

/// Releases the pin and any content lock still held at drop.
#[cfg(feature = "host-pg")]
#[derive(Debug)]
pub struct LockedBuf {
    pub(crate) buf: i32,
    pub(crate) locked: bool,
}

#[cfg(feature = "host-pg")]
impl LockedBuf {
    #[inline]
    pub(crate) const fn new(buf: i32) -> Self {
        Self { buf, locked: true }
    }

    #[inline]
    pub(crate) const fn invalid() -> Self {
        Self::new(sift_abi::pg::INVALID_BUFFER)
    }

    /// The buffer, which stays held.
    #[inline]
    pub fn buf(&self) -> i32 {
        self.buf
    }

    #[cfg(feature = "testing")]
    pub fn lock_exclusive(&mut self) -> Result<(), SiftError> {
        crate::store::host::try_lock_buf(self.buf, crate::store::host::PG_BUF_EXCL)?;
        self.locked = true;
        Ok(())
    }
    /// The page of the locked buffer.
    #[inline]
    pub fn bytes(&self) -> &sift_abi::bytes::PageBytes {
        assert!(self.locked);
        // SAFETY: the guard holds the pin and the content lock of a buffer, which maps one page.
        unsafe { crate::store::host::buf_page_info(self.buf).page.as_ref() }
    }

    #[inline]
    pub fn into_buffer(mut self) -> i32 {
        let out = self.buf;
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
pub(crate) fn row_mask(words: &mut [u64], rows: usize) -> Result<RowMask<'_>, SiftError> {
    RowMask::new(words, rows).ok_or_else(|| SiftError::invariant("short row mask"))
}
pub(crate) fn bit_test(bits: &[u64], i: u32) -> bool {
    !bits.is_empty() && sift_abi::bits::bit_test(bits, i as usize)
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
    rsi: &mut sift_pg_base::sys::pg::ReturnSetInfo,
    vals: [usize; N],
    nulls: [bool; N],
) -> Result<(), SiftError> {
    sift_cpg_srf_put(&*rsi, &vals, &nulls)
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
