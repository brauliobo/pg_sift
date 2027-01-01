use core::{
    ffi::{CStr, c_void},
    marker::PhantomData,
    mem::ManuallyDrop,
    ops::{Deref, DerefMut},
    ptr::{self, NonNull},
};
use sift_abi::HostMemCtx;
use sift_host::SiftError;
use sift_pg_sys::pg;

use super::borrow::PgRef;
use super::nodes::PgNodeType;
use super::{
    McxtRef, PgError, PgMcxtGuard, PgOwned, PgVec, checked_array_bytes, guard, mcxt_current, palloc_aligned_in_checked,
};
use crate::{c::sift_host_free, callback::HostCallback, zero::FromZeros};

/// Owner of one initialized palloc chunk that cannot outlive its context.
///
/// Drop runs the destructor of `T` and frees the chunk. When PostgreSQL jumps over the owner the
/// chunk stays valid until its context is reset, so nothing dangles. For memory that should live as
/// long as the context, use [`McxtOps::alloc`] and its slice forms. A borrow of the owner ends with
/// the owner, not with the context:
///
/// ```compile_fail,E0515
/// use sift_pg_base::pg::{McxtOps, McxtRef};
/// fn keep<'cx>(cx: McxtRef<'cx>) -> &'cx mut [u32] {
///     let mut owned = cx.copy_slice(&[1, 2]).unwrap();
///     &mut *owned
/// }
/// ```
///
/// ```no_run
/// use sift_pg_base::pg::{McxtOps, McxtRef};
/// fn keep<'cx>(cx: McxtRef<'cx>) -> &'cx mut [u32] {
///     cx.alloc_slice(&[1, 2]).unwrap()
/// }
/// ```
#[derive(Debug)]
pub struct PgBox<'a, T: ?Sized> {
    ptr: NonNull<T>,
    context: PhantomData<McxtRef<'a>>,
    owned: PhantomData<T>,
}

pub type PgSlice<'a, T> = PgBox<'a, [T]>;

impl<'a, T: ?Sized> PgBox<'a, T> {
    /// Takes over a palloc chunk, or returns `None` when `ptr` is null.
    ///
    /// # Safety
    /// A non-null `ptr` must be the start of a live palloc chunk that holds an initialized `T`, has
    /// no other owner or live borrow, and belongs to a context that is not reset for `'a`.
    #[inline]
    pub unsafe fn from_raw(ptr: *mut T) -> Option<Self> {
        NonNull::new(ptr).map(|ptr| Self { ptr, context: PhantomData, owned: PhantomData })
    }

    #[inline]
    pub fn into_raw(self) -> *mut T {
        ManuallyDrop::new(self).ptr.as_ptr()
    }

    /// Hands the chunk to its context, which frees it on reset without running a destructor.
    #[inline]
    pub fn leak(self) -> &'a mut T {
        // SAFETY: ownership ends here, so this is the only reference for the context's lifetime.
        unsafe { &mut *self.into_raw() }
    }
}

/// A node that only this owner reaches, so that it can be written.
impl<'a, T: PgNodeType> PgBox<'a, T> {
    /// A copy of `source` and all below it, in the current memory context, which lives at least as long as `source`,
    /// as for every copy of these bindings.
    pub fn copy_of(source: PgRef<'a, T>) -> Result<Self, SiftError> {
        // SAFETY: the node is live.
        let copy = guard(|| unsafe { pg::copyObjectImpl(source.as_ptr().cast()) })?;
        // SAFETY: the copy is a new node.
        let node = unsafe { PgRef::<pg::Node>::from_raw(copy.cast()) }.and_then(PgRef::cast::<T>);
        // SAFETY: a fresh chunk that holds a `T`, that nothing else points to.
        node.and_then(|node| unsafe { Self::from_raw(node.as_ptr()) })
            .ok_or_else(|| SiftError::invariant("a copy has the type of its node"))
    }

    /// The node for calls that read it, or write below it, while the owner keeps it.
    pub fn view(&self) -> PgRef<'_, T> {
        // SAFETY: the owner holds a live node, and the borrow of the owner bounds the result.
        unsafe { PgRef::live(self.ptr) }
    }

    /// Gives the node to its memory context; from here on it is read like every other node.
    pub fn share(self) -> PgRef<'a, T> {
        // SAFETY: the context keeps the node, and no owner writes it any more.
        unsafe { PgRef::live(ManuallyDrop::new(self).ptr) }
    }
}

impl<T: ?Sized> Deref for PgBox<'_, T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        // SAFETY: the initialized allocation lives until this owner drops.
        unsafe { self.ptr.as_ref() }
    }
}

impl<T: ?Sized> DerefMut for PgBox<'_, T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: this is the sole owner and is exclusively borrowed.
        unsafe { self.ptr.as_mut() }
    }
}

impl<T: ?Sized> Drop for PgBox<'_, T> {
    fn drop(&mut self) {
        // SAFETY: the context outlives this uniquely owned host allocation.
        unsafe {
            ptr::drop_in_place(self.ptr.as_ptr());
            sift_host_free(self.ptr.as_ptr().cast::<u8>());
        }
    }
}

/// Returns a fresh chunk of `cx` with room for `len` values, aligned for `T`.
pub(super) fn allocate<T>(cx: McxtRef<'_>, len: usize, zero: bool) -> Result<NonNull<T>, SiftError> {
    let bytes = checked_array_bytes::<T>(len)?;
    let raw = palloc_aligned_in_checked(cx.as_ptr(), bytes, align_of::<T>(), zero)?;
    NonNull::new(raw.cast()).ok_or_else(|| SiftError::invariant("null host allocation"))
}

