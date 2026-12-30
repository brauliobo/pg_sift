use core::{marker::PhantomData, ptr::NonNull};
use sift_pg_sys::Node;

pub use super::list::{PgIntList, PgListRef, PgOidList};
use super::{PgVarInfo, node_tag, var_info};

#[derive(Debug)]
pub struct PgRef<'a, T> {
    ptr: NonNull<T>,
    borrow: PhantomData<&'a T>,
}

impl<T> Copy for PgRef<'_, T> {}

impl<T> Clone for PgRef<'_, T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<'a, T> PgRef<'a, T> {
    /// SAFETY: A non-null pointer must address a readable T for 'a, including the
    /// complete tagged object for opaque PostgreSQL nodes. Every node, list and string
    /// reachable through its declared fields must be null or stay readable for 'a.
    pub unsafe fn from_raw(ptr: *const T) -> Option<Self> {
        NonNull::new(ptr.cast_mut()).map(|ptr| Self { ptr, borrow: PhantomData })
    }

    #[inline(always)]
    pub fn as_ptr(self) -> *const T {
        self.ptr.as_ptr()
    }

    /// SAFETY: the object must also be a complete `U`.
    #[inline(always)]
    pub(super) unsafe fn retype<U>(self) -> PgRef<'a, U> {
        PgRef { ptr: self.ptr.cast(), borrow: PhantomData }
    }
}

impl PgRef<'_, Node> {
    pub fn tag(self) -> i32 {
        // SAFETY: the borrowed node has an initialized header.
        unsafe { node_tag(self.as_ptr()) }
    }

    pub fn var(self) -> Option<PgVarInfo> {
        // SAFETY: var_info checks the tag before reading any Var fields.
        unsafe { var_info(self.as_ptr().cast()) }
    }
}
