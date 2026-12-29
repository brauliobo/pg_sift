use core::marker::PhantomData;
use sift_abi::PgList;

/// Length of a PostgreSQL `List` (`0` when null).
#[inline]
pub unsafe fn list_len(list: *const PgList) -> usize {
    if list.is_null() {
        0
    } else {
        unsafe { sift_pg_sys::pg_list_len(list.cast()) }
    }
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
    unsafe {
        sift_pg_sys::pg_list_nth_cell(list.cast(), idx).map(|cell| sift_pg_sys::pg_cell_int(cell))
    }
}

/// OID element at `idx` in a PostgreSQL `T_OidList`.
#[inline]
pub unsafe fn list_nth_oid(list: *const PgList, idx: usize) -> Option<u32> {
    if list.is_null() {
        return None;
    }
    unsafe {
        sift_pg_sys::pg_list_nth_cell(list.cast(), idx).map(|cell| sift_pg_sys::pg_cell_oid(cell))
    }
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
        Self {
            list,
            index: 0,
            len,
            _marker: PhantomData,
        }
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
        Self {
            list,
            index: 0,
            len,
        }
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
