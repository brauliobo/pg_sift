use super::ast::{self, PgListOidIter, PgListPtrIter};
use sift_abi::PgList;

crate::pg_plain_fns! {
    /// Length of a PostgreSQL `List` (`0` when null).
    pub list_len(list: *const PgList) -> usize => sift_pg_sys::pg_list_len(list.cast());
    /// Integer element at `idx` in a PostgreSQL `T_IntList`.
    pub list_nth_int(list: *const PgList, idx: usize) -> Option<i32> => sift_pg_sys::pg_list_nth_cell(list.cast(), idx).map(|cell| sift_pg_sys::pg_cell_int(cell));
    /// OID element at `idx` in a PostgreSQL `T_OidList`.
    pub list_nth_oid(list: *const PgList, idx: usize) -> Option<u32> => sift_pg_sys::pg_list_nth_cell(list.cast(), idx).map(|cell| sift_pg_sys::pg_cell_oid(cell));
    /// Iterate `Oid` (`u32`) elements of a PostgreSQL `T_OidList`.
    pub list_oids(list: *const PgList) -> PgListOidIter => ast::list_iter_oid(list.cast());
}

/// Typed pointer element at `idx` in a PostgreSQL pointer `List`.
#[inline]
pub unsafe fn list_nth<T>(list: *const PgList, idx: usize) -> Option<*mut T> {
    unsafe { sift_pg_sys::pg_list_nth_ptr::<T>(list.cast(), idx) }
}

/// Iterate typed pointer elements of a PostgreSQL `List`.
#[inline]
pub unsafe fn list_iter<T>(list: *const PgList) -> PgListPtrIter<T> {
    unsafe { ast::list_iter_ptr(list.cast()) }
}
