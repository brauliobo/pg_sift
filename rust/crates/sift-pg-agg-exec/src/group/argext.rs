use core::ffi::{CStr, c_char, c_int};
pub use sift_agg_exec::argext::{SIFT_ARG_MAX, SIFT_ARG_MIN};
use sift_agg_exec::argext::{argext_aggref_dir, argext_is_better};
pub fn sift_rs_argext_is_better(dir: c_int, cmp_res: i32) -> bool {
    argext_is_better(dir, cmp_res)
}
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
    argext_aggref_dir(
        bytes,
        in_sift_ns,
        has_distinct,
        has_order,
        is_normal_kind,
        is_variadic,
    )
}
