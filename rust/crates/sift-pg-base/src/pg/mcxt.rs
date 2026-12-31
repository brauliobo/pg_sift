use super::error::pg_try;
use super::externs::{
    CurrentMemoryContext, MemoryContextDelete, MemoryContextMemAllocated, MemoryContextReset, sift_host_pg_mcxt_delete,
    sift_host_pg_mcxt_reset,
};
use super::{Pg, PgError, guard};
use core::{
    ffi::{CStr, c_void},
    marker::PhantomData,
    mem::ManuallyDrop,
    ptr::NonNull,
};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_sys::pg::{
    self, ALLOCSET_SMALL_INITSIZE, ALLOCSET_SMALL_MAXSIZE, ALLOCSET_SMALL_MINSIZE, AllocSetContextCreateInternal,
};
#[inline]
pub unsafe fn mcxt_current() -> *mut HostMemCtx {
    unsafe { CurrentMemoryContext }
}
#[inline]
pub unsafe fn mcxt_switch(new_cx: *mut HostMemCtx) -> *mut HostMemCtx {
    unsafe {
        let old = CurrentMemoryContext;
        if !new_cx.is_null() {
            CurrentMemoryContext = new_cx;
        }
        old
    }
}
#[derive(Debug)]
pub struct PgMcxtGuard {
    prev: *mut HostMemCtx,
}
impl PgMcxtGuard {
    #[inline]
    pub unsafe fn switch(new_cx: *mut HostMemCtx) -> Self {
        let prev = unsafe { mcxt_switch(new_cx) };
        Self { prev }
    }
}
impl Drop for PgMcxtGuard {
    #[inline]
    fn drop(&mut self) {
        unsafe { CurrentMemoryContext = self.prev };
    }
}

/// A PostgreSQL `MemoryContext` borrowed for `'a`.
///
/// Every allocation made through it carries `'a`, so it cannot outlive the context, and
/// [`PgMemCtx::reset`] is rejected while one is live.
#[repr(transparent)]
#[derive(Clone, Copy, Debug)]
pub struct McxtRef<'a> {
    cx: *mut HostMemCtx,
    borrow: PhantomData<&'a HostMemCtx>,
}

impl<'a> McxtRef<'a> {
    /// Borrows `cx`, or the context that is current right now when `cx` is null.
    ///
    /// # Safety
    /// Call on the backend thread. The selected context must stay alive and must not be reset
    /// for `'a`.
    #[inline]
    pub unsafe fn from_raw(cx: *mut HostMemCtx) -> Self {
        // SAFETY: the caller is on the backend thread.
        let cx = if cx.is_null() { unsafe { mcxt_current() } } else { cx };
        Self { cx, borrow: PhantomData }
    }

    #[inline]
    pub const fn as_ptr(self) -> *mut HostMemCtx {
        self.cx
    }

    /// Runs `body` with this context current and restores the previous one on return and unwind.
    ///
    /// A PostgreSQL error raised in `body` must be caught there: `PG_TRY` restores the context it
    /// entered with, which is this one, and the restore here then runs normally.
    #[inline]
    pub fn switch<R>(self, body: impl FnOnce() -> R) -> R {
        // SAFETY: this borrow keeps the context alive and pins the caller to the backend thread.
        let _restore = unsafe { PgMcxtGuard::switch(self.cx) };
        body()
    }

    /// Makes a context that PostgreSQL deletes together with this one, or earlier when its user deletes it.
    pub fn child(self, name: &'static CStr) -> Result<McxtRef<'a>, PgError> {
        // SAFETY: this borrow keeps the parent alive, the name is static, and the guard catches an error.
        let cx = guard(|| unsafe {
            let sizes = (pg::ALLOCSET_DEFAULT_MINSIZE, pg::ALLOCSET_DEFAULT_INITSIZE, pg::ALLOCSET_DEFAULT_MAXSIZE);
            pg::AllocSetContextCreateInternal(self.cx.cast(), name.as_ptr(), sizes.0 as _, sizes.1 as _, sizes.2 as _)
        })?;
        Ok(Self { cx: cx.cast(), borrow: PhantomData })
    }
}

/// Owner of a PostgreSQL `MemoryContext` whose parent outlives `'p`. Drop deletes the context.
#[derive(Debug)]
pub struct PgMemCtx<'p> {
    cx: NonNull<HostMemCtx>,
    parent: PhantomData<&'p HostMemCtx>,
}

