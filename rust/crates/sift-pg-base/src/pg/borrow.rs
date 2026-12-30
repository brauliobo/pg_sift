use core::{marker::PhantomData, ptr::NonNull};
use sift_pg_sys::{List, Node, pg_list_len, pg_list_nth_ptr};

use super::{PgVarInfo, node_tag, var_info};

#[derive(Debug)]
pub struct PgRef<'a, T> {
    ptr: NonNull<T>,
    borrow: PhantomData<&'a T>,
}

impl<'a, T> PgRef<'a, T> {
    /// SAFETY: A non-null pointer must address a readable, immutable T for 'a,
    /// including the complete tagged object for opaque PostgreSQL nodes.
    pub unsafe fn from_raw(ptr: *const T) -> Option<Self> {
        NonNull::new(ptr.cast_mut()).map(|ptr| Self {
            ptr,
            borrow: PhantomData,
        })
    }

    pub fn as_ptr(&self) -> *const T {
        self.ptr.as_ptr()
    }
}

impl PgRef<'_, Node> {
    pub fn tag(&self) -> i32 {
        // SAFETY: the borrowed node has an initialized header.
        unsafe { node_tag(self.as_ptr()) }
    }

    pub fn var(&self) -> Option<PgVarInfo> {
        // SAFETY: var_info checks the tag before reading any Var fields.
        unsafe { var_info(self.as_ptr().cast()) }
    }
}

#[derive(Debug)]
pub struct PgListRef<'a, T> {
    list: *const List,
    len: usize,
    borrow: PhantomData<&'a T>,
}

impl<'a, T> PgListRef<'a, T> {
    /// SAFETY: NIL or a pointer list immutable for 'a. Each cell must
    /// satisfy PgRef::<T>::from_raw for the same lifetime.
    pub unsafe fn from_raw(list: *const List) -> Self {
        // SAFETY: a non-null list has a readable header.
        let len = unsafe { pg_list_len(list) };
        Self {
            list,
            len,
            borrow: PhantomData,
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn get(&self, index: usize) -> Option<PgRef<'a, T>> {
        // SAFETY: the checked cell and its non-null target are live for 'a.
        unsafe { PgRef::from_raw(pg_list_nth_ptr::<T>(self.list, index)?) }
    }

    pub fn iter(&self) -> impl ExactSizeIterator<Item = Option<PgRef<'a, T>>> + '_ {
        (0..self.len).map(|i| self.get(i))
    }
}
