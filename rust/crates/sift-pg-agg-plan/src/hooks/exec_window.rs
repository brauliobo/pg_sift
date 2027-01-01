use crate::pg::NodeOpt;
pub use sift_pg_agg_exec::compat::execution_kernels::c_api::sift_agg_group_update_cells;
pub use sift_pg_agg_exec::compat::execution_kernels::c_api::{
    group_bulk_settle, group_compact_batch, group_dist_init, group_gid_fold_slice, group_sets_settle,
};
pub use sift_pg_agg_exec::compat::execution_kernels::c_api::{sift_agg_rows_finish, sift_agg_rows_next};
use sift_pg_base::pg::borrow::PgRefOpt;
pub unsafe fn sift_agg_rows_skip(a0: NodeOpt<'_>, a1: i64) {
    unsafe { sift_pg_agg_exec::compat::execution_kernels::c_api::sift_agg_rows_skip(a0.as_ptr().cast(), a1) }
}
pub use sift_pg_agg_exec::compat::execution_kernels::c_api::{sift_str_batch_upsert, sift_wide_batch_init};
pub use sift_pg_agg_exec::compat::execution_kernels::c_bridges::sift_rs_win_validate_rolling_frame;
