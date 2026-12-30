pub unsafe extern "C" fn sift_cc_policy_default(a0: *mut sift_pg_core::codec_policy::SiftCcPolicy) {
    unsafe { sift_pg_core::codec_policy::sift_cc_policy_default(a0) }
}
pub use sift_pg_core::shred::{
    sift_like_fold_ascii, sift_like_has_high, sift_like_needle_borrow, sift_like_parse, sift_like_shape_holds,
    sift_like_test,
};
