use super::externs::{CurrentMemoryContext, MemoryContextDelete, MemoryContextMemAllocated, MemoryContextReset};
use super::{McxtOps, Pg, PgError, guard};
use core::{ffi::CStr, marker::PhantomData, mem::ManuallyDrop, ptr::NonNull};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_sys::pg::{
    ALLOCSET_DEFAULT_MAXSIZE, ALLOCSET_SMALL_INITSIZE, ALLOCSET_SMALL_MAXSIZE, ALLOCSET_SMALL_MINSIZE,
    AllocSetContextCreateInternal,
};
#[inline]
pub fn mcxt_current() -> *mut HostMemCtx {
    unsafe { CurrentMemoryContext }
}
crate::pg_plain_fns! {
    pub mcxt_reset(cx: *mut HostMemCtx) -> () => if !cx.is_null() { MemoryContextReset(cx); };
    pub mcxt_delete(cx: *mut HostMemCtx) -> () => if !cx.is_null() { MemoryContextDelete(cx); };
    pub mcxt_allocated(cx: *mut HostMemCtx, recurse: bool) -> usize => if cx.is_null() { 0 } else { MemoryContextMemAllocated(cx, recurse) };
    pub host_mcxt_reset(cx: *mut HostMemCtx) -> Result<(), SiftError> => if cx.is_null() { Ok(()) } else { Ok(guard(|| MemoryContextReset(cx))?) };
    pub host_mcxt_delete(cx: *mut HostMemCtx) -> Result<(), SiftError> => if cx.is_null() { Ok(()) } else { Ok(guard(|| MemoryContextDelete(cx))?) };
    pub pg_mcxt_reset(cx: *mut HostMemCtx) -> () => { crate::kept::keep_err(host_mcxt_reset(cx)); };
    pub pg_mcxt_delete(cx: *mut HostMemCtx) -> () => { crate::kept::keep_err(host_mcxt_delete(cx)); };
    /// A small context below `parent`, or below the current one when `parent` is null.
    pub mcxt_create_small(parent: *mut HostMemCtx, name: &'static CStr) -> Result<*mut HostMemCtx, SiftError> => Ok(PgMemCtx::small(McxtRef::from_raw(parent), name)?.into_raw());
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

/// A PostgreSQL `MemoryContext` borrowed for `'a`. What it can do is in [`McxtOps`](super::McxtOps).
///
/// Every allocation made through it carries `'a`, so it cannot outlive the context, and
/// [`PgMemCtx::reset`] is rejected while one is live.
pub type McxtRef<'a> = &'a HostMemCtx;

/// Borrows the current backend context for one operation.
///
/// ```compile_fail
/// use sift_pg_base::pg::mcxt::{McxtRef, with_current};
/// fn escape() -> McxtRef<'static> {
///     with_current(|cx| cx)
/// }
/// ```
#[inline]
pub fn with_current<R>(body: impl for<'pg> FnOnce(McxtRef<'pg>) -> R) -> R {
    crate::backend_cell::assert_backend_thread();
    // SAFETY: PostgreSQL has a current context on the backend and its borrow cannot escape the call.
    body(unsafe { McxtRef::from_raw(core::ptr::null_mut()) })
}

/// [`McxtOps::from_raw`](super::McxtOps::from_raw) as a function: null is the current context.
///
/// # Safety
/// As there.
#[inline]
pub unsafe fn context<'a>(cx: *mut HostMemCtx) -> McxtRef<'a> {
    // SAFETY: the caller upholds the same contract.
    unsafe { <McxtRef<'a> as super::McxtOps<'a>>::from_raw(cx) }
}

/// Owner of a PostgreSQL `MemoryContext` whose parent outlives `'p`. Drop deletes the context.
#[derive(Debug)]
#[repr(transparent)]
pub struct PgMemCtx<'p> {
    cx: NonNull<HostMemCtx>,
    parent: PhantomData<&'p HostMemCtx>,
}

