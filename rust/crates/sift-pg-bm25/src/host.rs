pub(crate) use crate::dispatch::io::{
    pg_lz4_bound, pg_lz4_compress, pg_lz4_decompress, pg_lz4_supported, pg_spool_close, spool_budget, spool_export,
    spool_open, spool_pool, spool_read, spool_rewind, spool_seek, spool_shared, spool_shared_named, spool_write,
};
pub(crate) use crate::dispatch::{
    bm25_raise, pg_alloc, pg_alloc_aligned, pg_check_interrupts, pg_check_stack, pg_mcxt_create, pg_mcxt_current,
    pg_mcxt_delete, pg_mcxt_reset, pg_mem_sample, pg_pfree, pg_raise_err, rs_register_drop, rs_register_drop_handle,
    sift_bm25_repalloc as pg_repalloc, sift_codec_corrupt,
};
use core::ffi::{c_int, c_void};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
pub(crate) use sift_pg_base::guard::{call_host, host_out};
pub(crate) use sift_pg_base::pg::mem::context_ptr;
use sift_pg_base::pg::mem::{checked_array_bytes, palloc_as};
#[cold]
#[inline(never)]
pub(crate) fn raise_sift_err(e: SiftError) -> ! {
    let mut eb = SiftErrBuf::default();
    let st = sift_pg_base::guard::write_to(&mut eb, &e);
    drop(e);
    unsafe { pg_raise_err(st, &eb) }
}
#[inline]
pub(crate) fn unwrap_or_raise<T, E: Into<SiftError>>(res: Result<T, E>) -> T {
    res.unwrap_or_else(|e| raise_sift_err(e.into()))
}
#[inline]
pub(crate) unsafe fn pg_alloc_res<T>(
    cx: Option<&HostMemCtx>,
    bytes: usize,
    zero: bool,
    huge: bool,
) -> Result<*mut T, SiftError> {
    host_out(core::ptr::null_mut(), |out, eb| unsafe { pg_alloc(context_ptr(cx), bytes, zero, huge, out, eb) })
        .map(palloc_as)
}
#[inline]
pub(crate) unsafe fn alloc_typed<T>(
    cx: Option<&HostMemCtx>,
    count: usize,
    zero: bool,
    huge: bool,
) -> Result<*mut T, SiftError> {
    unsafe { pg_alloc_res(cx, checked_array_bytes::<T>(count)?, zero, huge) }
}
#[inline]
pub(crate) unsafe fn alloc_aligned<T>(
    cx: Option<&HostMemCtx>,
    count: usize,
    align: usize,
    zero: bool,
) -> Result<*mut T, SiftError> {
    let bytes = checked_array_bytes::<T>(count)?;
    host_out(core::ptr::null_mut(), |out, eb| unsafe { pg_alloc_aligned(context_ptr(cx), bytes, align, zero, out, eb) })
        .map(|p| p.cast())
}
#[inline]
pub(crate) unsafe fn repalloc_res<T>(ptr: *mut T, bytes: usize, huge: bool) -> Result<*mut T, SiftError> {
    host_out(core::ptr::null_mut(), |out, eb| unsafe { pg_repalloc(ptr.cast(), bytes, huge, out, eb) })
        .map(|p| p.cast())
}
#[inline]
pub(crate) unsafe fn mcxt_create(
    parent: Option<&HostMemCtx>,
    name: &'static core::ffi::CStr,
    small: bool,
) -> Result<*mut HostMemCtx, SiftError> {
    host_out(core::ptr::null_mut(), |out, eb| unsafe {
        pg_mcxt_create(context_ptr(parent), name.as_ptr(), small, out, eb)
    })
}
#[inline]
pub(crate) unsafe fn alloc_cur_pair<T>(
    cx: Option<&HostMemCtx>,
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
pub(crate) unsafe fn res_out_to_status<T>(res: Result<T, SiftError>, out: *mut T, err: *mut SiftErrBuf) -> SiftStatus {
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
    cx: Option<&HostMemCtx>,
    ptr: &mut *mut T,
    cap: &mut c_int,
    min_cap: c_int,
    huge: bool,
) -> Result<(), SiftError> {
    let Some(ncap) = (*cap).checked_mul(2).map(|v| v.max(min_cap)).filter(|&v| v > 0) else {
        return Err(SiftError::oom("host_grow_typed capacity overflow", "reduce array size"));
    };
    let Some(bytes) = (ncap as usize).checked_mul(core::mem::size_of::<T>()) else {
        return Err(SiftError::oom("host_grow_typed byte size overflow", "reduce array size"));
    };
    let nb = unsafe {
        if ptr.is_null() { pg_alloc_res::<T>(cx, bytes, false, huge)? } else { repalloc_res(*ptr, bytes, huge)? }
    };
    *ptr = nb;
    *cap = ncap;
    Ok(())
}
#[inline]
pub(crate) unsafe fn host_ensure_aligned_buf(
    cx: Option<&HostMemCtx>,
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
    parent: Option<&HostMemCtx>,
    name: &'static core::ffi::CStr,
    small: bool,
) -> *mut HostMemCtx {
    unwrap_or_raise(unsafe { mcxt_create(parent, name, small) })
}
#[inline]
pub(crate) unsafe fn host_alloc_arr_checked<T>(
    mcxt: Option<&HostMemCtx>,
    count: usize,
    zero: bool,
    huge: bool,
) -> *mut T {
    unwrap_or_raise(unsafe { alloc_typed::<T>(mcxt, count.max(1), zero, huge) })
}
#[inline]
pub(crate) unsafe fn host_alloc_zero_checked<T>(mcxt: Option<&HostMemCtx>) -> *mut T {
    unwrap_or_raise(unsafe { alloc_typed::<T>(mcxt, 1, true, false) })
}
#[inline]
pub(crate) unsafe fn host_in_temp_mcxt<R>(
    name: &'static core::ffi::CStr,
    small: bool,
    f: impl FnOnce(&HostMemCtx) -> R,
) -> R {
    unsafe {
        let cxt = host_mcxt_create_checked(pg_mcxt_current().as_ref(), name, small);
        let _old_mcxt = crate::dispatch::PgMcxtGuard::switch(cxt);
        let res = f(&*cxt);
        drop(_old_mcxt);
        pg_mcxt_delete(cxt);
        res
    }
}
/// Runs `f`, turning an error PostgreSQL raises inside it into an `Err`.
#[inline]
pub(crate) fn guarded<T>(mut f: impl FnMut() -> Result<T, SiftError>) -> Result<T, SiftError> {
    // SAFETY: `f` runs once on this stack frame and its captures outlive the call.
    unsafe { crate::dispatch::host_try(&mut f) }?
}
/// Moves `value` into a box that `mcxt` drops when it is reset or deleted.
pub(crate) unsafe fn own_box<T>(mcxt: Option<&HostMemCtx>, value: T) -> Result<*mut T, SiftError> {
    // SAFETY: the caller keeps the contract of `own_box_early`.
    Ok(unsafe { own_box_early(mcxt, value) }?.0)
}
/// `own_box` for a value that can end before `mcxt`: `rs_drop_handle_now` drops it through the second pointer.
pub(crate) unsafe fn own_box_early<T>(mcxt: Option<&HostMemCtx>, value: T) -> Result<(*mut T, *mut c_void), SiftError> {
    unsafe extern "C" fn drop_box<T>(p: *mut c_void) {
        // SAFETY: `p` came from `Box::into_raw` below and the context runs this once.
        sift_pg_base::ffi_catch_or!((), unsafe { sift_pg_base::guard::drop_raw_box(p.cast::<T>()) });
    }
    let raw = Box::into_raw(Box::new(value));
    // SAFETY: the caller passes a live context; on failure the box was not registered and is still ours.
    let handle = unsafe {
        guarded(|| Ok(rs_register_drop_handle(context_ptr(mcxt), raw.cast(), drop_box::<T>)))
            .inspect_err(|_| sift_pg_base::guard::drop_raw_box(raw))?
    };
    Ok((raw, handle))
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn ffi_input<T, U>(ptr: *const T) -> *mut U {
    ptr.cast::<U>().cast_mut()
}