impl<'p> PgMemCtx<'p> {
    /// Takes over a context that the caller created. Drop deletes it, so a context that PostgreSQL or
    /// another owner still uses must be borrowed with [`McxtRef::from_raw`] instead.
    ///
    /// ```compile_fail,E0133
    /// use sift_pg_base::pg::{McxtRef, PgMemCtx};
    /// fn take(borrowed: McxtRef<'_>) {
    ///     let _ = PgMemCtx::from_owned(borrowed.as_ptr());
    /// }
    /// ```
    ///
    /// # Safety
    /// Transfer sole ownership of a live context whose parent is neither reset nor deleted for `'p`.
    #[inline]
    pub unsafe fn from_owned(cx: *mut HostMemCtx) -> Option<Self> {
        NonNull::new(cx).map(|cx| Self { cx, parent: PhantomData })
    }

    /// Creates a context for a few kilobytes under `parent`.
    pub fn small(parent: McxtRef<'p>, name: &'static CStr) -> Result<Self, PgError> {
        let [min, initial, max] = [ALLOCSET_SMALL_MINSIZE, ALLOCSET_SMALL_INITSIZE, ALLOCSET_SMALL_MAXSIZE];
        // SAFETY: the parent is live for `'p`, and the new context belongs to this owner only.
        unsafe {
            let cx = guard(|| {
                AllocSetContextCreateInternal(
                    parent.as_ptr().cast(),
                    name.as_ptr(),
                    min as usize,
                    initial as usize,
                    max as usize,
                )
            })?;
            Self::from_owned(cx.cast()).ok_or_else(|| SiftError::invariant("no memory context").into())
        }
    }

    /// Runs `body` with this context current and then frees everything in it. For the rows of a loop
    /// under one guard, which restores the caller's context after an error.
    #[inline]
    pub fn scratch(&mut self, _: Pg<'_>, body: impl FnOnce()) {
        // SAFETY: the exclusive borrow proves that no allocation is live, and `body` returns none.
        unsafe {
            let outer = mcxt_switch(self.cx.as_ptr());
            body();
            mcxt_switch(outer);
            MemoryContextReset(self.cx.as_ptr());
        }
    }

    /// Borrows the context for allocation and [`McxtRef::switch`].
    #[inline]
    pub const fn mcxt(&self) -> McxtRef<'_> {
        McxtRef { cx: self.cx.as_ptr(), borrow: PhantomData }
    }

    /// Frees everything allocated in the context and deletes its children.
    ///
    /// ```compile_fail,E0502
    /// fn stale(cx: &mut sift_pg_base::pg::PgMemCtx<'_>) -> Result<u8, sift_host::SiftError> {
    ///     let value = cx.mcxt().boxed(7u8)?;
    ///     cx.reset()?;
    ///     Ok(*value)
    /// }
    /// ```
    #[inline]
    pub fn reset(&mut self) -> Result<(), SiftError> {
        // SAFETY: the exclusive borrow proves that no allocation or child borrow is live.
        unsafe { host_mcxt_reset(self.cx.as_ptr()) }
    }

    #[inline]
    pub fn into_raw(self) -> *mut HostMemCtx {
        ManuallyDrop::new(self).cx.as_ptr()
    }
}