/// What a borrowed memory context can do.
pub trait McxtOps<'a>: Sized {
    fn mcxt(self) -> McxtRef<'a>;

    /// Borrows `cx`, or the context that is current right now when `cx` is null.
    ///
    /// # Safety
    /// Call on the backend thread. The selected context must stay alive and must not be reset
    /// for `'a`.
    #[inline]
    unsafe fn from_raw(cx: *mut HostMemCtx) -> McxtRef<'a> {
        // SAFETY: the caller is on the backend thread, where a context is always current.
        unsafe { &*if cx.is_null() { mcxt_current() } else { cx } }
    }

    /// Runs `body` with this context current and restores the previous one on return and unwind.
    ///
    /// A PostgreSQL error raised in `body` must be caught there: `PG_TRY` restores the context it
    /// entered with, which is this one, and the restore here then runs normally.
    #[inline]
    fn switch<R>(self, body: impl FnOnce() -> R) -> R {
        // SAFETY: this borrow keeps the context alive and pins the caller to the backend thread.
        let _restore = unsafe { PgMcxtGuard::switch(self.mcxt().as_ptr()) };
        body()
    }

    /// Runs `body` with this context current and catches the error that PostgreSQL raises in it, as [`guard`] does.
    #[inline]
    fn guarded<R>(self, body: impl FnOnce() -> R) -> Result<R, PgError> {
        self.switch(|| guard(body))
    }

    /// Makes a context that PostgreSQL deletes together with this one, or earlier when its user deletes it.
    fn child(self, name: &'static CStr) -> Result<McxtRef<'a>, PgError> {
        // SAFETY: this borrow keeps the parent alive, the name is static, and the guard catches an error.
        let cx = guard(|| unsafe {
            let sizes = (pg::ALLOCSET_DEFAULT_MINSIZE, pg::ALLOCSET_DEFAULT_INITSIZE, pg::ALLOCSET_DEFAULT_MAXSIZE);
            let parent = self.mcxt().as_ptr().cast();
            pg::AllocSetContextCreateInternal(parent, name.as_ptr(), sizes.0 as _, sizes.1 as _, sizes.2 as _)
        })?;
        // SAFETY: the new context lives as long as its parent, unless its user deletes it.
        Ok(unsafe { Self::from_raw(cx.cast()) })
    }

    /// Runs `release(arg)` when this context is reset or deleted. Register before you take what it gives back.
    ///
    /// # Safety
    /// `release(arg)` is valid until then. An error that it raises is a warning, so it raises after it gave back everything.
    unsafe fn on_reset(self, release: HostCallback, arg: *mut c_void) -> Result<(), SiftError> {
        // SAFETY: the caller upholds the same contract.
        unsafe { crate::host_result!(super::server::sift_host_mcxt_register_cb(self.mcxt().as_ptr(), release, arg)) }
    }

    /// Moves `value` into this context and drops it with the context.
    fn own<T: 'static>(self, value: T) -> Result<PgOwned<'a, T>, SiftError> {
        PgOwned::new_in(self.mcxt(), value)
    }

    /// Moves `value` into this context, and borrows it until the context drops it.
    fn hold<T: 'static>(self, value: T) -> Result<&'a mut T, SiftError> {
        self.own(value)?.into_mut().ok_or_else(|| SiftError::invariant("a context lost the value that it owns"))
    }

    /// Moves `value` into the context, which frees it on reset. A value with a destructor needs
    /// [`boxed`](Self::boxed) or [`own`](Self::own).
    fn alloc<T>(self, value: T) -> Result<&'a mut T, SiftError> {
        const {
            assert!(!core::mem::needs_drop::<T>(), "a context frees memory without running destructors");
        }
        Ok(self.boxed(value)?.leak())
    }

    /// Copies `values` into the context, which frees the copy on reset.
    fn alloc_slice<T: Copy>(self, values: &[T]) -> Result<&'a mut [T], SiftError> {
        Ok(self.copy_slice(values)?.leak())
    }

    /// Returns `len` zeroed values that the context frees on reset.
    fn alloc_zeroed_slice<T: FromZeros>(self, len: usize) -> Result<&'a mut [T], SiftError> {
        Ok(self.zeroed_slice(len)?.leak())
    }

    fn boxed<T>(self, value: T) -> Result<PgBox<'a, T>, SiftError> {
        let ptr = allocate::<T>(self.mcxt(), 1, false)?;
        // SAFETY: one aligned slot is uniquely owned and not yet initialized.
        unsafe { ptr.write(value) };
        Ok(PgBox { ptr, context: PhantomData, owned: PhantomData })
    }

    fn zeroed<T: FromZeros>(self) -> Result<PgBox<'a, T>, SiftError> {
        Ok(PgBox { ptr: allocate::<T>(self.mcxt(), 1, true)?, context: PhantomData, owned: PhantomData })
    }

    fn zeroed_slice<T: FromZeros>(self, len: usize) -> Result<PgSlice<'a, T>, SiftError> {
        let ptr = allocate::<T>(self.mcxt(), len, true)?;
        Ok(PgBox { ptr: NonNull::slice_from_raw_parts(ptr, len), context: PhantomData, owned: PhantomData })
    }

    fn copy_slice<T: Copy>(self, values: &[T]) -> Result<PgSlice<'a, T>, SiftError> {
        let mut copy = PgVec::with_capacity_in(self.mcxt(), values.len())?;
        copy.extend_from_slice(values)?;
        copy.into_slice()
    }
}

impl<'a> McxtOps<'a> for McxtRef<'a> {
    #[inline(always)]
    fn mcxt(self) -> Self {
        self
    }
}
