pub use sift_pg_agg_exec::compat::execution_kernels::explain_stats::sift_agg_explain_scan_stats;
pub use sift_pg_agg_exec::compat::execution_kernels::{aggk, make_strview};
pub unsafe fn sift_agg_first_free(a0: *mut core::ffi::c_void) {
    unsafe {
        sift_pg_agg_exec::compat::execution_kernels::first_exec::sift_agg_first_free(a0.cast())
    }
}
pub unsafe fn sift_agg_first_stats(
    a0: *const core::ffi::c_void,
) -> *const sift_pg_agg_abi::exec_first_exec::CSiftAggFirstStats {
    unsafe {
        sift_pg_agg_exec::compat::execution_kernels::first_exec::sift_agg_first_stats(a0.cast())
    }
}
pub use sift_pg_agg_exec::compat::execution_kernels::gpu_query_api::sift_agg_gpu_end;
pub unsafe extern "C" fn sift_agg_par_admit(
    a0: *mut sift_pg_agg_abi::pwt_abi_par::CSiftAggParShape,
    a1: usize,
) -> usize {
    unsafe {
        sift_pg_agg_exec::compat::execution_kernels::handles::sift_agg_par_admit(a0.cast(), a1)
    }
}
pub use sift_pg_agg_exec::compat::execution_kernels::handles::{
    group_int_datum, sift_agg_pipe_cells,
};
pub unsafe fn sift_spill_nparts_of(a0: *const core::ffi::c_void) -> u32 {
    unsafe { sift_pg_agg_exec::compat::execution_kernels::handles::sift_spill_nparts_of(a0.cast()) }
}
pub unsafe fn sift_spill_part_bytes(a0: *const core::ffi::c_void, a1: u32) -> u64 {
    unsafe {
        sift_pg_agg_exec::compat::execution_kernels::handles::sift_spill_part_bytes(a0.cast(), a1)
    }
}
pub unsafe fn sift_spill_part_records(a0: *const core::ffi::c_void, a1: u32) -> u64 {
    unsafe {
        sift_pg_agg_exec::compat::execution_kernels::handles::sift_spill_part_records(a0.cast(), a1)
    }
}
pub unsafe fn sift_spill_total_bytes(a0: *const core::ffi::c_void) -> u64 {
    unsafe {
        sift_pg_agg_exec::compat::execution_kernels::handles::sift_spill_total_bytes(a0.cast())
    }
}
const _: unsafe extern "C" fn(sift_pg_agg_abi::exec_window::CWinI128, core::ffi::c_int) -> u64 =
    sift_agg_scaled_numeric_export;
pub unsafe extern "C" fn sift_agg_scaled_numeric_export(
    a0: sift_pg_agg_abi::exec_window::CWinI128,
    a1: core::ffi::c_int,
) -> u64 {
    unsafe {
        sift_pg_agg_exec::compat::execution_kernels::host_shims::sift_agg_scaled_numeric(
            sift_abi::ffi::CSiftI128 {
                lo: a0.lo,
                hi: a0.hi,
            },
            a1,
        )
    }
}
pub use sift_pg_agg_exec::compat::execution_kernels::host_shims::sift_agg_scaled_numeric as host_shims_sift_agg_scaled_numeric;
pub use sift_pg_agg_exec::compat::execution_kernels::leaf::dist::sift_r3_dist_hash_budget;
pub use sift_pg_agg_exec::compat::execution_kernels::open_scan_ffi::{
    sift_agg_open_scan_ok, sift_agg_spec_batch_fits,
};
pub use sift_pg_agg_exec::compat::execution_kernels::pipe_payload::{
    sift_agg_pipe_gather_payload, sift_agg_pipe_null_payload, sift_agg_pipe_pairs_batch,
    sift_rs_agg_pipe_level_of,
};
pub use sift_pg_agg_exec::compat::execution_kernels::star_lazy_index_ffi::{
    SiftRsStarLazyMatchIndexKeysAtArgs, sift_rs_star_lazy_const_op_ok,
    sift_rs_star_lazy_match_index_keys_at,
};
pub unsafe fn sift_agg_rows_end(a0: *mut core::ffi::c_void) {
    unsafe { sift_pg_agg_exec::compat::execution_kernels::topn_rows::sift_agg_rows_end(a0.cast()) }
}
pub unsafe fn sift_agg_rows_key(a0: *const core::ffi::c_void, a1: i32, a2: *mut bool) -> u64 {
    unsafe {
        sift_pg_agg_exec::compat::execution_kernels::topn_rows::sift_agg_rows_key(a0.cast(), a1, a2)
    }
}
pub unsafe fn sift_agg_rows_source(a0: *mut core::ffi::c_void, a1: u32) {
    unsafe {
        sift_pg_agg_exec::compat::execution_kernels::topn_rows::sift_agg_rows_source(a0.cast(), a1)
    }
}
pub unsafe fn sift_agg_topk_run_end(a0: *mut core::ffi::c_void) {
    unsafe {
        sift_pg_agg_exec::compat::execution_kernels::topn_topk_run::sift_agg_topk_run_end(a0.cast())
    }
}
pub use sift_pg_agg_exec::compat::execution_kernels::two_direct::{
    sift_agg_pct_cont_of, sift_agg_pct_disc_of,
};
pub use sift_pg_agg_exec::compat::execution_kernels::two_plan_ffi::{
    SiftRsTwoCoversAllArgs, sift_rs_two_bin_op_of, sift_rs_two_covers_all,
    sift_rs_two_elem_cols_ok, sift_rs_two_inner_header_ok, sift_rs_two_is_mapped_pres_rcol,
    sift_rs_two_map_inner_elem_agg, sift_rs_two_mapping_entity_dim, sift_rs_two_plan_header_ok,
};
pub use sift_pg_agg_exec::compat::execution_kernels::win_plan_ffi::{
    SiftRsWinParseFrameArgs, sift_rs_win_parse_frame, sift_rs_win_prefix_func_ok,
};
