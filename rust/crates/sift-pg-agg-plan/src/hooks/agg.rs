/// # Safety
/// The caller must satisfy the underlying function’s pointer and lifetime requirements.
pub unsafe extern "C" fn sift_agg_star_close(a0: *mut core::ffi::c_void) {
    // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    unsafe { crate::plan::star::run_exports::sift_agg_star_close(a0.cast()) }
}
/// # Safety
/// The caller must satisfy the underlying function’s pointer and lifetime requirements.
pub unsafe extern "C" fn sift_agg_star_one_pass(a0: *const core::ffi::c_void) -> bool {
    // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    unsafe { crate::plan::star::run_exports::sift_agg_star_one_pass(a0.cast()) }
}
/// # Safety
/// The caller must satisfy the underlying function’s pointer and lifetime requirements.
pub unsafe extern "C" fn sift_agg_star_open(
    a0: *mut core::ffi::c_void,
    a1: u32,
    a2: u32,
) -> core::ffi::c_int {
    // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    unsafe { crate::plan::star::run_exports::sift_agg_star_open(a0.cast(), a1, a2) as _ }
}
