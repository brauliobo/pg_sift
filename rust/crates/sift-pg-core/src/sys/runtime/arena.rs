//! Portable C-ABI FFI runtime for `src/core/par/portable.h` (replaces `src/core/par/arena.c`).
//!
//! All bump-arena allocation, scope chain walking, and `SiftErr` translation run in Rust.
//! Irreducible C leaves (`_Thread_local sift_scope`, variadic `sift_throw`, `_longjmp`,
//! `MemoryContextAllocAligned(..., MCXT_ALLOC_HUGE)`, and `ereport`) live in
//! `src/host_pg/core_util_pg.c` (shared with SQLite/MariaDB via `sqlite/host/core_util_host.c`).

use core::ffi::{CStr, c_char, c_void};
use core::fmt::Write as _;
use core::ptr;

use sift_abi::{HostBufFile, HostMemCtx, HostRel, SiftErrBuf, SiftStatus};

pub use crate::abi::consts::SIFT_ERR_ARENA_FULL;
use crate::c_host::{sift_host_alloc, sift_host_free};
use crate::sys::runtime::shm_par::{CShmArena, CShmErr, arena_alloc_raw, arena_alloc0_raw};

pub use crate::abi::consts::SIFT_ARENA_ALIGN;

pub const SIFT_ERR_CORRUPT: u32 = 1;
pub const SIFT_ERR_UNSUPPORTED: u32 = 2;
pub const SIFT_ERR_RANGE: u32 = 3;
pub const SIFT_ERR_INVALID_PARAM: u32 = 4;
pub const SIFT_ERR_LIMIT: u32 = 5;

/// C-ABI mirror of `SiftScope` in `src/core/par/portable.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScope {
    pub arena: *mut CShmArena,
    pub err: *mut CShmErr,
    pub prev: *mut CSiftScope,
    pub jmp: *mut c_void,
}

pub(crate) type McxtResetCb = unsafe extern "C" fn(*mut c_void);

