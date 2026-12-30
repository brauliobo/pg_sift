pub(crate) use crate::dispatch::io::{
    pg_lz4_bound, pg_lz4_compress, pg_lz4_decompress, pg_lz4_supported, pg_spool_close,
    spool_budget, spool_export, spool_open, spool_pool, spool_read, spool_rewind, spool_seek,
    spool_shared, spool_shared_named, spool_write,
};
pub(crate) use crate::dispatch::{
    bm25_raise, pg_alloc, pg_alloc_aligned, pg_check_interrupts, pg_check_stack, pg_mcxt_create,
    pg_mcxt_current, pg_mcxt_delete, pg_mcxt_reset, pg_mem_sample, pg_pfree, pg_raise_err,
    rs_register_drop, sift_bm25_repalloc as pg_repalloc, sift_codec_corrupt,
};
use core::ffi::{c_char, c_int, c_void};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
pub(crate) use sift_pg_base::guard::{call_host, host_out};
#[cold]
#[inline(never)]
pub(crate) fn raise_sift_err(e: SiftError) -> ! {
    let mut eb = SiftErrBuf::default();
    let st = e.status();
    e.write_to_buf(&mut eb);
    drop(e);
    unsafe { pg_raise_err(st, &eb) }
}
#[inline]
pub(crate) fn unwrap_or_raise<T>(res: Result<T, SiftError>) -> T {
    match res {
        Ok(v) => v,
        Err(e) => raise_sift_err(e),
    }
}
#[inline]
pub(crate) unsafe fn pg_alloc_res<T>(
    cx: *mut HostMemCtx,
    bytes: usize,
    zero: bool,
    huge: bool,
) -> Result<*mut T, SiftError> {
    host_out(core::ptr::null_mut(), |out, eb| unsafe {
        pg_alloc(cx, bytes, zero, huge, out, eb)
    })
    .map(|p| p.cast())
}
#[inline]
pub(crate) unsafe fn alloc_typed<T>(
    cx: *mut HostMemCtx,
    count: usize,
    zero: bool,
    huge: bool,
) -> Result<*mut T, SiftError> {
    unsafe { pg_alloc_res(cx, count * core::mem::size_of::<T>(), zero, huge) }
}
#[inline]
pub(crate) unsafe fn alloc_aligned<T>(
    cx: *mut HostMemCtx,
    count: usize,
    align: usize,
    zero: bool,
) -> Result<*mut T, SiftError> {
    let bytes = count * core::mem::size_of::<T>();
    host_out(core::ptr::null_mut(), |out, eb| unsafe {
        pg_alloc_aligned(cx, bytes, align, zero, out, eb)
    })
    .map(|p| p.cast())
}
#[inline]
pub(crate) unsafe fn repalloc_res<T>(
    ptr: *mut T,
    bytes: usize,
    huge: bool,
) -> Result<*mut T, SiftError> {
    host_out(core::ptr::null_mut(), |out, eb| unsafe {
        pg_repalloc(ptr.cast(), bytes, huge, out, eb)
    })
    .map(|p| p.cast())
}
#[inline]
pub(crate) unsafe fn mcxt_create(
    parent: *mut HostMemCtx,
    name: &'static core::ffi::CStr,
    small: bool,
) -> Result<*mut HostMemCtx, SiftError> {
    host_out(core::ptr::null_mut(), |out, eb| unsafe {
        pg_mcxt_create(parent, name.as_ptr(), small, out, eb)
    })
}
#[inline]
pub(crate) unsafe fn alloc_cur_pair<T>(
    cx: *mut HostMemCtx,
    buf_bytes: usize,
    align: usize,
) -> Result<(*mut T, *mut u8), SiftError> {
    unsafe {
        let raw = alloc_typed::<T>(cx, 1, true, false)?;
        let buf = alloc_aligned::<u8>(cx, buf_bytes, align, false)?;
        Ok((raw, buf))
    }
}
#[inline]
pub(crate) unsafe fn res_to_status(res: Result<(), SiftError>, err: *mut SiftErrBuf) -> SiftStatus {
    match res {
        Ok(()) => SiftStatus::Ok,
        Err(e) => unsafe { sift_pg_base::guard::write_error(err, &e) },
    }
}
#[inline]
pub(crate) unsafe fn res_out_to_status<T>(
    res: Result<T, SiftError>,
    out: *mut T,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match res {
        Ok(v) => {
            unsafe { *out = v };
            SiftStatus::Ok
        }
        Err(e) => unsafe { sift_pg_base::guard::write_error(err, &e) },
    }
}
#[inline]
pub(crate) fn check_interrupts_err() -> Result<(), SiftError> {
    unsafe {
        if crate::c::sift_host_interrupt_pending() {
            call_host(|eb| pg_check_interrupts(eb))?;
        }
    }
    Ok(())
}
#[inline]
pub(crate) fn check_stack_err() -> Result<(), SiftError> {
    call_host(|eb| unsafe { pg_check_stack(eb) })
}
#[inline]
pub(crate) unsafe fn host_grow_typed<T>(
    cx: *mut HostMemCtx,
    ptr: &mut *mut T,
    cap: &mut c_int,
    min_cap: c_int,
    huge: bool,
) -> Result<(), SiftError> {
    let Some(ncap) = (*cap)
        .checked_mul(2)
        .map(|v| v.max(min_cap))
        .filter(|&v| v > 0)
    else {
        return Err(SiftError::oom("host_grow_typed capacity overflow", "reduce array size"));
    };
    let Some(bytes) = (ncap as usize).checked_mul(core::mem::size_of::<T>()) else {
        return Err(SiftError::oom("host_grow_typed byte size overflow", "reduce array size"));
    };
    let nb = unsafe {
        if ptr.is_null() {
            pg_alloc_res::<T>(cx, bytes, false, huge)?
        } else {
            repalloc_res(*ptr, bytes, huge)?
        }
    };
    *ptr = nb;
    *cap = ncap;
    Ok(())
}
#[inline]
pub(crate) unsafe fn host_ensure_aligned_buf(
    cx: *mut HostMemCtx,
    buf: &mut *mut u8,
    cap: &mut usize,
    need: usize,
    min_cap: usize,
    align: usize,
) -> Result<(), SiftError> {
    if *cap >= need {
        return Ok(());
    }
    let new_cap = need.max(min_cap);
    unsafe {
        let nb = alloc_aligned::<u8>(cx, new_cap, align, false)?;
        if !buf.is_null() {
            pg_pfree(*buf);
        }
        *buf = nb;
        *cap = new_cap;
    }
    Ok(())
}
#[inline]
pub(crate) unsafe fn host_mcxt_create_checked(
    parent: *mut HostMemCtx,
    name: &'static core::ffi::CStr,
    small: bool,
) -> *mut HostMemCtx {
    unwrap_or_raise(unsafe { mcxt_create(parent, name, small) })
}
#[inline]
pub(crate) unsafe fn host_alloc_arr_checked<T>(
    mcxt: *mut HostMemCtx,
    count: usize,
    zero: bool,
    huge: bool,
) -> *mut T {
    unwrap_or_raise(unsafe { alloc_typed::<T>(mcxt, count.max(1), zero, huge) })
}
#[inline]
pub(crate) unsafe fn host_alloc_zero_checked<T>(mcxt: *mut HostMemCtx) -> *mut T {
    unwrap_or_raise(unsafe { alloc_typed::<T>(mcxt, 1, true, false) })
}
#[inline]
pub(crate) unsafe fn host_in_temp_mcxt<R>(
    name: &'static core::ffi::CStr,
    small: bool,
    f: impl FnOnce(*mut c_void, &mut SiftErrBuf) -> R,
) -> R {
    unsafe {
        let cxt = host_mcxt_create_checked(pg_mcxt_current(), name, small);
        let mut eb = SiftErrBuf::default();
        let _old_mcxt = crate::dispatch::PgMcxtGuard::switch(cxt);
        let res = f(cxt.cast(), &mut eb);
        drop(_old_mcxt);
        pg_mcxt_delete(cxt);
        res
    }
}
pub(crate) struct DictVisitU8Wrap {
    pub cb: unsafe extern "C" fn(*mut c_void, *const u8, c_int, *const crate::SiftTermInfo) -> bool,
    pub arg: *mut c_void,
}
pub(crate) unsafe extern "C" fn dict_visit_u8_tramp(
    ctx: *mut c_void,
    term: *const c_char,
    len: c_int,
    info: *const crate::SiftTermInfo,
) -> bool {
    let w = ctx.cast::<DictVisitU8Wrap>();
    unsafe { ((*w).cb)((*w).arg, term.cast::<u8>(), len, info) }
}
pub(crate) fn set_err(err: *mut SiftErrBuf, st: SiftStatus, msg: &str) -> SiftStatus {
    if !err.is_null() {
        unsafe {
            (*err).status = st as u32;
            (*err).arg0 = 0;
            (*err).arg1 = 0;
            let bytes = msg.as_bytes();
            let n = bytes.len().min((*err).msg.len().saturating_sub(1));
            sift_pg_base::guard::copy_opt(bytes.as_ptr(), (*err).msg.as_mut_ptr(), n);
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
