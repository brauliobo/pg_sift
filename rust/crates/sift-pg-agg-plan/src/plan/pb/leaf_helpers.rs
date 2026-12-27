use crate::plan::host::pg_leaf;
use core::ffi::c_void;
use core::slice;

use sift_host::SiftError;

use crate::plan::consts::{
    F_FLOAT8_FLOAT4, F_FLOAT8_INT2, F_FLOAT8_INT4, F_FLOAT8_INT8, F_INT4_INT2, F_INT8_INT2,
    F_INT8_INT4, F_NUMERIC_INT2, F_NUMERIC_INT4, F_NUMERIC_INT8,
};

#[inline]
pub fn is_widening_int_cast(funcid: u64, include_float4: bool) -> bool {
    matches!(
        funcid,
        F_INT8_INT4
            | F_INT8_INT2
            | F_INT4_INT2
            | F_NUMERIC_INT2
            | F_NUMERIC_INT4
            | F_NUMERIC_INT8
            | F_FLOAT8_INT2
            | F_FLOAT8_INT4
            | F_FLOAT8_INT8
    ) || (include_float4 && funcid == F_FLOAT8_FLOAT4)
}

#[inline]
pub fn pb_list_append_oid(
    list: *mut sift_abi::PgList,
    oid: u32,
) -> Result<*mut sift_abi::PgList, SiftError> {
    Ok(pg_leaf::append_oid(list.cast(), u64::from(oid))?.cast())
}

#[inline]
pub fn pb_list_append_int(
    list: *mut sift_abi::PgList,
    val: i32,
) -> Result<*mut sift_abi::PgList, SiftError> {
    Ok(pg_leaf::append_int(list.cast(), i64::from(val))?.cast())
}

#[inline]
pub fn pb_list_member_oid(list: *mut sift_abi::PgList, oid: u32) -> bool {
    crate::plan::host::client::contains_oid(list, u64::from(oid)) != 0
}

#[inline]
pub fn pb_list_append_unique_oid(
    list: *mut sift_abi::PgList,
    oid: u32,
) -> Result<*mut sift_abi::PgList, SiftError> {
    if pb_list_member_oid(list, oid) {
        return Ok(list);
    }
    pb_list_append_oid(list, oid)
}

#[inline]
pub unsafe fn pb_slice_ro<'a, T>(ptr: *const c_void, n: usize) -> &'a [T] {
    if n > 0 && !ptr.is_null() {
        // SAFETY: Caller guarantees `ptr` points to `n` valid initialized `T` elements.
        unsafe { slice::from_raw_parts(ptr.cast::<T>(), n) }
    } else {
        &[]
    }
}

#[inline]
pub unsafe fn pb_slice_mut<'a, T>(ptr: *mut c_void, n: usize) -> &'a mut [T] {
    if n > 0 && !ptr.is_null() {
        // SAFETY: Caller guarantees `ptr` points to `n` valid initialized exclusive `T` elements.
        unsafe { slice::from_raw_parts_mut(ptr.cast::<T>(), n) }
    } else {
        &mut []
    }
}
