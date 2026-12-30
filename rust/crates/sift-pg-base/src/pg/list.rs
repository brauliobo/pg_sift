use core::marker::PhantomData;
use sift_abi::PgList;
use sift_pg_sys::{
    List, pg_cell_int, pg_cell_oid, pg_layout, pg_list_len, pg_list_nth_cell, pg_list_nth_ptr, pg_node_tag,
};

use super::borrow::PgRef;

/// Length of a PostgreSQL `List` (`0` when null).
#[inline]
pub unsafe fn list_len(list: *const PgList) -> usize {
    if list.is_null() { 0 } else { unsafe { sift_pg_sys::pg_list_len(list.cast()) } }
}

/// Typed pointer element at `idx` in a PostgreSQL pointer `List`.
#[inline]
pub unsafe fn list_nth<T>(list: *const PgList, idx: usize) -> Option<*mut T> {
    if list.is_null() {
        return None;
    }
    unsafe { sift_pg_sys::pg_list_nth_ptr::<T>(list.cast(), idx) }
}

/// Integer element at `idx` in a PostgreSQL `T_IntList`.
#[inline]
pub unsafe fn list_nth_int(list: *const PgList, idx: usize) -> Option<i32> {
    if list.is_null() {
        return None;
    }
    unsafe { sift_pg_sys::pg_list_nth_cell(list.cast(), idx).map(|cell| sift_pg_sys::pg_cell_int(cell)) }
}

/// OID element at `idx` in a PostgreSQL `T_OidList`.
#[inline]
pub unsafe fn list_nth_oid(list: *const PgList, idx: usize) -> Option<u32> {
    if list.is_null() {
        return None;
    }
    unsafe { sift_pg_sys::pg_list_nth_cell(list.cast(), idx).map(|cell| sift_pg_sys::pg_cell_oid(cell)) }
}

/// Zero-cost typed iterator over a PostgreSQL pointer `List`.
#[derive(Debug)]
pub struct PgListIter<T> {
    list: *const PgList,
    index: usize,
    len: usize,
    _marker: PhantomData<*mut T>,
}

impl<T> PgListIter<T> {
    #[inline]
    pub unsafe fn new(list: *const PgList) -> Self {
        let len = unsafe { list_len(list) };
        Self { list, index: 0, len, _marker: PhantomData }
    }
}

impl<T> Iterator for PgListIter<T> {
    type Item = *mut T;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.index >= self.len {
            return None;
        }
        let idx = self.index;
        self.index += 1;
        unsafe { list_nth::<T>(self.list, idx) }
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = self.len.saturating_sub(self.index);
        (rem, Some(rem))
    }
}

impl<T> ExactSizeIterator for PgListIter<T> {}

/// Zero-cost iterator over a PostgreSQL `T_OidList`.
#[derive(Debug)]
pub struct PgListOidIter {
    list: *const PgList,
    index: usize,
    len: usize,
}

impl PgListOidIter {
    #[inline]
    pub unsafe fn new(list: *const PgList) -> Self {
        let len = unsafe { list_len(list) };
        Self { list, index: 0, len }
    }
}

impl Iterator for PgListOidIter {
    type Item = u32;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.index >= self.len {
            return None;
        }
        let idx = self.index;
        self.index += 1;
        unsafe { list_nth_oid(self.list, idx) }
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = self.len.saturating_sub(self.index);
        (rem, Some(rem))
    }
}

impl ExactSizeIterator for PgListOidIter {}

/// Iterate typed pointer elements of a PostgreSQL `List`.
#[inline]
pub unsafe fn list_iter<T>(list: *const PgList) -> PgListIter<T> {
    unsafe { PgListIter::new(list) }
}

/// Iterate `Oid` (`u32`) elements of a PostgreSQL `T_OidList`.
#[inline]
pub unsafe fn list_oids(list: *const PgList) -> PgListOidIter {
    unsafe { PgListOidIter::new(list) }
}

