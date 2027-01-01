use core::ffi::{CStr, c_char, c_int};
use sift_agg_exec::argext::argext_aggref_dir;
pub unsafe fn sift_rs_argext_aggref_dir(
    name: *const c_char,
    in_sift_ns: bool,
    has_distinct: bool,
    has_order: bool,
    is_normal_kind: bool,
    is_variadic: bool,
) -> c_int {
    if name.is_null() {
        return -1;
    }
    let bytes = unsafe { CStr::from_ptr(name) }.to_bytes();
    argext_aggref_dir(bytes, in_sift_ns, has_distinct, has_order, is_normal_kind, is_variadic)
}
