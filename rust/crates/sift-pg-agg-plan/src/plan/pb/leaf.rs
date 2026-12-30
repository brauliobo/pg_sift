use crate::plan::consts::{
    F_FLOAT8_FLOAT4, F_FLOAT8_INT2, F_FLOAT8_INT4, F_FLOAT8_INT8, F_INT4_INT2, F_INT8_INT2, F_INT8_INT4,
    F_NUMERIC_INT2, F_NUMERIC_INT4, F_NUMERIC_INT8,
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
pub unsafe fn pb_slice_ro<'a, T>(ptr: *const u8, n: usize) -> &'a [T] {
    if n > 0 && !ptr.is_null() {
        unsafe {
            {
                let ptr: *const T = ptr.cast();
                crate::guard::opt_slice(ptr, n)
            }
        }
    } else {
        &[]
    }
}
#[inline]
pub unsafe fn pb_slice_mut<'a, T>(ptr: *mut u8, n: usize) -> &'a mut [T] {
    if n > 0 && !ptr.is_null() {
        unsafe {
            {
                let ptr: *mut T = ptr.cast();
                crate::guard::opt_slice_mut(ptr, n)
            }
        }
    } else {
        &mut []
    }
}