unsafe extern "C" {
    pub fn sift_util_scope_get() -> *mut CSiftScope;
    pub fn sift_util_scope_longjmp(sc: *mut CSiftScope) -> !;
    pub fn sift_util_current_mcxt() -> *mut HostMemCtx;
    pub(crate) fn sift_util_alloc_huge_aligned(
        cx: *mut c_void,
        bytes: usize,
        align: usize,
        err: *mut SiftErrBuf,
    ) -> *mut c_void;
    pub fn sift_util_mcxt_register_cb(
        cx: *mut HostMemCtx,
        func: McxtResetCb,
        arg: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_util_spool_arena_data_off() -> usize;
    pub(crate) fn sift_util_spool_arena_next_off() -> usize;
    pub(crate) fn sift_util_spool_spin_init(lock: *mut c_void);
    pub(crate) fn sift_util_spool_spin_acquire(lock: *mut c_void);
    pub(crate) fn sift_util_spool_spin_release(lock: *mut c_void);
    pub(crate) fn sift_util_buffile_create(
        context: *mut HostMemCtx,
        fs: *mut c_void,
        name: *const c_char,
        out: *mut *mut HostBufFile,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_util_buffile_open(
        fs: *mut c_void,
        name: *const c_char,
        out: *mut *mut HostBufFile,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_util_buffile_export(
        file: *mut HostBufFile,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_util_buffile_delete(
        fs: *mut c_void,
        name: *const c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_util_raise(rel: *mut HostRel, st: SiftStatus, err: *const SiftErrBuf) -> !;
}

/// Fixed-capacity stack byte writer so error formatting never allocates on the heap
/// (guaranteeing zero live `Drop` locals before `sift_util_raise` / `sift_util_scope_longjmp`).
#[derive(Debug)]
pub struct StackFmt<const N: usize> {
    buf: [u8; N],
    len: usize,
}

impl<const N: usize> Default for StackFmt<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> StackFmt<N> {
    #[inline]
    pub const fn new() -> Self {
        Self {
            buf: [0u8; N],
            len: 0,
        }
    }

    #[inline]
    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
    }

    #[inline]
    pub(crate) fn copy_into(&self, dst: &mut [u8]) -> usize {
        if dst.is_empty() {
            return 0;
        }
        let n = self.len.min(dst.len() - 1);
        dst[..n].copy_from_slice(&self.buf[..n]);
        dst[n] = 0;
        n
    }
}

impl<const N: usize> core::fmt::Write for StackFmt<N> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let cap = N.saturating_sub(1);
        let avail = cap.saturating_sub(self.len);
        let take = s.len().min(avail);
        if take > 0 {
            self.buf[self.len..self.len + take].copy_from_slice(&s.as_bytes()[..take]);
            self.len += take;
            self.buf[self.len] = 0;
        }
        Ok(())
    }
}

#[inline]
pub fn copy_cbytes(dst: &mut [u8], src: &[u8]) -> u32 {
    if dst.is_empty() {
        return 0;
    }
    let mut end = 0usize;
    let limit = src.len().min(dst.len() - 1);
    while end < limit && src[end] != 0 {
        dst[end] = src[end];
        end += 1;
    }
    dst[end] = 0;
    end as u32
}

/// # Safety
/// `a` must point to a live `CShmArena`.
#[inline]
pub unsafe fn arena_bump(a: *mut CShmArena, n: usize, align: usize) -> *mut u8 {
    // SAFETY: reuses canonical bump allocator in `core_runtime::shm_par`.
    unsafe { arena_alloc_raw(a, n, align) }
}

/// # Safety
/// `a` must point to a live `CShmArena`.
#[inline]
pub unsafe fn arena_bump_zero(a: *mut CShmArena, n: usize, align: usize) -> *mut u8 {
    // SAFETY: reuses canonical zeroing bump allocator in `core_runtime::shm_par`.
    unsafe { arena_alloc0_raw(a, n, align) }
}

/// # Safety
/// `err` must be writable and `a` must point to a live `CShmArena`.
#[inline]
pub unsafe fn fill_arena_full(err: *mut CShmErr, a: *const CShmArena, n: usize) {
    // SAFETY: caller passes valid `err` and `a`.
    unsafe {
        let arena = &*a;
        let rem = arena.cap.saturating_sub(arena.used);
        ptr::write_bytes(err, 0, 1);
        (*err).code = SIFT_ERR_ARENA_FULL;
        (*err).arg0 = n.min(u32::MAX as usize) as u32;
        (*err).arg1 = rem.min(u32::MAX as usize) as u32;
        (*err).hint = ptr::null();
        let mut fmt = StackFmt::<96>::new();
        let _ = write!(
            fmt,
            "sift: the scratch arena of {} bytes is full",
            arena.cap
        );
        fmt.copy_into(&mut (*err).msg);
    }
}

#[inline]
unsafe fn scoped_alloc_impl(
    sc: *mut CSiftScope,
    n: usize,
    align: usize,
    zero: bool,
) -> *mut c_void {
    // SAFETY: `sc` is non-null and its `arena` and `err` are valid for the scope lifetime.
    let p = unsafe {
        if zero {
            arena_bump_zero((*sc).arena, n, align)
        } else {
            arena_bump((*sc).arena, n, align)
        }
    };
    if p.is_null() {
        // SAFETY: populates `sc.err` with zero live `Drop` locals, then unwinds to `SIFT_ARENA_TRY`.
        unsafe {
            fill_arena_full((*sc).err, (*sc).arena, n);
            sift_util_scope_longjmp(sc);
        }
    }
    p.cast()
}

#[inline]
unsafe fn host_alloc_or_raise(n: usize, align: usize, zero: bool) -> *mut c_void {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_host_alloc` runs inside `SIFT_HOST_TRY` and never longjmps.
    let p = unsafe { sift_host_alloc(ptr::null_mut(), ptr::null_mut(), n, align, zero, &mut eb) };
    if p.is_null() {
        let st = SiftStatus::from_u32(eb.status);
        let eff = if st.is_ok() { SiftStatus::ErrOom } else { st };
        // SAFETY: zero live `Drop` locals; `sift_util_raise` diverges.
        unsafe { sift_util_raise(ptr::null_mut(), eff, &eb) };
    }
    p
}

/// Allocates a `SiftArena` header and its `cap`-byte 64-byte-aligned slab in `cx`.
///
/// # Safety
/// `cx` must be null or a valid host `MemoryContext`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_arena_create(cx: *mut c_void, cap: usize) -> *mut CShmArena {
    let mut eb = SiftErrBuf::zeroed();
    let Some(total) = SIFT_ARENA_ALIGN.checked_add(cap) else {
        eb.set(SiftStatus::ErrOom, "arena allocation size overflow", "", "");
        // SAFETY: zero live `Drop` locals; `sift_util_raise` diverges.
        unsafe { sift_util_raise(ptr::null_mut(), SiftStatus::ErrOom, &eb) };
    };
    // SAFETY: `sift_util_alloc_huge_aligned` uses `UTIL_TRY` and never longjmps.
    let slab = unsafe { sift_util_alloc_huge_aligned(cx, total, SIFT_ARENA_ALIGN, &mut eb) };
    if slab.is_null() {
        let st = SiftStatus::from_u32(eb.status);
        let eff = if st.is_ok() { SiftStatus::ErrOom } else { st };
        // SAFETY: zero live `Drop` locals; `sift_util_raise` diverges.
        unsafe { sift_util_raise(ptr::null_mut(), eff, &eb) };
    }
    let a = slab.cast::<CShmArena>();
    // SAFETY: `slab` is 64-byte aligned and holds `SIFT_ARENA_ALIGN + cap` writable bytes.
    unsafe {
        (*a).base = slab.cast::<u8>().add(SIFT_ARENA_ALIGN);
        (*a).cap = cap;
        (*a).used = 0;
        (*a).high_water = 0;
    }
    a
}

/// # Safety
/// `align` must be a non-zero power of two.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_alloc_aligned(n: usize, align: usize) -> *mut c_void {
    // SAFETY: reads thread-local scope pointer.
    let sc = unsafe { sift_util_scope_get() };
    if sc.is_null() {
        // SAFETY: backend path with zero live `Drop` locals.
        unsafe { host_alloc_or_raise(n, align, false) }
    } else {
        // SAFETY: worker scope path with zero live `Drop` locals.
        unsafe { scoped_alloc_impl(sc, n, align, false) }
    }
}

/// # Safety
/// Must be called with a valid host memory context or active `SiftScope`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_alloc(n: usize) -> *mut c_void {
    // SAFETY: reads thread-local scope pointer.
    let sc = unsafe { sift_util_scope_get() };
    if sc.is_null() {
        // SAFETY: backend path with zero live `Drop` locals.
        unsafe { host_alloc_or_raise(n, 0, false) }
    } else {
        // SAFETY: worker scope path with zero live `Drop` locals.
        unsafe { scoped_alloc_impl(sc, n, SIFT_ARENA_ALIGN, false) }
    }
}

/// # Safety
/// Must be called with a valid host memory context or active `SiftScope`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_alloc0(n: usize) -> *mut c_void {
    // SAFETY: reads thread-local scope pointer.
    let sc = unsafe { sift_util_scope_get() };
    if sc.is_null() {
        // SAFETY: backend path with zero live `Drop` locals.
        unsafe { host_alloc_or_raise(n, 0, true) }
    } else {
        // SAFETY: worker scope path with zero live `Drop` locals.
        unsafe { scoped_alloc_impl(sc, n, SIFT_ARENA_ALIGN, true) }
    }
}

/// # Safety
/// `p` must be a pointer returned by `sift_alloc*` or `palloc*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_free(p: *mut c_void) {
    let addr = p as usize;
    // SAFETY: walks thread-local scope chain; arena pointers (including end pointer) are no-ops.
    let mut sc = unsafe { sift_util_scope_get() };
    while !sc.is_null() {
        // SAFETY: `sc` and `(*sc).arena` are valid while the scope is active.
        unsafe {
            let a = &*(*sc).arena;
            let base = a.base as usize;
            if addr >= base && addr <= base.wrapping_add(a.cap) {
                return;
            }
            sc = (*sc).prev;
        }
    }
    // SAFETY: `p` is not owned by any active scope arena; release via host `pfree`.
    unsafe { sift_host_free(p) };
}

/// Re-raises a worker `SiftErr` on the backend.
///
/// # Safety
/// `rel` must be null or a valid `Relation`; `err` must point to a valid `SiftErr`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_err_rethrow(rel: *mut HostRel, err: *const CShmErr) -> ! {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: caller guarantees `err` is valid.
    let e = unsafe { &*err };
    let st = match e.code {
        SIFT_ERR_CORRUPT => {
            eb.msg_len = copy_cbytes(&mut eb.msg, &e.msg);
            SiftStatus::ErrCorruptData
        }
        SIFT_ERR_UNSUPPORTED => {
            eb.msg_len = copy_cbytes(&mut eb.msg, &e.msg);
            if !e.hint.is_null() {
                // SAFETY: `e.hint` is a NUL-terminated string literal when non-null.
                let hs = unsafe { CStr::from_ptr(e.hint) }.to_bytes();
                eb.hint_len = copy_cbytes(&mut eb.hint, hs);
            }
            SiftStatus::ErrUnsupported
        }
        SIFT_ERR_RANGE => {
            eb.msg_len = copy_cbytes(&mut eb.msg, &e.msg);
            SiftStatus::ErrRange
        }
        SIFT_ERR_INVALID_PARAM => {
            eb.msg_len = copy_cbytes(&mut eb.msg, &e.msg);
            SiftStatus::ErrInvalidParam
        }
        SIFT_ERR_LIMIT => {
            eb.msg_len = copy_cbytes(&mut eb.msg, &e.msg);
            if !e.hint.is_null() {
                // SAFETY: `e.hint` is a NUL-terminated string literal when non-null.
                let hs = unsafe { CStr::from_ptr(e.hint) }.to_bytes();
                eb.hint_len = copy_cbytes(&mut eb.hint, hs);
            }
            SiftStatus::ErrLimit
        }
        other => {
            let mut fmt = StackFmt::<512>::new();
            let raw_msg = CStr::from_bytes_until_nul(&e.msg)
                .ok()
                .and_then(|c| c.to_str().ok())
                .unwrap_or("");
            let _ = write!(
                fmt,
                "sift: the worker error {} is not an error of the statement: {}",
                other as i32, raw_msg
            );
            eb.msg_len = fmt.copy_into(&mut eb.msg) as u32;
            SiftStatus::ErrInvariant
        }
    };
    eb.status = st as u32;
    // SAFETY: zero live `Drop` locals; `sift_util_raise` diverges.
    unsafe { sift_util_raise(rel, st, &eb) };
}
