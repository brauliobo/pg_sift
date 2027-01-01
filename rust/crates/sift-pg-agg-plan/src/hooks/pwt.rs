use crate::pg::NodeOpt;
use sift_abi::handles::{SiftAggParNode, SiftAggParSummary};
pub use sift_pg_agg_exec::compat::agg_pwt_ffi::inline_helpers::{sift_hbytes_init, sift_hbytes_put, sift_hbytes_room};
pub unsafe extern "C" fn sift_agg_par_run_end(a0: *mut core::ffi::c_void) {
    unsafe { sift_pg_agg_exec::compat::agg_pwt_ffi::par_exec::sift_agg_par_run_end(a0.cast()) }
}
pub unsafe extern "C" fn sift_agg_par_run_new(
    a0: *mut sift_pg_agg_abi::pwt_abi_par::CSiftAggParDsmHdr,
    a1: *const core::ffi::c_void,
    a2: *mut core::ffi::c_void,
) -> *mut core::ffi::c_void {
    unsafe { sift_pg_agg_exec::compat::agg_pwt_ffi::par_exec::sift_agg_par_run_new(a0, a1.cast(), a2).cast() }
}
pub unsafe extern "C" fn sift_agg_par_engine_end(a0: *mut core::ffi::c_void) {
    unsafe { sift_pg_agg_exec::compat::agg_pwt_ffi::par_fold_merge::sift_agg_par_engine_end(a0.cast()) }
}
pub unsafe extern "C" fn sift_agg_par_engine_make(
    a0: *mut core::ffi::c_void,
    a1: *const sift_pg_agg_abi::agg::CSiftAggSpec,
    a2: *mut sift_abi::HostMemCtx,
    a3: *mut sift_abi::HostMemCtx,
    a4: *mut core::ffi::c_void,
    a5: *mut sift_pg_agg_abi::pwt_abi_par::CSiftAggParDsmHdr,
    a6: *const sift_pg_agg_abi::pwt_abi_wt::CSiftAggScanSrc,
    a7: *mut core::ffi::c_void,
    a8: *mut core::ffi::c_void,
) {
    unsafe {
        sift_pg_agg_exec::compat::agg_pwt_ffi::par_fold_merge::sift_agg_par_engine_make(
            a0.cast(),
            a1,
            a2,
            a3,
            a4.cast(),
            a5,
            a6,
            a7,
            a8.cast(),
        )
    }
}
pub unsafe extern "C" fn sift_agg_par_node_summary(a0: *const SiftAggParNode, a1: *mut SiftAggParSummary) {
    unsafe { sift_pg_agg_exec::compat::agg_pwt_ffi::par_node::sift_agg_par_node_summary(a0.cast(), a1.cast()) }
}
pub use sift_pg_agg_exec::compat::agg_pwt_ffi::par_node::{sift_agg_par_participants, sift_agg_par_shape_fill};
pub unsafe extern "C" fn sift_agg_par_launched(
    a0: *mut core::ffi::c_void,
    a1: *mut sift_abi::HostMemCtx,
    a2: *mut sift_pg_agg_abi::pwt_abi_par::CSiftParMemBudget,
) {
    unsafe { sift_pg_agg_exec::compat::agg_pwt_ffi::par_node_exec::sift_agg_par_launched(a0.cast(), a1, a2) }
}
pub use sift_pg_agg_exec::compat::agg_pwt_ffi::par_path::sift_agg_threads_price;
pub use sift_pg_agg_exec::compat::agg_pwt_ffi::par_path_add::{
    sift_agg_join_parallel_safe, sift_agg_par_add_path, sift_agg_par_add_rows,
};
pub use sift_pg_agg_exec::compat::agg_pwt_ffi::par_path_add::{
    sift_agg_par_distinct_why, sift_agg_par_rows_serial_why,
};
pub use sift_pg_agg_exec::compat::agg_pwt_ffi::par_scope::{
    sift_agg_par_run, sift_agg_par_shareable, sift_agg_scope_member_key,
};
pub use sift_pg_agg_exec::compat::agg_pwt_ffi::topn_plan::{
    sift_agg_topn_bound, sift_agg_topn_desc, sift_agg_topn_explain,
};
pub unsafe fn sift_agg_par_node_attached(node: NodeOpt<'_>) -> bool {
    node.is_some_and(|node| unsafe {
        sift_pg_agg_exec::compat::agg_pwt_ffi::par_node::sift_agg_par_node_attached(&*node.as_ptr().cast())
    })
}
pub unsafe fn sift_agg_par_node_set_alone(node: NodeOpt<'_>, alone: bool) {
    if let Some(node) = node {
        unsafe {
            sift_pg_agg_exec::compat::agg_pwt_ffi::par_node::sift_agg_par_node_set_alone(
                &mut *node.as_ptr().cast(),
                alone,
            )
        }
    }
}
