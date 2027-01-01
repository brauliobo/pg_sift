use crate::pg::NodeOpt;
use sift_abi::handles::SiftAggRows;
use sift_pg_base::pg::borrow::PgRefOpt;
pub unsafe extern "C" fn sift_window_step(a0: *mut core::ffi::c_void) -> bool {
    unsafe { sift_pg_agg_exec::compat::execution_kernels::c_api::sift_window_step(a0.cast()) }
}
pub use sift_pg_agg_exec::compat::execution_kernels::c_api::sift_agg_group_update_cells;
pub use sift_pg_agg_exec::compat::execution_kernels::c_api::{
    group_agg_datum, group_bulk_next, group_bulk_settle, group_compact_batch, group_compact_next, group_dist_init,
    group_gid_fold_slice, group_key_datums, group_sets_settle, group_tlht_next,
};
pub unsafe extern "C" fn sift_agg_rows_finish(a0: *mut SiftAggRows) {
    unsafe { sift_pg_agg_exec::compat::execution_kernels::c_api::sift_agg_rows_finish(a0.cast()) }
}
pub unsafe extern "C" fn sift_agg_rows_next(a0: *mut SiftAggRows, a1: *mut u32, a2: *mut u64) -> bool {
    unsafe { sift_pg_agg_exec::compat::execution_kernels::c_api::sift_agg_rows_next(a0.cast(), a1, a2) }
}
pub use sift_pg_agg_exec::compat::execution_kernels::c_api::{sift_str_batch_upsert, sift_wide_batch_init};
pub use sift_pg_agg_exec::compat::execution_kernels::c_bridges::sift_rs_win_validate_rolling_frame;
pub unsafe fn sift_agg_first_new(
    a0: sift_pg_base::pg::McxtRef<'_>,
    a1: NodeOpt<'_>,
    a2: &sift_pg_agg_abi::exec_first_exec::CSiftAggFirstKeys,
    a3: u64,
) -> *mut sift_abi::PgNode {
    unsafe {
        sift_pg_agg_exec::compat::execution_kernels::c_api::sift_agg_first_new(
            a0.as_ptr().cast(),
            a1.as_ptr().cast(),
            a2,
            a3,
        )
        .cast()
    }
}
pub unsafe fn sift_agg_first_next(a0: NodeOpt<'_>, a1: NodeOpt<'_>) -> bool {
    unsafe {
        sift_pg_agg_exec::compat::execution_kernels::c_api::sift_agg_first_next(a0.as_ptr().cast(), a1.as_ptr().cast())
    }
}
pub unsafe fn sift_agg_first_offer(a0: NodeOpt<'_>, a1: NodeOpt<'_>) {
    unsafe {
        sift_pg_agg_exec::compat::execution_kernels::c_api::sift_agg_first_offer(a0.as_ptr().cast(), a1.as_ptr().cast())
    }
}
pub unsafe fn sift_agg_rows_skip(a0: NodeOpt<'_>, a1: i64) {
    unsafe { sift_pg_agg_exec::compat::execution_kernels::c_api::sift_agg_rows_skip(a0.as_ptr().cast(), a1) }
}
