pub use sift_pg_col::am::tramps_b::key_value;
pub use sift_pg_col::am::tramps_b::sift_col_eq_pred;
pub use sift_pg_col::am::tramps_b::sift_col_plan_cache_memo;
pub use sift_pg_col::am::tramps_b::sift_col_rel;
/// # Safety
/// The caller must satisfy the underlying function’s pointer and lifetime requirements.
pub unsafe extern "C" fn sift_jrnl_changed(
    a0: *mut core::ffi::c_void,
    a1: *mut core::ffi::c_void,
    a2: *const core::ffi::c_void,
    a3: *mut core::ffi::c_void,
    a4: u32,
    a5: bool,
    a6: *mut core::ffi::c_void,
) -> core::ffi::c_int {
    // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    unsafe {
        sift_pg_col::am::tramps_b::sift_jrnl_changed(a0, a1.cast(), a2.cast(), a3, a4, a5, a6)
    }
}
/// # Safety
/// The caller must satisfy the underlying function’s pointer and lifetime requirements.
pub unsafe extern "C" fn sift_jrnl_inserted_rows(
    a0: *mut core::ffi::c_void,
    a1: *mut core::ffi::c_void,
    a2: *const core::ffi::c_void,
    a3: *mut core::ffi::c_void,
) -> u64 {
    // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    unsafe { sift_pg_col::am::tramps_b::sift_jrnl_inserted_rows(a0, a1.cast(), a2.cast(), a3) }
}
/// # Safety
/// The caller must satisfy the underlying function’s pointer and lifetime requirements.
pub unsafe extern "C" fn sift_jrnl_vouches(
    a0: *mut core::ffi::c_void,
    a1: *mut core::ffi::c_void,
    a2: *const core::ffi::c_void,
    a3: *mut core::ffi::c_void,
) -> core::ffi::c_int {
    // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    unsafe { sift_pg_col::am::tramps_b::sift_jrnl_vouches(a0, a1.cast(), a2.cast(), a3) }
}
pub use sift_pg_col::am::tramps_c::xtime_bound;
/// # Safety
/// The caller must satisfy the underlying function’s pointer and lifetime requirements.
pub unsafe extern "C" fn sift_scope_changed(
    a0: *mut core::ffi::c_void,
    a1: core::ffi::c_int,
    a2: *const core::ffi::c_void,
    a3: *mut core::ffi::c_void,
    a4: u32,
    a5: *const i64,
    a6: u32,
    a7: *mut core::ffi::c_void,
    a8: *mut core::ffi::c_void,
) -> core::ffi::c_int {
    // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    unsafe {
        sift_pg_col::scope::tramps::sift_scope_changed(
            a0.cast(),
            a1,
            a2.cast(),
            a3.cast(),
            a4,
            a5,
            a6,
            a7,
            a8.cast(),
        )
    }
}
pub use sift_pg_col::scope::tramps::sift_scope_fact_oid;
pub use sift_pg_col::scope::tramps::sift_scope_journal_managed;
/// # Safety
/// The caller must satisfy the underlying function’s pointer and lifetime requirements.
pub unsafe extern "C" fn sift_scope_legs_find(
    a0: *mut core::ffi::c_void,
    a1: core::ffi::c_int,
    a2: *mut core::ffi::c_void,
) -> core::ffi::c_int {
    // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    unsafe { sift_pg_col::scope::tramps::sift_scope_legs_find(a0.cast(), a1, a2.cast()) }
}
pub use sift_pg_col::scope::tramps::sift_scope_pairs_multiset;
/// # Safety
/// The caller must satisfy the underlying function’s pointer and lifetime requirements.
pub unsafe extern "C" fn sift_scope_take(
    a0: *mut core::ffi::c_void,
    a1: core::ffi::c_int,
    a2: *mut core::ffi::c_void,
    a3: *mut core::ffi::c_void,
) -> core::ffi::c_int {
    // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    unsafe { sift_pg_col::scope::tramps::sift_scope_take(a0.cast(), a1, a2.cast(), a3.cast()) }
}
