use sift_abi::handles::SiftAggStarRun;
pub unsafe fn sift_agg_star_close(a0: *mut sift_abi::PgNode) {
    unsafe { crate::plan::star::run_exports::sift_agg_star_close(a0.cast()) }
}
pub unsafe extern "C" fn sift_agg_star_one_pass(a0: *const SiftAggStarRun) -> bool {
    unsafe { crate::plan::star::run_exports::sift_agg_star_one_pass(a0.cast()) }
}
pub unsafe extern "C" fn sift_agg_star_open(
    a0: *mut SiftAggStarRun,
    a1: u32,
    a2: u32,
) -> core::ffi::c_int {
    unsafe { crate::plan::star::run_exports::sift_agg_star_open(a0.cast(), a1, a2) as _ }
}
