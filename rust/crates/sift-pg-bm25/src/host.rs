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
use crate::status::status_ok;
use core::ffi::{c_char, c_int, c_void};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
pub(crate) use sift_pg_base::guard::{call_host, host_out};
#[cold]
#[inline(never)]
pub(crate) fn raise_sift_err(e: sift_host::SiftError) -> ! {
    let mut eb = SiftErrBuf::default();
    let st = e.status();
    e.write_to_buf(&mut eb);
    drop(e);
    unsafe { pg_raise_err(st, &eb) }
}
#[inline]
pub(crate) fn unwrap_or_raise<T>(res: Result<T, sift_host::SiftError>) -> T {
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
) -> Result<*mut T, sift_host::SiftError> {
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
) -> Result<*mut T, sift_host::SiftError> {
    unsafe { pg_alloc_res(cx, count * core::mem::size_of::<T>(), zero, huge) }
}
#[inline]
pub(crate) unsafe fn alloc_aligned<T>(
    cx: *mut HostMemCtx,
    count: usize,
    align: usize,
    zero: bool,
) -> Result<*mut T, sift_host::SiftError> {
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
) -> Result<*mut T, sift_host::SiftError> {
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
) -> Result<*mut HostMemCtx, sift_host::SiftError> {
    host_out(core::ptr::null_mut(), |out, eb| unsafe {
        pg_mcxt_create(parent, name.as_ptr(), small, out, eb)
    })
}
#[inline]
pub(crate) unsafe fn alloc_cur_pair<T>(
    cx: *mut HostMemCtx,
    buf_bytes: usize,
    align: usize,
) -> Result<(*mut T, *mut u8), sift_host::SiftError> {
    unsafe {
        let raw = alloc_typed::<T>(cx, 1, true, false)?;
        let buf = alloc_aligned::<u8>(cx, buf_bytes, align, false)?;
        Ok((raw, buf))
    }
}
#[inline]
pub(crate) unsafe fn res_to_status(
    res: Result<(), sift_host::SiftError>,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match res {
        Ok(()) => SiftStatus::Ok,
        Err(e) => unsafe { sift_pg_base::guard::write_error(err, &e) },
    }
}
#[inline]
pub(crate) unsafe fn res_val_to_status<T>(
    res: Result<T, sift_host::SiftError>,
    err: *mut SiftErrBuf,
) -> Result<T, SiftStatus> {
    match res {
        Ok(v) => Ok(v),
        Err(e) => Err(unsafe { sift_pg_base::guard::write_error(err, &e) }),
    }
}
#[inline]
pub(crate) fn call_res<T>(
    f: impl FnOnce(&mut SiftErrBuf) -> Result<T, SiftStatus>,
) -> Result<T, sift_host::SiftError> {
    let mut out: Option<T> = None;
    call_host(|eb| match f(eb) {
        Ok(v) => {
            out = Some(v);
            SiftStatus::Ok
        }
        Err(st) => st,
    })?;
    out.ok_or_else(|| sift_host::SiftError::invariant("call_res completed without output"))
}
#[inline]
pub(crate) fn check_interrupts(err: *mut SiftErrBuf) -> Result<(), SiftStatus> {
    unsafe {
        if crate::c::sift_host_interrupt_pending() {
            status_ok(pg_check_interrupts(err))?;
        }
    }
    Ok(())
}
#[inline]
pub(crate) fn check_interrupts_err() -> Result<(), sift_host::SiftError> {
    call_res(|eb| check_interrupts(eb))
}
#[inline]
fn finish_typed_alloc<T>(
    count: usize,
    alloc: impl FnOnce(usize, *mut *mut c_void) -> SiftStatus,
) -> Result<*mut T, SiftStatus> {
    let Some(bytes) = count.checked_mul(core::mem::size_of::<T>()) else {
        return Err(SiftStatus::ErrOom);
    };
    let mut raw = core::ptr::null_mut();
    let st = alloc(bytes, &raw mut raw);
    if st == SiftStatus::Ok {
        Ok(raw.cast::<T>())
    } else {
        Err(st)
    }
}
#[inline]
pub(crate) unsafe fn host_alloc_typed<T>(
    cx: *mut HostMemCtx,
    count: usize,
    zero: bool,
    huge: bool,
    err: *mut SiftErrBuf,
) -> Result<*mut T, SiftStatus> {
    finish_typed_alloc(count, |bytes, raw| unsafe {
        pg_alloc(cx, bytes, zero, huge, raw, err)
    })
}
#[inline]
pub(crate) unsafe fn host_alloc_aligned_typed<T>(
    cx: *mut HostMemCtx,
    count: usize,
    align: usize,
    zero: bool,
    err: *mut SiftErrBuf,
) -> Result<*mut T, SiftStatus> {
    finish_typed_alloc(count, |bytes, raw| unsafe {
        pg_alloc_aligned(cx, bytes, align, zero, raw, err)
    })
}
#[inline]
pub(crate) unsafe fn host_grow_typed<T>(
    cx: *mut HostMemCtx,
    ptr: &mut *mut T,
    cap: &mut c_int,
    min_cap: c_int,
    huge: bool,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let Some(ncap) = (*cap)
        .checked_mul(2)
        .map(|v| v.max(min_cap))
        .filter(|&v| v > 0)
    else {
        return Err(SiftStatus::ErrOom);
    };
    let Some(bytes) = (ncap as usize).checked_mul(core::mem::size_of::<T>()) else {
        return Err(SiftStatus::ErrOom);
    };
    let mut nb = core::ptr::null_mut();
    status_ok(unsafe {
        if ptr.is_null() {
            pg_alloc(cx, bytes, false, huge, &raw mut nb, err)
        } else {
            pg_repalloc((*ptr).cast(), bytes, huge, &raw mut nb, err)
        }
    })?;
    *ptr = nb.cast();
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
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    if *cap >= need {
        return Ok(());
    }
    let new_cap = need.max(min_cap);
    unsafe {
        let nb = host_alloc_aligned_typed::<u8>(cx, new_cap, align, false, err)?;
        if !buf.is_null() {
            pg_pfree(*buf);
        }
        *buf = nb;
        *cap = new_cap;
    }
    Ok(())
}
#[inline]
pub(crate) unsafe fn host_mcxt_create(
    parent: *mut HostMemCtx,
    name: &'static core::ffi::CStr,
    small: bool,
    err: *mut SiftErrBuf,
) -> Result<*mut HostMemCtx, SiftStatus> {
    let mut cx = core::ptr::null_mut();
    let st = unsafe { pg_mcxt_create(parent, name.as_ptr(), small, &raw mut cx, err) };
    if st == SiftStatus::Ok {
        Ok(cx)
    } else {
        Err(st)
    }
}
#[inline]
pub(crate) unsafe fn host_mcxt_create_checked(
    parent: *mut HostMemCtx,
    name: &'static core::ffi::CStr,
    small: bool,
) -> *mut HostMemCtx {
    unsafe {
        let mut cx = core::ptr::null_mut();
        let mut eb = SiftErrBuf::default();
        let st = pg_mcxt_create(parent, name.as_ptr(), small, &mut cx, &mut eb);
        if st != SiftStatus::Ok {
            pg_raise_err(st, &eb);
        }
        cx
    }
}
#[inline]
pub(crate) unsafe fn host_alloc_arr_checked<T>(
    mcxt: *mut HostMemCtx,
    count: usize,
    zero: bool,
    huge: bool,
) -> *mut T {
    unsafe {
        let mut raw = core::ptr::null_mut();
        let mut eb = SiftErrBuf::default();
        let bytes = count.max(1) * core::mem::size_of::<T>();
        let st = pg_alloc(mcxt, bytes, zero, huge, &mut raw, &mut eb);
        if st != SiftStatus::Ok {
            pg_raise_err(st, &eb);
        }
        raw.cast::<T>()
    }
}
#[inline]
pub(crate) unsafe fn host_alloc_zero_checked<T>(mcxt: *mut HostMemCtx) -> *mut T {
    unsafe {
        let mut raw = core::ptr::null_mut();
        let mut eb = SiftErrBuf::default();
        let st = pg_alloc(
            mcxt,
            core::mem::size_of::<T>(),
            true,
            false,
            &mut raw,
            &mut eb,
        );
        if st != SiftStatus::Ok {
            pg_raise_err(st, &eb);
        }
        raw.cast::<T>()
    }
}
#[inline]
pub(crate) unsafe fn host_alloc_cur_pair<T>(
    cx: *mut HostMemCtx,
    buf_bytes: usize,
    align: usize,
    eb: *mut SiftErrBuf,
) -> Result<(*mut T, *mut u8), SiftStatus> {
    unsafe {
        let mut raw = core::ptr::null_mut();
        let st1 = pg_alloc(cx, core::mem::size_of::<T>(), true, false, &mut raw, eb);
        st1.into_result()?;
        let mut buf = core::ptr::null_mut();
        let st2 = pg_alloc_aligned(cx, buf_bytes, align, false, &mut buf, eb);
        st2.into_result()?;
        Ok((raw.cast::<T>(), buf.cast::<u8>()))
    }
}
#[inline]
pub(crate) unsafe fn host_in_temp_mcxt<R>(
    name: &'static core::ffi::CStr,
    small: bool,
    f: impl FnOnce(*mut c_void, &mut SiftErrBuf) -> R,
) -> R {
    unsafe {
        let mut eb = SiftErrBuf::default();
        let mut cxt = core::ptr::null_mut();
        let st = pg_mcxt_create(pg_mcxt_current(), name.as_ptr(), small, &mut cxt, &mut eb);
        if st != SiftStatus::Ok {
            pg_raise_err(st, &eb);
        }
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
