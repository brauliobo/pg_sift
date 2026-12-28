use sift_abi::handles::SiftVexprCtx;
pub use sift_pg_agg_exec::compat::agg_core_b_ffi::col_scan::sift_agg_col_scan_rel_paths;
pub use sift_pg_agg_exec::compat::agg_core_b_ffi::pg_exec::sift_agg_wide_overflow;
pub use sift_pg_agg_exec::compat::agg_core_b_ffi::pipe_exec::{
    pipe_call_sink_rs, pipe_check_filter_raises, pipe_evaluate_key, pipe_filter_residual,
    pipe_filter_residual_head, pipe_free_residuals, pipe_raise_exists, pipe_raise_expression_gate,
    pipe_raise_gate, pipe_raise_late_row, pipe_reach_groups, pipe_series_begin, pipe_series_next,
    sift_agg_key_expr_reset, sift_agg_pipe_finish, sift_agg_pipe_new, sift_agg_pipe_run,
    sift_agg_pipe_semi,
};
pub use sift_pg_agg_exec::compat::agg_core_b_ffi::prune_exec::{
    sift_agg_part_prune_at_start, sift_agg_part_prune_pack, sift_agg_part_prune_packed,
    sift_agg_part_prune_plan, sift_agg_part_prune_start_share,
};
pub use sift_pg_agg_exec::compat::agg_core_b_ffi::scan_exec::sift_agg_exec_detach_bypassed;
pub use sift_pg_agg_exec::compat::agg_core_b_ffi::shells::{
    sift_agg_col_order_ok, sift_ht_init_ex, sift_ht_reserve_batch, sift_ht_upsert_wide_lazy,
    sift_rec_distinct_count, sift_rec_merge, sift_rec_merge_state, sift_text_bytes_equal,
    sift_tlht_upsert_batch,
};
pub use sift_pg_agg_exec::compat::agg_core_b_ffi::shells_ext::{
    agg_osa_takes, sift_agg_osa_eligible,
};
pub use sift_pg_agg_exec::compat::agg_core_b_ffi::shells_vexpr::{
    sift_distinct_row_key, sift_dkey_null,
};
pub unsafe extern "C" fn sift_vexpr_ctx_new(a0: *mut sift_abi::HostMemCtx) -> *mut SiftVexprCtx {
    unsafe { sift_pg_agg_exec::compat::agg_core_b_ffi::shells_vexpr::sift_vexpr_ctx_new(a0).cast() }
}
pub use sift_pg_agg_exec::compat::agg_core_b_ffi::sql_exec::{
    sift_approx_vec_ok, sift_stats_refusal,
};
pub use sift_pg_agg_exec::compat::agg_core_b_ffi::stream_plan::{
    stream_plan_eligible, stream_plan_source_count, stream_plan_source_usable,
    stream_plan_try_source, stream_spec_alloc, stream_spec_commit, stream_spec_counts,
    stream_spec_intern_filter, stream_spec_read_aggregate, stream_spec_read_key,
};
pub unsafe extern "C" fn sift_ht_presize(a0: *mut sift_pg_agg_abi::vector::CSiftSaltedHT, a1: u32) {
    unsafe { sift_pg_agg_exec::compat::agg_core_b_ffi::shells::sift_ht_presize(a0, a1) }
}
pub unsafe fn sift_ht_upsert_batch(
    a0: *mut sift_pg_agg_abi::vector::CSiftSaltedHT,
    a1: *const u64,
    a2: *const sift_pg_agg_abi::acc_group_fast::CSiftInlineKey16,
    a3: u32,
    a4: *mut *mut sift_pg_agg_abi::vector::CSiftAggSlot64,
) -> u32 {
    unsafe {
        sift_pg_agg_exec::compat::agg_core_b_ffi::shells::sift_ht_upsert_batch(
            a0,
            a1,
            a2.cast(),
            a3,
            a4,
        )
    }
}
pub unsafe fn sift_rec_flush_ht(
    a0: *mut sift_pg_agg_abi::vector::CSiftSaltedHT,
    a1: *const sift_pg_agg_abi::group::CSiftRadixShape,
    a2: *mut sift_abi::PgNode,
    a3: unsafe extern "C" fn(*mut core::ffi::c_void, u64, *const u8, u32),
    a4: *mut sift_abi::PgNode,
) {
    unsafe {
        sift_pg_agg_exec::compat::agg_core_b_ffi::shells::sift_rec_flush_ht(
            a0,
            a1,
            a2.cast(),
            (a3 as *const u8).cast(),
            a4.cast(),
        )
    }
}
