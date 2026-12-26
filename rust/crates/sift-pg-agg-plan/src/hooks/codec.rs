/// # Safety
/// The caller must satisfy the underlying function’s pointer and lifetime requirements.
pub unsafe extern "C" fn sift_cc_policy_default(a0: *mut core::ffi::c_void) {
    // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    unsafe { sift_pg_core::codec_policy::sift_cc_policy_default(a0.cast()) }
}
pub use sift_pg_core::shred::sift_like_fold_ascii;
pub use sift_pg_core::shred::sift_like_has_high;
pub use sift_pg_core::shred::sift_like_needle_borrow;
pub use sift_pg_core::shred::sift_like_parse;
pub use sift_pg_core::shred::sift_like_shape_holds;
pub use sift_pg_core::shred::sift_like_test;
