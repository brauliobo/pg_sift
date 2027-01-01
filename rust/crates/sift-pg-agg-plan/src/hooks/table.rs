use sift_abi::handles::SiftCDict;
pub use sift_pg_table::am::router::sift_tbl_is_f1_oid;
pub use sift_pg_table::col::api::cschema_serialize_vec;
pub use sift_pg_table::col_am::preds::{sift_like_longest_run, xtime_pair};
pub unsafe fn sift_cdict_create(a0: sift_pg_base::pg::McxtRef<'_>) -> *mut SiftCDict {
    unsafe { sift_pg_table::col::dict::sift_cdict_create(a0.as_ptr().cast()).cast() }
}
pub unsafe fn sift_cdict_find(a0: *mut SiftCDict, a1: *const core::ffi::c_char, a2: u32) -> i64 {
    unsafe { sift_pg_table::col::dict::sift_cdict_find(a0.cast(), a1, a2) }
}
pub unsafe fn sift_rs_cdict_intern(
    a0: *mut SiftCDict,
    a1: *const core::ffi::c_char,
    a2: u32,
    a3: *mut sift_abi::SiftErrBuf,
) -> u32 {
    unsafe { sift_pg_table::col::dict::sift_rs_cdict_intern(a0.cast(), a1, a2, a3) }
}
