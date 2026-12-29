use sift_abi::handles::SiftAggRows;
pub unsafe extern "C" fn sift_window_step(a0: *mut core::ffi::c_void) -> bool {
    unsafe { sift_pg_agg_exec::compat::execution_kernels::c_api::sift_window_step(a0.cast()) }
}
pub use sift_pg_agg_exec::compat::execution_kernels::c_api::sift_agg_group_update_cells;
pub use sift_pg_agg_exec::compat::execution_kernels::c_api::{
    group_agg_datum, group_bulk_next, group_bulk_settle, group_compact_batch, group_compact_next,
    group_dist_init, group_gid_fold_slice, group_key_datums, group_sets_settle, group_tlht_next,
};
pub unsafe extern "C" fn sift_agg_rows_finish(a0: *mut SiftAggRows) {
    unsafe { sift_pg_agg_exec::compat::execution_kernels::c_api::sift_agg_rows_finish(a0.cast()) }
}
pub unsafe extern "C" fn sift_agg_rows_next(
    a0: *mut SiftAggRows,
    a1: *mut u32,
    a2: *mut u64,
) -> bool {
    unsafe {
        sift_pg_agg_exec::compat::execution_kernels::c_api::sift_agg_rows_next(a0.cast(), a1, a2)
    }
}
pub use sift_pg_agg_exec::compat::execution_kernels::c_api::{
    sift_str_batch_upsert, sift_wide_batch_init,
};
pub use sift_pg_agg_exec::compat::execution_kernels::c_bridges::sift_rs_win_validate_rolling_frame;
pub unsafe fn sift_agg_first_new(
    a0: *mut sift_abi::HostMemCtx,
    a1: *mut sift_abi::PgNode,
    a2: *const sift_pg_agg_abi::exec_first_exec::CSiftAggFirstKeys,
    a3: u64,
) -> *mut sift_abi::PgNode {
    unsafe {
        sift_pg_agg_exec::compat::execution_kernels::c_api::sift_agg_first_new(
            a0,
            a1.cast(),
            a2,
            a3,
        )
        .cast()
    }
}
pub unsafe fn sift_agg_first_next(a0: *mut sift_abi::PgNode, a1: *mut sift_abi::PgNode) -> bool {
    unsafe {
        sift_pg_agg_exec::compat::execution_kernels::c_api::sift_agg_first_next(
            a0.cast(),
            a1.cast(),
        )
    }
}
pub unsafe fn sift_agg_first_offer(a0: *mut sift_abi::PgNode, a1: *mut sift_abi::PgNode) {
    unsafe {
        sift_pg_agg_exec::compat::execution_kernels::c_api::sift_agg_first_offer(
            a0.cast(),
            a1.cast(),
        )
    }
}
pub unsafe fn sift_agg_rows_skip(a0: *mut sift_abi::PgNode, a1: i64) {
    unsafe { sift_pg_agg_exec::compat::execution_kernels::c_api::sift_agg_rows_skip(a0.cast(), a1) }
}
