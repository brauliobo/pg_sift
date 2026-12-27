//! Compact 1-line `SiftPbLeafArgs` leaf query/op helpers shared across `pb/*.rs`
//! to eliminate repetitive multi-line struct-init boilerplate.

use crate::plan::host::pg_leaf;
use core::ffi::c_void;
use core::slice;

use sift_host::SiftError;

use super::SiftPbLeafArgs;

use crate::plan::consts::{
    F_FLOAT8_FLOAT4, F_FLOAT8_INT2, F_FLOAT8_INT4, F_FLOAT8_INT8, F_INT4_INT2, F_INT8_INT2,
    F_INT8_INT4, F_NUMERIC_INT2, F_NUMERIC_INT4, F_NUMERIC_INT8,
};

#[inline]
pub fn pb_op1(
    op: impl FnOnce(&mut SiftPbLeafArgs) -> Result<(), SiftError>,
    sub: u64,
    p0: *mut c_void,
) -> Result<SiftPbLeafArgs, SiftError> {
    let mut a = SiftPbLeafArgs::default();
    a.u[0] = sub;
    a.p[0] = p0;
    op(&mut a)?;
    Ok(a)
}

#[inline]
pub fn pb_op2(
    op: impl FnOnce(&mut SiftPbLeafArgs) -> Result<(), SiftError>,
    sub: u64,
    p0: *mut c_void,
    p1: *mut c_void,
) -> Result<SiftPbLeafArgs, SiftError> {
    let mut a = SiftPbLeafArgs::default();
    a.u[0] = sub;
    a.p[0] = p0;
    a.p[1] = p1;
    op(&mut a)?;
    Ok(a)
}

#[inline]
pub fn pb_op3(
    op: impl FnOnce(&mut SiftPbLeafArgs) -> Result<(), SiftError>,
    sub: u64,
    p0: *mut c_void,
    p1: *mut c_void,
    p2: *mut c_void,
) -> Result<SiftPbLeafArgs, SiftError> {
    let mut a = SiftPbLeafArgs::default();
    a.u[0] = sub;
    a.p[0] = p0;
    a.p[1] = p1;
    a.p[2] = p2;
    op(&mut a)?;
    Ok(a)
}

#[inline]
pub fn pb_op_run(
    op: impl FnOnce(&mut SiftPbLeafArgs) -> Result<(), SiftError>,
    mut a: SiftPbLeafArgs,
) -> Result<SiftPbLeafArgs, SiftError> {
    op(&mut a)?;
    Ok(a)
}

#[inline]
pub fn set_b(a: &mut SiftPbLeafArgs, v: Result<bool, SiftError>) -> Result<(), SiftError> {
    a.u[0] = u64::from(v?);
    Ok(())
}

#[inline]
pub fn set_p(a: &mut SiftPbLeafArgs, v: Result<*mut c_void, SiftError>) -> Result<(), SiftError> {
    a.p[0] = v?;
    Ok(())
}

#[inline]
pub fn set_i(a: &mut SiftPbLeafArgs, v: Result<i64, SiftError>) -> Result<(), SiftError> {
    a.i[0] = v?;
    Ok(())
}

#[inline]
pub fn set_f(a: &mut SiftPbLeafArgs, v: Result<f64, SiftError>) -> Result<(), SiftError> {
    a.d[0] = v?;
    Ok(())
}

#[inline]
pub fn set_u(a: &mut SiftPbLeafArgs, v: Result<u64, SiftError>) -> Result<(), SiftError> {
    a.u[0] = v?;
    Ok(())
}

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
pub fn pb_list_append_oid(list: *mut c_void, oid: u32) -> Result<*mut c_void, SiftError> {
    pg_leaf::append_oid(list, u64::from(oid))
}

#[inline]
pub fn pb_list_append_int(list: *mut c_void, val: i32) -> Result<*mut c_void, SiftError> {
    pg_leaf::append_int(list, i64::from(val))
}

#[inline]
pub fn pb_list_member_oid(list: *mut c_void, oid: u32) -> bool {
    crate::plan::host::client::contains_oid(list, u64::from(oid)) != 0
}

#[inline]
pub fn pb_list_append_unique_oid(list: *mut c_void, oid: u32) -> Result<*mut c_void, SiftError> {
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