impl Drop for PgMemCtx<'_> {
    #[inline]
    fn drop(&mut self) {
        // SAFETY: this owner is unique and no borrow of the context is live.
        unsafe { pg_mcxt_delete(self.cx.as_ptr()) };
    }
}
#[inline]
pub unsafe fn mcxt_reset(cx: *mut HostMemCtx) {
    if !cx.is_null() {
        unsafe { MemoryContextReset(cx) };
    }
}
#[inline]
pub unsafe fn mcxt_delete(cx: *mut HostMemCtx) {
    if !cx.is_null() {
        unsafe { MemoryContextDelete(cx) };
    }
}
#[inline]
pub unsafe fn mcxt_allocated(cx: *mut HostMemCtx, recurse: bool) -> usize {
    if cx.is_null() { 0 } else { unsafe { MemoryContextMemAllocated(cx, recurse) } }
}
#[inline]
pub unsafe fn host_mcxt_reset(cx: *mut HostMemCtx) -> Result<(), SiftError> {
    if cx.is_null() {
        return Ok(());
    }
    pg_try(|eb| unsafe { sift_host_pg_mcxt_reset(cx, eb) })
}
#[inline]
pub unsafe fn host_mcxt_delete(cx: *mut HostMemCtx) -> Result<(), SiftError> {
    if cx.is_null() {
        return Ok(());
    }
    pg_try(|eb| unsafe { sift_host_pg_mcxt_delete(cx, eb) })
}
#[inline]
pub unsafe fn pg_mcxt_reset(cx: *mut HostMemCtx) {
    if !cx.is_null() {
        let mut eb = sift_abi::SiftErrBufUninit::new();
        let _ = unsafe { sift_host_pg_mcxt_reset(cx, eb.as_mut_ptr()) };
    }
}
#[inline]
pub unsafe fn pg_mcxt_delete(cx: *mut HostMemCtx) {
    if !cx.is_null() {
        let mut eb = sift_abi::SiftErrBufUninit::new();
        let _ = unsafe { sift_host_pg_mcxt_delete(cx, eb.as_mut_ptr()) };
    }
}
pub fn pg_alloc_in(cx: *mut HostMemCtx, bytes: usize, zero: bool) -> Result<*mut u8, SiftError> {
    let mut eb = sift_abi::SiftErrBuf::default();
    let sz = bytes.max(1);
    // SAFETY: `sift_host_alloc` returns a valid pointer of `sz` bytes or null with `eb` populated.
    let ptr = unsafe { crate::c::sift_host_alloc(cx, core::ptr::null_mut(), sz, 0, zero, &mut eb) };
    if ptr.is_null() {
        return Err(crate::pg::err_from_buf(sift_abi::SiftStatus::ErrOom, &eb));
    }
    Ok(ptr.cast::<u8>())
}
#[inline]
pub fn pg_alloc_cur(bytes: usize, zero: bool) -> Result<*mut u8, SiftError> {
    pg_alloc_in(core::ptr::null_mut(), bytes, zero)
}

unsafe extern "C" {
    fn sift_leaf_own(
        cx: *mut HostMemCtx,
        ptr: *mut c_void,
        drop: crate::callback::HostCallback,
        out: *mut *mut sift_abi::handles::SiftRsOwned,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
pub unsafe fn register_owned_wrap(
    cx: *mut HostMemCtx,
    wrap: *mut c_void,
    drop_fn: crate::callback::HostCallback,
) -> Result<*mut sift_abi::handles::SiftRsOwned, SiftError> {
    unsafe {
        let mut owned = core::ptr::null_mut();
        let result = crate::host_result!(sift_leaf_own(cx, wrap, drop_fn, &mut owned));
        if let Err(error) = result {
            drop_fn(wrap);
            return Err(error);
        }
        Ok(owned)
    }
}

pub unsafe fn pg_own_box<T>(
    cx: *mut HostMemCtx,
    val: T,
) -> Result<(*mut T, *mut sift_abi::handles::SiftRsOwned), SiftError> {
    unsafe extern "C" fn drop_box<T>(ptr: *mut c_void) {
        // SAFETY: `ptr` was allocated by `Box::into_raw` below and is owned by the PG callback slot;
        // `ffi_catch_or!` prevents a panicking destructor from unwinding across `extern "C"`.
        crate::ffi_catch_or!((), unsafe { crate::guard::drop_raw_box(ptr.cast::<T>()) });
    }
    let cx = if cx.is_null() { unsafe { mcxt_current() } } else { cx };
    let raw = Box::into_raw(Box::new(val));
    let slot = unsafe { register_owned_wrap(cx, raw.cast(), drop_box::<T>) }?;
    Ok((raw, slot))
}
