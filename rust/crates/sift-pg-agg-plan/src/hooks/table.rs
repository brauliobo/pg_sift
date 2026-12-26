pub use sift_pg_table::am::router::sift_tbl_is_f1_oid;
pub use sift_pg_table::col::api::cschema_serialize_vec;
/// # Safety
/// The caller must satisfy the underlying function’s pointer and lifetime requirements.
pub unsafe extern "C" fn sift_cdict_create(
    a0: *mut sift_abi::HostMemCtx,
) -> *mut core::ffi::c_void {
    // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    unsafe { sift_pg_table::col::dict::sift_cdict_create(a0).cast() }
}
/// # Safety
/// The caller must satisfy the underlying function’s pointer and lifetime requirements.
pub unsafe extern "C" fn sift_cdict_find(
    a0: *mut core::ffi::c_void,
    a1: *const core::ffi::c_char,
    a2: u32,
) -> i64 {
    // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    unsafe { sift_pg_table::col::dict::sift_cdict_find(a0.cast(), a1, a2) }
}
/// # Safety
/// The caller must satisfy the underlying function’s pointer and lifetime requirements.
pub unsafe extern "C" fn sift_rs_cdict_intern(
    a0: *mut core::ffi::c_void,
    a1: *const core::ffi::c_char,
    a2: u32,
    a3: *mut sift_abi::SiftErrBuf,
) -> u32 {
    // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    unsafe { sift_pg_table::col::dict::sift_rs_cdict_intern(a0.cast(), a1, a2, a3) }
}
pub use sift_pg_table::col_am::preds::sift_like_longest_run;
pub use sift_pg_table::col_am::preds::xtime_pair;
