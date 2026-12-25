//! Portable zero-longjmp C host callbacks used by `r3_bm25_ffi` across PG, SQLite, and MariaDB.

use crate::r3_bm25_ffi::status::status_ok;
use core::ffi::{c_char, c_int, c_void};
use sift_abi::{SiftErrBuf, SiftStatus};

pub(crate) use crate::r3_bm25_ffi::host_ops::io_ops::{
    r3_host_lz4_bound, r3_host_lz4_compress, r3_host_lz4_decompress, r3_host_lz4_supported,
    r3_host_spool_budget, r3_host_spool_close, r3_host_spool_len, r3_host_spool_read,
    r3_host_spool_rewind, r3_host_spool_seek, r3_host_spool_write,
};
pub(crate) use crate::r3_bm25_ffi::host_ops::{
    bm25_raise, r3_host_alloc, r3_host_alloc_aligned, r3_host_check_interrupts,
    r3_host_check_stack, r3_host_mcxt_create, r3_host_mcxt_current, r3_host_mcxt_delete,
    r3_host_mcxt_reset, r3_host_mcxt_switch, r3_host_mem_sample, r3_host_pfree, r3_host_repalloc,
    r3_raise_err, rs_register_drop, sift_codec_corrupt,
};

/// Checks for query cancellation / interrupts using the fast atomic check first.
#[inline]
pub(crate) fn check_interrupts(err: *mut SiftErrBuf) -> Result<(), SiftStatus> {
    // SAFETY: `sift_host_interrupt_pending` is a lock-free volatile read;
    // `r3_host_check_interrupts` wraps `CHECK_FOR_INTERRUPTS()` in `R3_TRY`.
    unsafe {
        if crate::c_host::sift_host_interrupt_pending() {
            status_ok(r3_host_check_interrupts(err))?;
        }
    }
    Ok(())
}

/// Allocates `count` items of `T` in `cx` via `r3_host_alloc`.
///
#[inline]
fn finish_typed_alloc<T>(
    count: usize,
    alloc: impl FnOnce(usize, *mut *mut c_void) -> SiftStatus,
) -> Result<*mut T, SiftStatus> {
    let mut raw: *mut c_void = core::ptr::null_mut();
    let st = alloc(count * core::mem::size_of::<T>(), &raw mut raw);
    if st == SiftStatus::Ok {
        Ok(raw.cast::<T>())
    } else {
        Err(st)
    }
}

/// # Safety
/// `cx` and `err` must be valid.
#[inline]
pub(crate) unsafe fn host_alloc_typed<T>(
    cx: *mut c_void,
    count: usize,
    zero: bool,
    huge: bool,
    err: *mut SiftErrBuf,
) -> Result<*mut T, SiftStatus> {
    finish_typed_alloc(count, |bytes, raw| {
        // SAFETY: delegates to `r3_host_alloc`.
        unsafe { r3_host_alloc(cx, bytes, zero, huge, raw, err) }
    })
}

/// Allocates `count` aligned items of `T` in `cx` via `r3_host_alloc_aligned`.
///
/// # Safety
/// `cx` and `err` must be valid.
#[inline]
pub(crate) unsafe fn host_alloc_aligned_typed<T>(
    cx: *mut c_void,
    count: usize,
    align: usize,
    zero: bool,
    err: *mut SiftErrBuf,
) -> Result<*mut T, SiftStatus> {
    finish_typed_alloc(count, |bytes, raw| {
        // SAFETY: delegates to `r3_host_alloc_aligned`.
        unsafe { r3_host_alloc_aligned(cx, bytes, align, zero, raw, err) }
    })
}

/// Allocates or grows a typed array via `r3_host_alloc` / `r3_host_repalloc`.
///
/// # Safety
/// `cx`, `ptr`, and `err` must be valid.
#[inline]
pub(crate) unsafe fn host_grow_typed<T>(
    cx: *mut c_void,
    ptr: &mut *mut T,
    cap: &mut c_int,
    min_cap: c_int,
    huge: bool,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let ncap = (*cap * 2).max(min_cap);
    let bytes = (ncap as usize) * core::mem::size_of::<T>();
    let mut nb: *mut c_void = core::ptr::null_mut();
    // SAFETY: allocates or reallocates in `cx`.
    status_ok(unsafe {
        if ptr.is_null() {
            r3_host_alloc(cx, bytes, false, huge, &raw mut nb, err)
        } else {
            r3_host_repalloc((*ptr).cast(), bytes, huge, &raw mut nb, err)
        }
    })?;
    *ptr = nb.cast();
    *cap = ncap;
    Ok(())
}