macro_rules! borrowed_list {
    ($(#[$doc:meta])* $name:ident $(<$t:ident>)?, $iter:ident, $tag:ident, $borrow:ty, $item:ty, |$list:ident, $index:ident| $read:expr) => {
        $(#[$doc])*
        #[derive(Debug)]
        pub struct $name<'a $(, $t)?> {
            list: *const List,
            len: usize,
            borrow: PhantomData<$borrow>,
        }

        impl $(<$t>)? Copy for $name<'_ $(, $t)?> {}

        impl $(<$t>)? Clone for $name<'_ $(, $t)?> {
            fn clone(&self) -> Self {
                *self
            }
        }

        impl<'a $(, $t)?> $name<'a $(, $t)?> {
            pub const NIL: Self = Self { list: core::ptr::null(), len: 0, borrow: PhantomData };

            /// SAFETY: NIL or a list readable for 'a whose cells have the kind of this type.
            /// Each non-null pointer cell must satisfy `PgRef::from_raw` for the same lifetime.
            #[inline(always)]
            pub unsafe fn from_raw(list: *const List) -> Self {
                // SAFETY: a non-null list has a readable header.
                let len = unsafe { pg_list_len(list) };
                // SAFETY: a non-null list starts with its tag.
                debug_assert!(len == 0 || unsafe { pg_node_tag(list.cast()) } == pg_layout().$tag);
                Self { list, len, borrow: PhantomData }
            }

            #[inline(always)]
            pub fn as_ptr(self) -> *const List {
                self.list
            }

            #[inline(always)]
            pub fn len(self) -> usize {
                self.len
            }

            #[inline(always)]
            pub fn is_empty(self) -> bool {
                self.len == 0
            }

            #[inline(always)]
            pub fn get(self, $index: usize) -> Option<$item> {
                let $list = self.list;
                // SAFETY: the list is readable for 'a and the read checks the index.
                unsafe { $read }
            }

            #[inline(always)]
            pub fn iter(self) -> $iter<'a $(, $t)?> {
                $iter { list: self, index: 0 }
            }
        }

        #[derive(Debug)]
        pub struct $iter<'a $(, $t)?> {
            list: $name<'a $(, $t)?>,
            index: usize,
        }

        impl<'a $(, $t)?> IntoIterator for $name<'a $(, $t)?> {
            type Item = <$iter<'a $(, $t)?> as Iterator>::Item;
            type IntoIter = $iter<'a $(, $t)?>;

            #[inline(always)]
            fn into_iter(self) -> Self::IntoIter {
                self.iter()
            }
        }
    };
}

macro_rules! list_iterator {
    ($iter:ident $(<$t:ident>)?, $item:ty, |$self:ident| $next:expr) => {
        impl<'a $(, $t)?> Iterator for $iter<'a $(, $t)?> {
            type Item = $item;

            #[inline(always)]
            fn next(&mut $self) -> Option<Self::Item> {
                if $self.index >= $self.list.len {
                    return None;
                }
                let item = $next;
                $self.index += 1;
                item
            }

            #[inline(always)]
            fn size_hint(&self) -> (usize, Option<usize>) {
                let rest = self.list.len - self.index;
                (rest, Some(rest))
            }
        }

        impl $(<$t>)? ExactSizeIterator for $iter<'_ $(, $t)?> {}
    };
}

/// Cell of a pointer list; the inner option is `None` for a null cell.
type Cell<'a, T> = Option<PgRef<'a, T>>;

borrowed_list!(
    /// Borrowed pointer list. NIL is empty.
    PgListRef<T>, PgListRefIter, t_list, &'a T, PgRef<'a, T>,
    |list, index| pg_list_nth_ptr::<T>(list, index).and_then(|cell| PgRef::from_raw(cell))
);
list_iterator!(PgListRefIter<T>, Cell<'a, T>, |self| Some(self.list.get(self.index)));

borrowed_list!(
    /// Borrowed `T_OidList`. NIL is empty.
    PgOidList,
    PgOidListIter,
    t_oidlist,
    &'a u32,
    u32,
    |list, index| pg_list_nth_cell(list, index).map(|cell| pg_cell_oid(cell))
);
list_iterator!(PgOidListIter, u32, |self| self.list.get(self.index));

borrowed_list!(
    /// Borrowed `T_IntList`. NIL is empty.
    PgIntList,
    PgIntListIter,
    t_intlist,
    &'a i32,
    i32,
    |list, index| pg_list_nth_cell(list, index).map(|cell| pg_cell_int(cell))
);
list_iterator!(PgIntListIter, i32, |self| self.list.get(self.index));
