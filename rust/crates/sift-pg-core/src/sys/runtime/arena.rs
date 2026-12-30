pub use crate::abi::consts::{SIFT_ARENA_ALIGN, SIFT_ERR_ARENA_FULL};
use crate::c::{sift_host_alloc, sift_host_free};
use crate::sys::runtime::shm_par::{CShmArena, CShmErr, arena_alloc_raw, arena_alloc0_raw};
use core::ffi::{CStr, c_char, c_void};
use core::fmt::Write as _;
use core::ptr;
use sift_abi::{HostBufFile, HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
pub const SIFT_ERR_CORRUPT: u32 = 1;
pub const SIFT_ERR_UNSUPPORTED: u32 = 2;
pub const SIFT_ERR_RANGE: u32 = 3;
pub const SIFT_ERR_INVALID_PARAM: u32 = 4;
pub const SIFT_ERR_LIMIT: u32 = 5;
/// C-ABI mirror of `SiftScope` in `src/core/sift.h`.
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
        cx: *mut sift_abi::HostMemCtx,
        bytes: usize,
        align: usize,
        err: *mut SiftErrBuf,
    ) -> *mut u8;
    pub(crate) fn sift_util_spool_arena_data_off() -> usize;
    pub(crate) fn sift_util_spool_arena_next_off() -> usize;
    pub(crate) fn sift_util_spool_spin_init(lock: *mut sift_abi::handles::SiftSpoolArena);
    pub(crate) fn sift_util_spool_spin_acquire(lock: *mut sift_abi::handles::SiftSpoolArena);
    pub(crate) fn sift_util_spool_spin_release(lock: *mut sift_abi::handles::SiftSpoolArena);
    pub fn sift_util_raise(rel: *mut HostRel, st: SiftStatus, err: *const SiftErrBuf) -> !;
}
sift_pg_base::pg_status! {
    pub fn sift_util_mcxt_register_cb(cx: *mut HostMemCtx, func: McxtResetCb, arg: *mut c_void);
    pub(crate) fn sift_util_buffile_create(context: *mut HostMemCtx, fs: *mut sift_abi::handles::FileSet, name: *const c_char, out: *mut *mut HostBufFile);
    pub(crate) fn sift_util_buffile_open(fs: *mut sift_abi::handles::FileSet, name: *const c_char, out: *mut *mut HostBufFile);
    pub(crate) fn sift_util_buffile_export(file: *mut HostBufFile);
    pub(crate) fn sift_util_buffile_delete(fs: *mut sift_abi::handles::FileSet, name: *const c_char);
}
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
    let limit = src.len().min(dst.len() - 1);
    let end = src[..limit].iter().position(|&b| b == 0).unwrap_or(limit);
    dst[..end].copy_from_slice(&src[..end]);
    dst[end] = 0;
    end as u32
}
#[inline]
pub unsafe fn arena_bump(a: *mut CShmArena, n: usize, align: usize) -> *mut u8 {
    unsafe { arena_alloc_raw(&mut *a, n, align) }
}
#[inline]
pub unsafe fn arena_bump_zero(a: *mut CShmArena, n: usize, align: usize) -> *mut u8 {
    unsafe { arena_alloc0_raw(a, n, align) }
}
#[inline]
pub unsafe fn fill_arena_full(err: *mut CShmErr, arena: &CShmArena, n: usize) {
    unsafe {
        let rem = arena.cap.saturating_sub(arena.used);
        let e = &mut *err;
        *e = sift_pg_base::zero::FromZeros::new_zeroed();
        e.code = SIFT_ERR_ARENA_FULL;
        e.arg0 = n.min(u32::MAX as usize) as u32;
        e.arg1 = rem.min(u32::MAX as usize) as u32;
        e.hint = ptr::null();
        let mut fmt = StackFmt::<96>::new();
        let _ = write!(
            fmt,
            "sift: the scratch arena of {} bytes is full",
            arena.cap
        );
        fmt.copy_into(&mut e.msg);
    }
}
#[inline]
unsafe fn scoped_alloc_impl(sc: *mut CSiftScope, n: usize, align: usize, zero: bool) -> *mut u8 {
    unsafe {
        let scope = &*sc;
        let p = if zero {
            arena_bump_zero(scope.arena, n, align)
        } else {
            arena_bump(scope.arena, n, align)
        };
        if p.is_null() {
            fill_arena_full(scope.err, &*scope.arena, n);
            sift_util_scope_longjmp(sc);
        }
        p.cast()
    }
}
#[inline]
fn host_alloc_or_raise(n: usize, align: usize, zero: bool) -> *mut u8 {
    unsafe {
        let mut eb = SiftErrBuf::default();
        let p = sift_host_alloc(ptr::null_mut(), ptr::null_mut(), n, align, zero, &mut eb);
        if p.is_null() {
            let st = SiftStatus::from_u32(eb.status);
            let eff = if st.is_ok() { SiftStatus::ErrOom } else { st };
            sift_util_raise(ptr::null_mut(), eff, &eb);
        }
        p
    }
}
pub unsafe extern "C" fn sift_arena_create(
    cx: *mut sift_abi::HostMemCtx,
    cap: usize,
) -> *mut CShmArena {
    unsafe {
        let mut eb = SiftErrBuf::default();
        let Some(total) = SIFT_ARENA_ALIGN.checked_add(cap) else {
            eb.set(SiftStatus::ErrOom, "arena allocation size overflow", "", "");
            sift_util_raise(ptr::null_mut(), SiftStatus::ErrOom, &eb);
        };
        let slab = sift_util_alloc_huge_aligned(cx, total, SIFT_ARENA_ALIGN, &mut eb);
        if slab.is_null() {
            let st = SiftStatus::from_u32(eb.status);
            let eff = if st.is_ok() { SiftStatus::ErrOom } else { st };
            sift_util_raise(ptr::null_mut(), eff, &eb);
        }
        let a = slab.cast::<CShmArena>();
        let arena = &mut *a;
        arena.base = slab.cast::<u8>().add(SIFT_ARENA_ALIGN);
        arena.cap = cap;
        arena.used = 0;
        arena.high_water = 0;
        a
    }
}
pub unsafe extern "C" fn sift_alloc_aligned(n: usize, align: usize) -> *mut u8 {
    unsafe {
        let sc = sift_util_scope_get();
        if sc.is_null() {
            host_alloc_or_raise(n, align, false)
        } else {
            scoped_alloc_impl(sc, n, align, false)
        }
    }
}
pub unsafe extern "C" fn sift_alloc(n: usize) -> *mut u8 {
    unsafe {
        let sc = sift_util_scope_get();
        if sc.is_null() {
            host_alloc_or_raise(n, 0, false)
        } else {
            scoped_alloc_impl(sc, n, SIFT_ARENA_ALIGN, false)
        }
    }
}
pub unsafe extern "C" fn sift_alloc0(n: usize) -> *mut u8 {
    unsafe {
        let sc = sift_util_scope_get();
        if sc.is_null() {
            host_alloc_or_raise(n, 0, true)
        } else {
            scoped_alloc_impl(sc, n, SIFT_ARENA_ALIGN, true)
        }
    }
}
pub unsafe extern "C" fn sift_free(p: *mut c_void) {
    unsafe {
        let addr = p as usize;
        let mut sc = sift_util_scope_get();
        while !sc.is_null() {
            let scope = &*sc;
            let a = &*scope.arena;
            let base = a.base as usize;
            if addr >= base && addr <= base.wrapping_add(a.cap) {
                return;
            }
            sc = scope.prev;
        }
        sift_host_free(p);
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_err_rethrow(rel: *mut HostRel, err: *const CShmErr) -> ! {
    unsafe {
        let mut eb = SiftErrBuf::default();
        let e = &*err;
        let st = match e.code {
            SIFT_ERR_CORRUPT => {
                eb.msg_len = copy_cbytes(&mut eb.msg, &e.msg);
                SiftStatus::ErrCorruptData
            }
            SIFT_ERR_UNSUPPORTED => {
                eb.msg_len = copy_cbytes(&mut eb.msg, &e.msg);
                if !e.hint.is_null() {
                    let hs = CStr::from_ptr(e.hint).to_bytes();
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
                    let hs = CStr::from_ptr(e.hint).to_bytes();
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
        sift_util_raise(rel, st, &eb);
    }
}