/// Ensures an aligned byte buffer has at least `need` bytes (reallocating via alloc+free).
///
/// # Safety
/// `cx`, `buf`, and `err` must be valid.
#[inline]
pub(crate) unsafe fn host_ensure_aligned_buf(
    cx: *mut c_void,
    buf: &mut *mut u8,
    cap: &mut usize,
    need: usize,
    min_cap: usize,
    align: usize,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    if *cap >= need {
        return Ok(());
    }
    let new_cap = need.max(min_cap);
    // SAFETY: allocates replacement aligned buffer and frees old buffer if non-null.
    unsafe {
        let nb = host_alloc_aligned_typed::<u8>(cx, new_cap, align, false, err)?;
        if !buf.is_null() {
            r3_host_pfree((*buf).cast());
        }
        *buf = nb;
        *cap = new_cap;
    }
    Ok(())
}

/// Creates a host memory context via `r3_host_mcxt_create`.
///
/// # Safety
/// `parent` and `err` must be valid.
#[inline]
pub(crate) unsafe fn host_mcxt_create(
    parent: *mut c_void,
    name: &'static core::ffi::CStr,
    small: bool,
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    let mut cx: *mut c_void = core::ptr::null_mut();
    // SAFETY: delegates to `r3_host_mcxt_create`.
    let st = unsafe { r3_host_mcxt_create(parent, name.as_ptr(), small, &raw mut cx, err) };
    if st == SiftStatus::Ok {
        Ok(cx)
    } else {
        Err(st)
    }
}

/// Creates a host `MemoryContext`, raising via `r3_raise_err` on failure.
///
/// # Safety
/// `parent` must be valid; caller must hold zero live `Drop` locals.
#[inline]
pub(crate) unsafe fn host_mcxt_create_checked(
    parent: *mut c_void,
    name: &'static core::ffi::CStr,
    small: bool,
) -> *mut c_void {
    let mut cx: *mut c_void = core::ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to `r3_host_mcxt_create`.
    let st = unsafe { r3_host_mcxt_create(parent, name.as_ptr(), small, &mut cx, &mut eb) };
    if st != SiftStatus::Ok {
        // SAFETY: zero live `Drop` locals.
        unsafe { r3_raise_err(st, &eb) };
    }
    cx
}

/// Allocates an array of `count` elements of `T` in `mcxt`, raising via `r3_raise_err` on failure.
///
/// # Safety
/// `mcxt` must be valid; caller must hold zero live `Drop` locals.
#[inline]
pub(crate) unsafe fn host_alloc_arr_checked<T>(
    mcxt: *mut c_void,
    count: usize,
    zero: bool,
    huge: bool,
) -> *mut T {
    let mut raw: *mut c_void = core::ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    let bytes = count.max(1) * core::mem::size_of::<T>();
    // SAFETY: allocates array in `mcxt`.
    let st = unsafe { r3_host_alloc(mcxt, bytes, zero, huge, &mut raw, &mut eb) };
    if st != SiftStatus::Ok {
        // SAFETY: zero live `Drop` locals.
        unsafe { r3_raise_err(st, &eb) };
    }
    raw.cast::<T>()
}

/// Allocates one zeroed `T` in `mcxt`, raising via `r3_raise_err` on failure.
///
/// # Safety
/// `mcxt` must be valid; caller must hold zero live `Drop` locals.
#[inline]
pub(crate) unsafe fn host_alloc_zero_checked<T>(mcxt: *mut c_void) -> *mut T {
    let mut raw: *mut c_void = core::ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: allocates zeroed `T` in `mcxt`.
    let st = unsafe {
        r3_host_alloc(
            mcxt,
            core::mem::size_of::<T>(),
            true,
            false,
            &mut raw,
            &mut eb,
        )
    };
    if st != SiftStatus::Ok {
        // SAFETY: zero live `Drop` locals.
        unsafe { r3_raise_err(st, &eb) };
    }
    raw.cast::<T>()
}

