use super::ast::{self, PgListOidIter, PgListPtrIter};
use sift_abi::PgList;

/// Length of a PostgreSQL `List` (`0` when null).
#[inline]
pub unsafe fn list_len(list: *const PgList) -> usize {
    unsafe { sift_pg_sys::pg_list_len(list.cast()) }
}

/// Typed pointer element at `idx` in a PostgreSQL pointer `List`.
#[inline]
pub unsafe fn list_nth<T>(list: *const PgList, idx: usize) -> Option<*mut T> {
    unsafe { sift_pg_sys::pg_list_nth_ptr::<T>(list.cast(), idx) }
}

/// Integer element at `idx` in a PostgreSQL `T_IntList`.
#[inline]
pub unsafe fn list_nth_int(list: *const PgList, idx: usize) -> Option<i32> {
    unsafe { sift_pg_sys::pg_list_nth_cell(list.cast(), idx).map(|cell| sift_pg_sys::pg_cell_int(cell)) }
}

/// OID element at `idx` in a PostgreSQL `T_OidList`.
#[inline]
pub unsafe fn list_nth_oid(list: *const PgList, idx: usize) -> Option<u32> {
    unsafe { sift_pg_sys::pg_list_nth_cell(list.cast(), idx).map(|cell| sift_pg_sys::pg_cell_oid(cell)) }
}

/// Iterate typed pointer elements of a PostgreSQL `List`.
#[inline]
pub unsafe fn list_iter<T>(list: *const PgList) -> PgListPtrIter<T> {
    unsafe { ast::list_iter_ptr(list.cast()) }
}

/// Iterate `Oid` (`u32`) elements of a PostgreSQL `T_OidList`.
#[inline]
pub unsafe fn list_oids(list: *const PgList) -> PgListOidIter {
    unsafe { ast::list_iter_oid(list.cast()) }
}
