/// # Safety
/// The caller must satisfy the underlying function’s pointer and lifetime requirements.
pub unsafe extern "C" fn sift_window_step(a0: *mut core::ffi::c_void) -> bool {
    // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    unsafe { sift_pg_agg_exec::compat::execution_kernels::c_api::sift_window_step(a0.cast()) }
}
pub use sift_pg_agg_exec::compat::execution_kernels::c_api::group_agg_datum;
pub use sift_pg_agg_exec::compat::execution_kernels::c_api::group_bulk_next;
pub use sift_pg_agg_exec::compat::execution_kernels::c_api::group_bulk_settle;
pub use sift_pg_agg_exec::compat::execution_kernels::c_api::group_compact_batch;
pub use sift_pg_agg_exec::compat::execution_kernels::c_api::group_compact_next;
pub use sift_pg_agg_exec::compat::execution_kernels::c_api::group_dist_init;
pub use sift_pg_agg_exec::compat::execution_kernels::c_api::group_gid_fold_slice;
pub use sift_pg_agg_exec::compat::execution_kernels::c_api::group_key_datums;
pub use sift_pg_agg_exec::compat::execution_kernels::c_api::group_sets_settle;
pub use sift_pg_agg_exec::compat::execution_kernels::c_api::group_tlht_next;
/// # Safety
/// The caller must satisfy the underlying function’s pointer and lifetime requirements.
pub unsafe extern "C" fn sift_agg_first_new(
    a0: *mut sift_abi::HostMemCtx,
    a1: *mut core::ffi::c_void,
    a2: *const sift_pg_agg_abi::exec_first_exec::CSiftAggFirstKeys,
    a3: u64,
) -> *mut core::ffi::c_void {
    // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    unsafe {
        sift_pg_agg_exec::compat::execution_kernels::c_api::sift_agg_first_new(a0, a1, a2, a3)
            .cast()
    }
}
/// # Safety
/// The caller must satisfy the underlying function’s pointer and lifetime requirements.
pub unsafe extern "C" fn sift_agg_first_next(
    a0: *mut core::ffi::c_void,
    a1: *mut core::ffi::c_void,
) -> bool {
    // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    unsafe {
        sift_pg_agg_exec::compat::execution_kernels::c_api::sift_agg_first_next(a0.cast(), a1)
    }
}
/// # Safety
/// The caller must satisfy the underlying function’s pointer and lifetime requirements.
pub unsafe extern "C" fn sift_agg_first_offer(
    a0: *mut core::ffi::c_void,
    a1: *mut core::ffi::c_void,
) {
    // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    unsafe {
        sift_pg_agg_exec::compat::execution_kernels::c_api::sift_agg_first_offer(a0.cast(), a1)
    }
}
pub use sift_pg_agg_exec::compat::execution_kernels::c_api::sift_agg_group_update_cells;
/// # Safety
/// The caller must satisfy the underlying function’s pointer and lifetime requirements.
pub unsafe extern "C" fn sift_agg_rows_finish(a0: *mut core::ffi::c_void) {
    // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    unsafe { sift_pg_agg_exec::compat::execution_kernels::c_api::sift_agg_rows_finish(a0.cast()) }
}
/// # Safety
/// The caller must satisfy the underlying function’s pointer and lifetime requirements.
pub unsafe extern "C" fn sift_agg_rows_next(
    a0: *mut core::ffi::c_void,
    a1: *mut u32,
    a2: *mut u64,
) -> bool {
    // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    unsafe {
        sift_pg_agg_exec::compat::execution_kernels::c_api::sift_agg_rows_next(a0.cast(), a1, a2)
    }
}
/// # Safety
/// The caller must satisfy the underlying function’s pointer and lifetime requirements.
pub unsafe extern "C" fn sift_agg_rows_skip(a0: *mut core::ffi::c_void, a1: i64) {
    // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    unsafe { sift_pg_agg_exec::compat::execution_kernels::c_api::sift_agg_rows_skip(a0.cast(), a1) }
}
pub use sift_pg_agg_exec::compat::execution_kernels::c_api::sift_str_batch_upsert;
pub use sift_pg_agg_exec::compat::execution_kernels::c_api::sift_wide_batch_build;
pub use sift_pg_agg_exec::compat::execution_kernels::c_api::sift_wide_batch_init;
pub use sift_pg_agg_exec::compat::execution_kernels::c_api::sift_wide_batch_upsert;
pub use sift_pg_agg_exec::compat::execution_kernels::c_api::sift_wide_dict_upsert;
pub use sift_pg_agg_exec::compat::execution_kernels::c_bridges::sift_rs_win_validate_rolling_frame;
