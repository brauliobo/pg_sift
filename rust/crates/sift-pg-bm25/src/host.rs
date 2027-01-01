pub(crate) use crate::dispatch::io::{pg_lz4_bound, pg_lz4_compress, pg_lz4_decompress, pg_lz4_supported};
pub(crate) use crate::dispatch::{
    bm25_raise, pg_alloc, pg_alloc_aligned, pg_check_interrupts, pg_mcxt_create, pg_mcxt_current, pg_mcxt_delete,
    pg_mcxt_reset, pg_mem_sample, pg_pfree, pg_raise_err, rs_register_drop, rs_register_drop_handle,
    sift_bm25_repalloc as pg_repalloc, sift_codec_corrupt,
};
use core::ffi::{c_int, c_void};
use sift_abi::{HostMemCtx, SiftErrBuf};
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
    #[cfg(feature = "host-pg")]
    unsafe {
        crate::dispatch::host_try(|| sift_pg_sys::pg::check_stack_depth())
    }
    #[cfg(not(feature = "host-pg"))]
    unsafe {
        crate::dispatch::StackCheck {}.try_call()
    }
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
        let _old_mcxt = crate::dispatch::switch_context(cxt.as_ref());
        let res = f(&*cxt);
        drop(_old_mcxt);
        pg_mcxt_delete(cxt.as_ref());
        res
    }
}
/// Runs `f`, turning an error PostgreSQL raises inside it into an `Err`.
#[inline]
pub(crate) fn guarded<T>(mut f: impl FnMut() -> Result<T, SiftError>) -> Result<T, SiftError> {
    // SAFETY: `f` runs once on this stack frame and its captures outlive the call.
    unsafe { crate::dispatch::host_try(&mut f) }?
}
/// Borrow a value allocated in `cx`. The value lives until that context is reset or deleted.
#[inline]
pub(crate) unsafe fn in_context<'a, T>(cx: &'a HostMemCtx, ptr: *mut T) -> &'a mut T {
    let _keep = cx;
    unsafe { &mut *ptr }
}
/// Moves `value` into a box that `mcxt` drops when it is reset or deleted.
pub(crate) unsafe fn own_box<T>(mcxt: Option<&HostMemCtx>, value: T) -> Result<*mut T, SiftError> {
    Ok(unsafe { ContextBox::new(mcxt, value) }?.value.as_ptr())
}

#[derive(Debug)]
pub(crate) struct ContextBox<T> {
    value: core::ptr::NonNull<T>,
    handle: *mut c_void,
}
impl<T> core::ops::Deref for ContextBox<T> {
    type Target = T;
    fn deref(&self) -> &T {
        unsafe { self.value.as_ref() }
    }
}
impl<T> core::ops::DerefMut for ContextBox<T> {
    fn deref_mut(&mut self) -> &mut T {
        unsafe { self.value.as_mut() }
    }
}
impl<T> ContextBox<T> {
    pub(crate) fn finish(self) {
        unsafe { crate::dispatch::rs_drop_handle_now(self.handle) }
    }

    /// # Safety
    /// The context must stay live through every use of this owner and its borrows.
    pub(crate) unsafe fn new(mcxt: Option<&HostMemCtx>, value: T) -> Result<Self, SiftError> {
        unsafe extern "C" fn drop_box<T>(p: *mut c_void) {
            // SAFETY: `p` came from `Box::leak` below and the context runs this once.
            sift_pg_base::ffi_catch_or!((), unsafe { sift_pg_base::guard::drop_raw_box(p.cast::<T>()) });
        }
        let value = core::ptr::NonNull::from(Box::leak(Box::new(value)));
        let raw = value.as_ptr();
        // SAFETY: the caller passes a live context; on failure the box was not registered and is still ours.
        let handle = unsafe {
            guarded(|| Ok(rs_register_drop_handle(context_ptr(mcxt), raw.cast(), drop_box::<T>)))
                .inspect_err(|_| sift_pg_base::guard::drop_raw_box(raw))?
        };
        Ok(Self { value, handle })
    }
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn ffi_input<T, U>(ptr: *const T) -> *mut U {
    ptr.cast::<U>().cast_mut()
}