impl<'p> PgMemCtx<'p> {
    /// Takes over a context that the caller created. Drop deletes it, so a context that PostgreSQL or
    /// another owner still uses must be borrowed with [`McxtOps::from_raw`](super::McxtOps::from_raw) instead.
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
        Self::new(parent, name, ALLOCSET_SMALL_MAXSIZE)
    }

    /// Creates a context under `parent` that starts small and may grow large.
    pub fn growing(parent: McxtRef<'p>, name: &'static CStr) -> Result<Self, PgError> {
        Self::new(parent, name, ALLOCSET_DEFAULT_MAXSIZE)
    }

    fn new(parent: McxtRef<'p>, name: &'static CStr, max: i32) -> Result<Self, PgError> {
        let [min, initial] = [ALLOCSET_SMALL_MINSIZE, ALLOCSET_SMALL_INITSIZE];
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

    /// Borrows the context for allocation and [`McxtOps::switch`](super::McxtOps::switch).
    #[inline]
    pub const fn mcxt(&self) -> McxtRef<'_> {
        // SAFETY: this value owns the context.
        unsafe { self.cx.as_ref() }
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

    /// The bytes that the context and its children have from the system.
    pub fn allocated(&self) -> usize {
        // SAFETY: this value owns the context.
        unsafe { mcxt_allocated(self.cx.as_ptr(), true) }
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
/// A small context below the current one.
pub fn mcxt_create_small_here(name: &'static CStr) -> Result<*mut HostMemCtx, SiftError> {
    with_current(|parent| Ok(PgMemCtx::small(parent, name)?.into_raw()))
}
pub fn pg_alloc_in(cx: *mut HostMemCtx, bytes: usize, zero: bool) -> Result<*mut u8, SiftError> {
    super::mem::palloc_aligned_in_checked(cx, bytes, 0, zero)
}
#[inline]
pub fn pg_alloc_cur(bytes: usize, zero: bool) -> Result<*mut u8, SiftError> {
    pg_alloc_in(core::ptr::null_mut(), bytes, zero)
}

unsafe extern "C" {
    fn sift_leaf_own(
        cx: *mut HostMemCtx,
        ptr: *mut u8,
        drop: crate::callback::HostCallback,
        out: *mut *mut sift_abi::handles::SiftRsOwned,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
pub unsafe fn register_owned_wrap(
    cx: *mut HostMemCtx,
    wrap: *mut u8,
    drop_fn: crate::callback::HostCallback,
) -> Result<*mut sift_abi::handles::SiftRsOwned, SiftError> {
    unsafe {
        let mut owned = core::ptr::null_mut();
        let result = crate::host_result!(sift_leaf_own(cx, wrap, drop_fn, &mut owned));
        if let Err(error) = result {
            drop_fn(wrap.cast());
            return Err(error);
        }
        Ok(owned)
    }
}

pub unsafe fn pg_own_box<T>(
    cx: *mut HostMemCtx,
    val: T,
) -> Result<(*mut T, *mut sift_abi::handles::SiftRsOwned), SiftError> {
    let raw = Box::into_raw(Box::new(val));
    let slot = unsafe {
        let cx = if cx.is_null() { mcxt_current() } else { cx };
        register_owned_wrap(cx, raw.cast(), super::owned::drop_in_context::<T, true>)
    }?;
    Ok((raw, slot))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pg_resize_huge(
    context: sift_pg_sys::pg::MemoryContext,
    ptr: *mut core::ffi::c_void,
    size: usize,
) -> *mut core::ffi::c_void {
    unsafe {
        if !ptr.is_null() {
            sift_pg_sys::pg::repalloc_huge(ptr, size)
        } else {
            sift_pg_sys::pg::MemoryContextAllocHuge(context, size)
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_pg_backend_context() -> sift_pg_sys::pg::MemoryContext {
    unsafe { sift_pg_sys::pg::TopMemoryContext }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_pg_set_relation_cache(
    rel: Option<&mut sift_pg_sys::pg::RelationData>,
    cache: *mut core::ffi::c_void,
) {
    if let Some(rel) = rel {
        rel.rd_amcache = cache;
    }
}
