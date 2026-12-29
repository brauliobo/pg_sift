use sift_abi::handles::{SiftAggParNode, SiftAggParSummary};
pub use sift_pg_agg_exec::compat::agg_pwt_ffi::inline_helpers::{
    sift_hbytes_init, sift_hbytes_put, sift_hbytes_room,
};
pub unsafe extern "C" fn sift_agg_par_run_end(a0: *mut core::ffi::c_void) {
    unsafe { sift_pg_agg_exec::compat::agg_pwt_ffi::par_exec::sift_agg_par_run_end(a0.cast()) }
}
pub unsafe extern "C" fn sift_agg_par_run_new(
    a0: *mut sift_pg_agg_abi::pwt_abi_par::CSiftAggParDsmHdr,
    a1: *const core::ffi::c_void,
    a2: *mut core::ffi::c_void,
) -> *mut core::ffi::c_void {
    unsafe {
        sift_pg_agg_exec::compat::agg_pwt_ffi::par_exec::sift_agg_par_run_new(a0, a1.cast(), a2)
            .cast()
    }
}
pub unsafe extern "C" fn sift_agg_par_engine_end(a0: *mut core::ffi::c_void) {
    unsafe {
        sift_pg_agg_exec::compat::agg_pwt_ffi::par_fold_merge::sift_agg_par_engine_end(a0.cast())
    }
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
pub unsafe extern "C" fn sift_agg_par_node_summary(
    a0: *const SiftAggParNode,
    a1: *mut SiftAggParSummary,
) {
    unsafe {
        sift_pg_agg_exec::compat::agg_pwt_ffi::par_node::sift_agg_par_node_summary(
            a0.cast(),
            a1.cast(),
        )
    }
}
pub use sift_pg_agg_exec::compat::agg_pwt_ffi::par_node::{
    sift_agg_par_participants, sift_agg_par_shape_fill,
};
pub unsafe extern "C" fn sift_agg_par_launched(
    a0: *mut core::ffi::c_void,
    a1: *mut sift_abi::HostMemCtx,
    a2: *mut sift_pg_agg_abi::pwt_abi_par::CSiftParMemBudget,
) {
    unsafe {
        sift_pg_agg_exec::compat::agg_pwt_ffi::par_node_exec::sift_agg_par_launched(
            a0.cast(),
            a1,
            a2,
        )
    }
}
pub unsafe extern "C" fn sift_agg_threads_price(
    a0: *mut sift_abi::HostPlannerInfo,
    a1: *mut core::ffi::c_void,
    a2: *const sift_pg_agg_abi::agg::CSiftAggSpec,
    a3: *const core::ffi::c_void,
    a4: f64,
    a5: f64,
    a6: *mut core::ffi::c_void,
) {
    unsafe {
        sift_pg_agg_exec::compat::agg_pwt_ffi::par_path::sift_agg_threads_price(
            a0,
            a1.cast(),
            a2,
            a3.cast(),
            a4,
            a5,
            a6.cast(),
        )
    }
}
pub use sift_pg_agg_exec::compat::agg_pwt_ffi::par_path_add::sift_agg_join_parallel_safe;
pub unsafe extern "C" fn sift_agg_par_add_path(
    a0: *mut sift_abi::HostPlannerInfo,
    a1: *mut core::ffi::c_void,
    a2: *mut core::ffi::c_void,
    a3: *const sift_pg_agg_abi::agg::CSiftAggSpec,
    a4: *const core::ffi::c_void,
    a5: *const core::ffi::c_void,
    a6: *mut core::ffi::c_void,
    a7: *mut core::ffi::c_void,
    a8: f64,
    a9: f64,
    a10: f64,
    a11: *mut core::ffi::c_void,
    a12: f64,
    a13: bool,
) -> *const core::ffi::c_char {
    unsafe {
        sift_pg_agg_exec::compat::agg_pwt_ffi::par_path_add::sift_agg_par_add_path(
            a0,
            a1.cast(),
            a2,
            a3,
            a4.cast(),
            a5,
            a6,
            a7,
            a8,
            a9,
            a10,
            a11,
            a12,
            a13,
        )
    }
}
pub unsafe extern "C" fn sift_agg_par_add_rows(
    a0: *mut sift_abi::HostPlannerInfo,
    a1: *mut core::ffi::c_void,
    a2: *const sift_pg_agg_abi::agg::CSiftAggSpec,
    a3: *const core::ffi::c_void,
    a4: *const core::ffi::c_void,
    a5: *mut core::ffi::c_void,
    a6: f64,
    a7: f64,
) -> *const core::ffi::c_char {
    unsafe {
        sift_pg_agg_exec::compat::agg_pwt_ffi::par_path_add::sift_agg_par_add_rows(
            a0,
            a1.cast(),
            a2,
            a3.cast(),
            a4.cast(),
            a5,
            a6,
            a7,
        )
    }
}
pub use sift_pg_agg_exec::compat::agg_pwt_ffi::par_path_add::{
    sift_agg_par_distinct_why, sift_agg_par_rows_serial_why,
};
pub use sift_pg_agg_exec::compat::agg_pwt_ffi::par_radix::sift_par_worker_attach_custom;
pub use sift_pg_agg_exec::compat::agg_pwt_ffi::par_scope::{
    sift_agg_par_run, sift_agg_par_shareable, sift_agg_scope_member_key,
};
pub use sift_pg_agg_exec::compat::agg_pwt_ffi::pg_leaves::{mcxt_chunk_cx, mcxt_switch};
pub use sift_pg_agg_exec::compat::agg_pwt_ffi::topn_plan::{
    sift_agg_topn_bound, sift_agg_topn_desc, sift_agg_topn_explain,
};
pub unsafe fn sift_agg_par_node_attached(a0: *const sift_abi::PgNode) -> bool {
    unsafe {
        sift_pg_agg_exec::compat::agg_pwt_ffi::par_node::sift_agg_par_node_attached(a0.cast())
    }
}
pub unsafe fn sift_agg_par_node_set_alone(a0: *mut sift_abi::PgNode, a1: bool) {
    unsafe {
        sift_pg_agg_exec::compat::agg_pwt_ffi::par_node::sift_agg_par_node_set_alone(a0.cast(), a1)
    }
}