/// Allocates one zeroed `T` and an aligned `buf_bytes` decode buffer in `cx`.
///
/// # Safety
/// `cx` and `eb` must be valid.
#[inline]
pub(crate) unsafe fn host_alloc_cur_pair<T>(
    cx: *mut c_void,
    buf_bytes: usize,
    align: usize,
    eb: *mut SiftErrBuf,
) -> Result<(*mut T, *mut u8), SiftStatus> {
    let mut raw: *mut c_void = core::ptr::null_mut();
    // SAFETY: allocates zeroed `T` and aligned buffer in `cx`.
    let st1 = unsafe { r3_host_alloc(cx, core::mem::size_of::<T>(), true, false, &mut raw, eb) };
    if st1 != SiftStatus::Ok {
        return Err(st1);
    }
    let mut buf: *mut c_void = core::ptr::null_mut();
    // SAFETY: allocates aligned decode buffer in `cx`.
    let st2 = unsafe { r3_host_alloc_aligned(cx, buf_bytes, align, false, &mut buf, eb) };
    if st2 != SiftStatus::Ok {
        return Err(st2);
    }
    Ok((raw.cast::<T>(), buf.cast::<u8>()))
}

/// Runs `f` inside a fresh temporary child `MemoryContext` of `CurrentMemoryContext`,
/// switching back and deleting the child context before returning.
///
/// # Safety
/// `f` must not unwind via `longjmp` without cleaning up its own Rust `Drop` values.
#[inline]
pub(crate) unsafe fn host_in_temp_mcxt<R>(
    name: &'static core::ffi::CStr,
    small: bool,
    f: impl FnOnce(*mut c_void, *mut SiftErrBuf) -> R,
) -> R {
    let mut eb = SiftErrBuf::zeroed();
    let mut cxt: *mut c_void = core::ptr::null_mut();
    // SAFETY: creates temporary context under `CurrentMemoryContext`.
    let st = unsafe {
        r3_host_mcxt_create(
            r3_host_mcxt_current(),
            name.as_ptr(),
            small,
            &mut cxt,
            &mut eb,
        )
    };
    if st != SiftStatus::Ok {
        // SAFETY: zero live `Drop` locals.
        unsafe { r3_raise_err(st, &eb) };
    }
    // SAFETY: switches into `cxt`, runs `f`, switches back, and deletes `cxt`.
    let old = unsafe { r3_host_mcxt_switch(cxt) };
    let res = f(cxt, &mut eb);
    // SAFETY: restores caller context and deletes `cxt`.
    unsafe {
        r3_host_mcxt_switch(old);
        r3_host_mcxt_delete(cxt);
    }
    res
}

/// Trampoline adapter from `*const u8` visitor callbacks to `*const c_char` `SiftDictVisitFn`.
pub(crate) struct DictVisitU8Wrap {
    pub cb: unsafe extern "C" fn(
        *mut c_void,
        *const u8,
        c_int,
        *const crate::flip1_bm25::SiftTermInfo,
    ) -> bool,
    pub arg: *mut c_void,
}

/// C-ABI callback adapter for `DictVisitU8Wrap`.
///
/// # Safety
/// `ctx` must point to a live `DictVisitU8Wrap`.
pub(crate) unsafe extern "C" fn dict_visit_u8_tramp(
    ctx: *mut c_void,
    term: *const c_char,
    len: c_int,
    info: *const crate::flip1_bm25::SiftTermInfo,
) -> bool {
    let w = ctx.cast::<DictVisitU8Wrap>();
    // SAFETY: invokes inner visitor callback with original `arg` and `*const u8`.
    unsafe { ((*w).cb)((*w).arg, term.cast::<u8>(), len, info) }
}

/// Writes an invariant/error message into `err` and returns `st`.
pub(crate) fn set_err(err: *mut SiftErrBuf, st: SiftStatus, msg: &str) -> SiftStatus {
    if !err.is_null() {
        // SAFETY: caller provides a writable `SiftErrBuf`.
        unsafe {
            (*err).status = st as u32;
            (*err).arg0 = 0;
            (*err).arg1 = 0;
            let bytes = msg.as_bytes();
            let n = bytes.len().min((*err).msg.len().saturating_sub(1));
            core::ptr::copy_nonoverlapping(bytes.as_ptr(), (*err).msg.as_mut_ptr().cast(), n);
            *(*err).msg.as_mut_ptr().add(n) = 0;
            (*err).msg_len = n as u32;
            (*err).detail_len = 0;
            *(*err).detail.as_mut_ptr() = 0;
            (*err).hint_len = 0;
            *(*err).hint.as_mut_ptr() = 0;
        }
    }
    st
}
