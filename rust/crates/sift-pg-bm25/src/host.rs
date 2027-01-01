pub(crate) use crate::dispatch::io::{pg_lz4_bound, pg_lz4_compress, pg_lz4_decompress, pg_lz4_supported};
pub(crate) use crate::dispatch::{
    bm25_raise, pg_alloc, pg_alloc_aligned, pg_check_interrupts, pg_mcxt_create, pg_mcxt_current, pg_mcxt_delete,
    pg_mcxt_reset, pg_mem_sample, pg_pfree, pg_raise_err, rs_register_drop, rs_register_drop_handle,
    sift_bm25_repalloc as pg_repalloc, sift_codec_corrupt,
};
use crate::guard::opt_slice_mut;
use core::ffi::{c_int, c_void};
use core::mem::MaybeUninit;
use sift_abi::{HostMemCtx, SiftErrBuf};
use sift_host::SiftError;
pub(crate) use sift_pg_base::guard::{call_host, host_out};
pub(crate) use sift_pg_base::pg::mem::context_ptr;
use sift_pg_base::pg::mem::{checked_array_bytes, fits_palloc};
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
pub(crate) unsafe fn pg_alloc_res(
    cx: Option<&HostMemCtx>,
    bytes: usize,
    zero: bool,
    huge: bool,
) -> Result<&mut [MaybeUninit<u8>], SiftError> {
    let bytes = bytes.max(1);
    let raw =
        host_out(core::ptr::null_mut(), |out, eb| unsafe { pg_alloc(context_ptr(cx), bytes, zero, huge, out, eb) })?;
    Ok(unsafe { opt_slice_mut(raw.cast(), bytes) })
}
#[inline]
pub(crate) unsafe fn alloc_typed<T>(
    cx: Option<&HostMemCtx>,
    count: usize,
    zero: bool,
    huge: bool,
) -> Result<&mut [MaybeUninit<T>], SiftError> {
    const { fits_palloc::<T>() };
    let count = count.max(1);
    let bytes = unsafe { pg_alloc_res(cx, checked_array_bytes::<T>(count)?, zero, huge)? };
    Ok(unsafe { opt_slice_mut(bytes.as_mut_ptr().cast(), count) })
}
#[inline]
pub(crate) unsafe fn alloc_aligned<T>(
    cx: Option<&HostMemCtx>,
    count: usize,
    align: usize,
    zero: bool,
) -> Result<&mut [MaybeUninit<T>], SiftError> {
    let count = count.max(1);
    let bytes = checked_array_bytes::<T>(count)?;
    let raw = host_out(core::ptr::null_mut(), |out, eb| unsafe {
        pg_alloc_aligned(context_ptr(cx), bytes, align, zero, out, eb)
    })?;
    Ok(unsafe { opt_slice_mut(raw.cast(), count) })
}
#[inline]
pub(crate) unsafe fn repalloc_res(
    old: &mut [MaybeUninit<u8>],
    bytes: usize,
    huge: bool,
) -> Result<&mut [MaybeUninit<u8>], SiftError> {
    let raw = host_out(core::ptr::null_mut(), |out, eb| unsafe {
        pg_repalloc(old.as_mut_ptr().cast(), bytes, huge, out, eb)
    })?;
    Ok(unsafe { opt_slice_mut(raw.cast(), bytes) })
}
#[inline]
pub(crate) unsafe fn mcxt_create<'a>(
    parent: Option<&'a HostMemCtx>,
    name: &'static core::ffi::CStr,
    small: bool,
) -> Result<&'a HostMemCtx, SiftError> {
    host_out(core::ptr::null_mut(), |out, eb| unsafe {
        pg_mcxt_create(context_ptr(parent), name.as_ptr(), small, out, eb)
    })
    .map(|cx| unsafe { &*cx })
}
#[inline]
pub(crate) unsafe fn alloc_cur_pair<T>(
    cx: Option<&HostMemCtx>,
    buf_bytes: usize,
    align: usize,
) -> Result<(&mut T, &mut [MaybeUninit<u8>]), SiftError> {
    unsafe {
        let raw = alloc_typed::<T>(cx, 1, true, false)?;
        let buf = alloc_aligned::<u8>(cx, buf_bytes, align, false)?;
        Ok((&mut *raw.as_mut_ptr().cast::<T>(), buf))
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
pub(crate) unsafe fn host_grow_typed<'a, T>(
    cx: Option<&'a HostMemCtx>,
    old: &'a mut [MaybeUninit<T>],
    min_cap: c_int,
) -> Result<&'a mut [MaybeUninit<T>], SiftError> {
    let ncap = sift_pg_base::pg::mem::checked_grow_cap(old.len(), min_cap as usize, c_int::MAX as usize)?;
    if old.is_empty() {
        return unsafe { alloc_typed(cx, ncap, false, false) };
    }
    unsafe {
        let bytes = opt_slice_mut(old.as_mut_ptr().cast(), size_of_val(old));
        let new = repalloc_res(bytes, checked_array_bytes::<T>(ncap)?, false)?;
        Ok(opt_slice_mut(new.as_mut_ptr().cast(), ncap))
    }
}
#[inline]
pub(crate) unsafe fn host_ensure_aligned_buf<'a>(
    cx: Option<&'a HostMemCtx>,
    old: &'a mut [MaybeUninit<u8>],
    need: usize,
    min_cap: usize,
    align: usize,
) -> Result<&'a mut [MaybeUninit<u8>], SiftError> {
    if old.len() >= need {
        return Ok(old);
    }
    unsafe {
        let nb = alloc_aligned(cx, need.max(min_cap), align, false)?;
        if !old.is_empty() {
            pg_pfree(old.as_mut_ptr());
        }
        Ok(nb)
    }
}
#[inline]
pub(crate) unsafe fn host_mcxt_create_checked<'a>(
    parent: Option<&'a HostMemCtx>,
    name: &'static core::ffi::CStr,
    small: bool,
) -> &'a HostMemCtx {
    unwrap_or_raise(unsafe { mcxt_create(parent, name, small) })
}
#[inline]
pub(crate) unsafe fn host_alloc_arr_checked<T>(
    mcxt: Option<&HostMemCtx>,
    count: usize,
    zero: bool,
    huge: bool,
) -> &mut [MaybeUninit<T>] {
    unwrap_or_raise(unsafe { alloc_typed::<T>(mcxt, count.max(1), zero, huge) })
}
#[inline]
pub(crate) unsafe fn host_alloc_zero_checked<T>(mcxt: Option<&HostMemCtx>) -> &mut [MaybeUninit<T>] {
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
        let _old_mcxt = crate::dispatch::switch_context(Some(cxt));
        let res = f(cxt);
        drop(_old_mcxt);
        pg_mcxt_delete(Some(cxt));
        res
    }
}
/// Runs `f`, turning an error PostgreSQL raises inside it into an `Err`.
#[inline]
pub(crate) fn guarded<T>(mut f: impl FnMut() -> Result<T, SiftError>) -> Result<T, SiftError> {
    // SAFETY: `f` runs once on this stack frame and its captures outlive the call.
    unsafe { crate::dispatch::host_try(&mut f) }?
}
/// An array of a memory context, kept by a record of the same context.
#[repr(C)]
#[derive(Debug)]
pub(crate) struct CxSlice<T>(Option<core::ptr::NonNull<[T]>>);
impl<T> Clone for CxSlice<T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T> Copy for CxSlice<T> {}
impl<T> Default for CxSlice<T> {
    fn default() -> Self {
        Self(None)
    }
}
impl<T> CxSlice<T> {
    /// # Safety
    /// The array stays allocated and unchanged while this handle or a copy of it is read.
    pub(crate) unsafe fn bind(values: &[T]) -> Self {
        Self(Some(core::ptr::NonNull::from(values)))
    }
    pub(crate) fn bound(&self) -> bool {
        self.0.is_some()
    }
}
impl<T> core::ops::Deref for CxSlice<T> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        // SAFETY: the caller of `bind` keeps the array while this is read.
        self.0.map_or(&[], |p| unsafe { p.as_ref() })
    }
}
/// Borrow a value allocated in `cx`. The value lives until that context is reset or deleted.
#[inline]
pub(crate) unsafe fn in_context<'a, T>(cx: &'a HostMemCtx, value: &mut T) -> &'a mut T {
    let _keep = cx;
    unsafe { &mut *core::ptr::from_mut(value) }
}
/// Moves `value` into a box that `mcxt` drops when it is reset or deleted.
pub(crate) unsafe fn own_box<T>(mcxt: Option<&HostMemCtx>, value: T) -> Result<&mut T, SiftError> {
    Ok(unsafe { ContextBox::new(mcxt, value)?.value.as_mut() })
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
