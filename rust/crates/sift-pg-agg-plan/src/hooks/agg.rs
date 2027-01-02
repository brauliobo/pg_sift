pub use crate::plan::star::run_exports::sift_agg_star_close;
use sift_abi::handles::SiftAggStarRun;
pub unsafe extern "C" fn sift_agg_star_one_pass(a0: *const SiftAggStarRun) -> bool {
    unsafe { crate::plan::star::run_exports::sift_agg_star_one_pass(a0.cast()) }
}
