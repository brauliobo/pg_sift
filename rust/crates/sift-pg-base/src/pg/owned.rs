//! Canonical RAII handle for Rust objects owned by a PostgreSQL `MemoryContext`.

use core::marker::PhantomData;

use sift_abi::HostMemCtx;
use sift_abi::handles::SiftRsOwned;
use sift_host::SiftError;

use super::externs::sift_rs_owned_drop;
use super::mcxt::pg_own_box;

/// RAII handle for a heap-allocated Rust value `T` whose lifetime is bound to a
/// PostgreSQL `MemoryContext` reset/delete callback.
///
/// Dropping a `PgOwned<T>` eagerly invokes `sift_rs_owned_drop` (idempotently
/// running `T`'s destructor and clearing the PG callback slot) unless ownership
/// was released via [`PgOwned::into_raw`] or created directly with [`PgOwned::new_in`].
#[derive(Debug)]
pub struct PgOwned<T> {
    ptr: *mut T,
    slot: *mut SiftRsOwned,
    _marker: PhantomData<T>,
}

impl<T> PgOwned<T> {
    /// Boxes `val` and registers its destructor on `cx` (or `CurrentMemoryContext`
    /// when `cx` is null), returning an RAII [`PgOwned`] handle.
    ///
    /// # Safety
    /// `cx` must be null or a valid PostgreSQL `MemoryContext`.
    #[inline]
    pub unsafe fn alloc_in(cx: *mut HostMemCtx, val: T) -> Result<Self, SiftError> {
        // SAFETY: caller guarantees `cx` is null or a valid `MemoryContext`.
        let (ptr, slot) = unsafe { pg_own_box(cx, val) }?;
        Ok(Self {
            ptr,
            slot,
            _marker: PhantomData,
        })
    }

    /// Boxes `val` and registers its destructor on `cx` (or `CurrentMemoryContext`
    /// when `cx` is null), returning the raw `(ptr, slot)` pair owned by PostgreSQL.
    ///
    /// # Safety
    /// `cx` must be null or a valid PostgreSQL `MemoryContext`.
    #[inline]
    pub unsafe fn new_in(
        cx: *mut HostMemCtx,
        val: T,
    ) -> Result<(*mut T, *mut SiftRsOwned), SiftError> {
        // SAFETY: caller guarantees `cx` is null or a valid `MemoryContext`.
        unsafe { pg_own_box(cx, val) }
    }

    /// Wraps an already-registered `(ptr, slot)` pair returned by [`PgOwned::new_in`]
    /// into an RAII handle, returning `None` if either pointer is null.
    ///
    /// # Safety
    /// When both pointers are non-null, `slot` must be the live `SiftRsOwned`
    /// registration that owns `ptr` and no other `PgOwned` may manage `slot`.
    #[inline]
    pub unsafe fn from_raw(ptr: *mut T, slot: *mut SiftRsOwned) -> Option<Self> {
        (!ptr.is_null() && ptr.is_aligned() && !slot.is_null() && slot.is_aligned()).then_some(
            Self {
                ptr,
                slot,
                _marker: PhantomData,
            },
        )
    }

    /// Returns the raw pointer to the owned `T`.
    #[inline]
    pub const fn as_ptr(&self) -> *mut T {
        self.ptr
    }

    /// Returns the raw `SiftRsOwned` callback registration slot.
    #[inline]
    pub const fn slot(&self) -> *mut SiftRsOwned {
        self.slot
    }

    /// Borrows the owned `T` immutably.
    #[inline]
    pub fn as_ref(&self) -> &T {
        // SAFETY: `self.ptr` is non-null and initialized for the lifetime of `self`.
        unsafe { &*self.ptr }
    }

    /// Borrows the owned `T` mutably.
    #[inline]
    pub fn as_mut(&mut self) -> &mut T {
        // SAFETY: `self.ptr` is non-null, initialized, and uniquely owned by `self`.
        unsafe { &mut *self.ptr }
    }

    /// Releases RAII ownership without dropping `T`, leaving lifetime management
    /// to the PostgreSQL `MemoryContext` callback.
    #[inline]
    pub fn into_raw(mut self) -> (*mut T, *mut SiftRsOwned) {
        let ptr = self.ptr;
        let slot = self.slot;
        self.ptr = core::ptr::null_mut();
        self.slot = core::ptr::null_mut();
        (ptr, slot)
    }

    /// Borrows a `PgOwned`-backed pointer immutably if non-null.
    ///
    /// # Safety
    /// When non-null, `p` must point to a live, properly aligned `T` that is not
    /// mutably aliased for the duration of `'a`.
    #[inline]
    pub unsafe fn try_from_ptr<'a>(p: *mut T) -> Option<&'a T> {
        if p.is_null() || !p.is_aligned() {
            return None;
        }
        // SAFETY: `p` is non-null and aligned; caller upholds validity and aliasing for `'a`.
        unsafe { p.as_ref() }
    }

    /// Borrows a `PgOwned`-backed pointer mutably if non-null.
    ///
    /// # Safety
    /// When non-null, `p` must point to a live, properly aligned `T` that is
    /// exclusively accessible for the duration of `'a`.
    #[inline]
    pub unsafe fn try_from_ptr_mut<'a>(p: *mut T) -> Option<&'a mut T> {
        if p.is_null() || !p.is_aligned() {
            return None;
        }
        // SAFETY: `p` is non-null and aligned; caller upholds validity and exclusivity for `'a`.
        unsafe { p.as_mut() }
    }
}

impl<T> Drop for PgOwned<T> {
    #[inline]
    fn drop(&mut self) {
        if !self.slot.is_null() {
            // SAFETY: `self.slot` is a live `SiftRsOwned` slot registered via `pg_own_box`.
            unsafe { sift_rs_owned_drop(self.slot) };
            self.slot = core::ptr::null_mut();
            self.ptr = core::ptr::null_mut();
        }
    }
}
