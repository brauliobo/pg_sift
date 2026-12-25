//! Compact 1-line `SiftPbLeafArgs` leaf query/op helpers shared across `pb/*.rs`
//! to eliminate repetitive multi-line struct-init boilerplate.

use core::ffi::c_void;
use core::slice;

use sift_host::SiftError;

use super::{PBO_LIST, PBQ_LIST_MEM_OID, SiftPbLeafArgs, pb_op, pb_q};

const F_FLOAT8_INT2: u64 = 235;
const F_FLOAT8_INT4: u64 = 316;
const F_FLOAT8_INT8: u64 = 482;
const F_FLOAT8_FLOAT4: u64 = 311;
const F_NUMERIC_INT2: u64 = 1782;
const F_NUMERIC_INT4: u64 = 1740;
const F_NUMERIC_INT8: u64 = 1781;
const F_INT4_INT2: u64 = 313;
const F_INT8_INT2: u64 = 754;
const F_INT8_INT4: u64 = 481;

#[inline]
pub(crate) fn pb_q0(op: u32) -> SiftPbLeafArgs {
    let mut a = SiftPbLeafArgs::default();
    pb_q(op, &mut a);
    a
}

#[inline]
pub(crate) fn pb_q1(op: u32, p0: *mut c_void) -> SiftPbLeafArgs {
    let mut a = SiftPbLeafArgs::default();
    a.p[0] = p0;
    pb_q(op, &mut a);
    a
}

#[inline]
pub(crate) fn pb_q_sub(op: u32, p0: *mut c_void, u0: u64) -> SiftPbLeafArgs {
    let mut a = SiftPbLeafArgs::default();
    a.p[0] = p0;
    a.u[0] = u0;
    pb_q(op, &mut a);
    a
}

#[inline]
pub(crate) fn pb_q_i0(op: u32, p0: *mut c_void, i0: i64) -> SiftPbLeafArgs {
    let mut a = SiftPbLeafArgs::default();
    a.p[0] = p0;
    a.i[0] = i0;
    pb_q(op, &mut a);
    a
}

#[inline]
pub(crate) fn pb_op1(op: u32, sub: u64, p0: *mut c_void) -> Result<SiftPbLeafArgs, SiftError> {
    let mut a = SiftPbLeafArgs::default();
    a.u[0] = sub;
    a.p[0] = p0;
    pb_op(op, &mut a)?;
    Ok(a)
}

#[inline]
pub(crate) fn pb_op2(
    op: u32,
    sub: u64,
    p0: *mut c_void,
    p1: *mut c_void,
) -> Result<SiftPbLeafArgs, SiftError> {
    let mut a = SiftPbLeafArgs::default();
    a.u[0] = sub;
    a.p[0] = p0;
    a.p[1] = p1;
    pb_op(op, &mut a)?;
    Ok(a)
}

#[inline]
pub(crate) fn pb_op3(
    op: u32,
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
    pb_op(op, &mut a)?;
    Ok(a)
}

#[inline]
pub(crate) fn pb_op_run(op: u32, mut a: SiftPbLeafArgs) -> Result<SiftPbLeafArgs, SiftError> {
    pb_op(op, &mut a)?;
    Ok(a)
}

#[inline]
pub(crate) fn set_b(a: &mut SiftPbLeafArgs, v: Result<bool, SiftError>) -> Result<(), SiftError> {
    a.u[0] = u64::from(v?);
    Ok(())
}

#[inline]
pub(crate) fn set_p(
    a: &mut SiftPbLeafArgs,
    v: Result<*mut c_void, SiftError>,
) -> Result<(), SiftError> {
    a.p[0] = v?;
    Ok(())
}

#[inline]
pub(crate) fn set_i(a: &mut SiftPbLeafArgs, v: Result<i64, SiftError>) -> Result<(), SiftError> {
    a.i[0] = v?;
    Ok(())
}

#[inline]
pub(crate) fn set_f(a: &mut SiftPbLeafArgs, v: Result<f64, SiftError>) -> Result<(), SiftError> {
    a.d[0] = v?;
    Ok(())
}

#[inline]
pub(crate) fn set_u(a: &mut SiftPbLeafArgs, v: Result<u64, SiftError>) -> Result<(), SiftError> {
    a.u[0] = v?;
    Ok(())
}

#[inline]
pub(crate) fn is_widening_int_cast(funcid: u64, include_float4: bool) -> bool {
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
pub(crate) fn pb_list_append_oid(list: *mut c_void, oid: u32) -> Result<*mut c_void, SiftError> {
    let mut a = SiftPbLeafArgs::default();
    a.u[0] = 2;
    a.p[0] = list;
    a.u[1] = u64::from(oid);
    pb_op(PBO_LIST, &mut a)?;
    Ok(a.p[0])
}

#[inline]
pub(crate) fn pb_list_append_int(list: *mut c_void, val: i32) -> Result<*mut c_void, SiftError> {
    let mut a = SiftPbLeafArgs::default();
    a.u[0] = 1;
    a.p[0] = list;
    a.i[0] = i64::from(val);
    pb_op(PBO_LIST, &mut a)?;
    Ok(a.p[0])
}

#[inline]
pub(crate) fn pb_list_append_unique_oid(
    list: *mut c_void,
    oid: u32,
) -> Result<*mut c_void, SiftError> {
    if pb_q_sub(PBQ_LIST_MEM_OID, list, u64::from(oid)).u[0] != 0 {
        return Ok(list);
    }
    pb_list_append_oid(list, oid)
}

#[inline]
pub(crate) unsafe fn pb_slice_ro<'a, T>(ptr: *const c_void, n: usize) -> &'a [T] {
    if n > 0 && !ptr.is_null() {
        // SAFETY: Caller guarantees `ptr` points to `n` valid initialized `T` elements.
        unsafe { slice::from_raw_parts(ptr.cast::<T>(), n) }
    } else {
        &[]
    }
}

#[inline]
pub(crate) unsafe fn pb_slice_mut<'a, T>(ptr: *mut c_void, n: usize) -> &'a mut [T] {
    if n > 0 && !ptr.is_null() {
        // SAFETY: Caller guarantees `ptr` points to `n` valid initialized exclusive `T` elements.
        unsafe { slice::from_raw_parts_mut(ptr.cast::<T>(), n) }
    } else {
        &mut []
    }
}
