use crate::pg::NodeOpt;
use crate::plan::fields::pg_safe_fns;
use sift_abi::handles::{SiftAggParNode, SiftAggParSummary};
pub use sift_pg_agg_exec::compat::agg_pwt_ffi::inline_helpers::{sift_hbytes_init, sift_hbytes_put, sift_hbytes_room};
pub use sift_pg_agg_exec::compat::agg_pwt_ffi::par_exec::{sift_agg_par_run_end, sift_agg_par_run_new};
pub use sift_pg_agg_exec::compat::agg_pwt_ffi::par_fold_merge::{sift_agg_par_engine_end, sift_agg_par_engine_make};
pub use sift_pg_agg_exec::compat::agg_pwt_ffi::par_node::{sift_agg_par_participants, sift_agg_par_shape_fill};
pub use sift_pg_agg_exec::compat::agg_pwt_ffi::par_node_exec::sift_agg_par_launched;
pub use sift_pg_agg_exec::compat::agg_pwt_ffi::par_path::sift_agg_threads_price;
pub use sift_pg_agg_exec::compat::agg_pwt_ffi::par_path_add::{
    sift_agg_join_parallel_safe, sift_agg_par_add_path, sift_agg_par_add_rows, sift_agg_par_distinct_why,
    sift_agg_par_rows_serial_why,
};
pub use sift_pg_agg_exec::compat::agg_pwt_ffi::par_scope::{
    sift_agg_par_run, sift_agg_par_shareable, sift_agg_scope_member_key,
};
pub use sift_pg_agg_exec::compat::agg_pwt_ffi::topn_plan::{
    sift_agg_topn_bound, sift_agg_topn_desc, sift_agg_topn_explain,
};

pub unsafe extern "C" fn sift_agg_par_node_summary(a0: *const SiftAggParNode, a1: *mut SiftAggParSummary) {
    unsafe { sift_pg_agg_exec::compat::agg_pwt_ffi::par_node::sift_agg_par_node_summary(a0.cast(), a1.cast()) }
}

pg_safe_fns! {
    pub fn sift_agg_par_node_attached(node: NodeOpt<'_>) -> bool =>
        node.is_some_and(|node| sift_pg_agg_exec::compat::agg_pwt_ffi::par_node::sift_agg_par_node_attached(&*node.as_ptr().cast()));
    pub fn sift_agg_par_node_set_alone(node: NodeOpt<'_>, alone: bool) => {
        if let Some(node) = node {
            sift_pg_agg_exec::compat::agg_pwt_ffi::par_node::sift_agg_par_node_set_alone(&mut *node.as_ptr().cast(), alone);
        }
    };
}
