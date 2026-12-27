use crate::plan::consts::{
    F_FLOAT8_FLOAT4, F_FLOAT8_INT2, F_FLOAT8_INT4, F_FLOAT8_INT8, F_INT4_INT2, F_INT8_INT2,
    F_INT8_INT4, F_NUMERIC_INT2, F_NUMERIC_INT4, F_NUMERIC_INT8,
};
use core::ffi::c_void;
use core::slice;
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
pub unsafe fn pb_slice_ro<'a, T>(ptr: *const c_void, n: usize) -> &'a [T] {
    if n > 0 && !ptr.is_null() {
        unsafe { slice::from_raw_parts(ptr.cast::<T>(), n) }
    } else {
        &[]
    }
}
#[inline]
pub unsafe fn pb_slice_mut<'a, T>(ptr: *mut c_void, n: usize) -> &'a mut [T] {
    if n > 0 && !ptr.is_null() {
        unsafe { slice::from_raw_parts_mut(ptr.cast::<T>(), n) }
    } else {
        &mut []
    }
}
