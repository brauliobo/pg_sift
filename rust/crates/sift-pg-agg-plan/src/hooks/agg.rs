pub unsafe extern "C" fn sift_agg_star_close(a0: *mut core::ffi::c_void) {
    unsafe { crate::plan::star::run_exports::sift_agg_star_close(a0.cast()) }
}
pub unsafe extern "C" fn sift_agg_star_one_pass(a0: *const core::ffi::c_void) -> bool {
    unsafe { crate::plan::star::run_exports::sift_agg_star_one_pass(a0.cast()) }
}
pub unsafe extern "C" fn sift_agg_star_open(
    a0: *mut core::ffi::c_void,
    a1: u32,
    a2: u32,
) -> core::ffi::c_int {
    unsafe { crate::plan::star::run_exports::sift_agg_star_open(a0.cast(), a1, a2) as _ }
}
