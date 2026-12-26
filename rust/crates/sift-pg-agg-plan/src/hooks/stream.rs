pub use sift_pg_agg_exec::compat::agg_core_b_ffi::col_scan::sift_agg_col_scan_rel_paths;
pub use sift_pg_agg_exec::compat::agg_core_b_ffi::pg_exec::sift_agg_wide_overflow;
pub use sift_pg_agg_exec::compat::agg_core_b_ffi::pipe_exec::pipe_call_sink_rs;
pub use sift_pg_agg_exec::compat::agg_core_b_ffi::pipe_exec::pipe_pg_host_rs;
pub use sift_pg_agg_exec::compat::agg_core_b_ffi::pipe_exec::sift_agg_key_expr_reset;
pub use sift_pg_agg_exec::compat::agg_core_b_ffi::pipe_exec::sift_agg_pipe_finish;
pub use sift_pg_agg_exec::compat::agg_core_b_ffi::pipe_exec::sift_agg_pipe_new;
pub use sift_pg_agg_exec::compat::agg_core_b_ffi::pipe_exec::sift_agg_pipe_run;
pub use sift_pg_agg_exec::compat::agg_core_b_ffi::pipe_exec::sift_agg_pipe_semi;
pub use sift_pg_agg_exec::compat::agg_core_b_ffi::prune_exec::sift_agg_part_prune_at_start;
pub use sift_pg_agg_exec::compat::agg_core_b_ffi::prune_exec::sift_agg_part_prune_pack;
pub use sift_pg_agg_exec::compat::agg_core_b_ffi::prune_exec::sift_agg_part_prune_packed;
pub use sift_pg_agg_exec::compat::agg_core_b_ffi::prune_exec::sift_agg_part_prune_plan;
pub use sift_pg_agg_exec::compat::agg_core_b_ffi::prune_exec::sift_agg_part_prune_start_share;
pub use sift_pg_agg_exec::compat::agg_core_b_ffi::scan_exec::sift_agg_exec_detach_bypassed;
pub use sift_pg_agg_exec::compat::agg_core_b_ffi::shells::sift_agg_col_order_ok;
pub use sift_pg_agg_exec::compat::agg_core_b_ffi::shells::sift_ht_init_ex;
pub use sift_pg_agg_exec::compat::agg_core_b_ffi::shells::sift_ht_reserve_batch;
pub use sift_pg_agg_exec::compat::agg_core_b_ffi::shells::sift_ht_upsert_wide_lazy;
pub use sift_pg_agg_exec::compat::agg_core_b_ffi::shells::sift_rec_distinct_count;
pub use sift_pg_agg_exec::compat::agg_core_b_ffi::shells::sift_rec_merge;
pub use sift_pg_agg_exec::compat::agg_core_b_ffi::shells::sift_rec_merge_state;
pub use sift_pg_agg_exec::compat::agg_core_b_ffi::shells::sift_text_bytes_equal;
pub use sift_pg_agg_exec::compat::agg_core_b_ffi::shells::sift_tlht_upsert_batch;
pub use sift_pg_agg_exec::compat::agg_core_b_ffi::shells_ext::agg_osa_takes;
pub use sift_pg_agg_exec::compat::agg_core_b_ffi::shells_ext::sift_agg_osa_eligible;
pub use sift_pg_agg_exec::compat::agg_core_b_ffi::shells_vexpr::sift_distinct_collation_ok;
pub use sift_pg_agg_exec::compat::agg_core_b_ffi::shells_vexpr::sift_distinct_row_key;
pub use sift_pg_agg_exec::compat::agg_core_b_ffi::shells_vexpr::sift_dkey_null;
/// # Safety
/// The caller must satisfy the underlying function’s pointer and lifetime requirements.
pub unsafe extern "C" fn sift_vexpr_ctx_new(
    a0: *mut sift_abi::HostMemCtx,
) -> *mut core::ffi::c_void {
    // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    unsafe { sift_pg_agg_exec::compat::agg_core_b_ffi::shells_vexpr::sift_vexpr_ctx_new(a0).cast() }
}
pub use sift_pg_agg_exec::compat::agg_core_b_ffi::sql_exec::sift_approx_vec_ok;
pub use sift_pg_agg_exec::compat::agg_core_b_ffi::sql_exec::sift_stats_refusal;
pub use sift_pg_agg_exec::compat::agg_core_b_ffi::stream_plan::stream_host_rs;
/// # Safety
/// The caller must satisfy the underlying function’s pointer and lifetime requirements.
pub unsafe extern "C" fn sift_ht_presize(a0: *mut sift_pg_agg_abi::vector::CSiftSaltedHT, a1: u32) {
    // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    unsafe { sift_pg_agg_exec::compat::agg_core_b_ffi::shells::sift_ht_presize(a0.cast(), a1) }
}
/// # Safety
/// The caller must satisfy the underlying function’s pointer and lifetime requirements.
pub unsafe extern "C" fn sift_ht_upsert_batch(
    a0: *mut sift_pg_agg_abi::vector::CSiftSaltedHT,
    a1: *const u64,
    a2: *const sift_pg_agg_abi::acc_group_fast::CSiftInlineKey16,
    a3: u32,
    a4: *mut *mut sift_pg_agg_abi::vector::CSiftAggSlot64,
) -> u32 {
    // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    unsafe {
        sift_pg_agg_exec::compat::agg_core_b_ffi::shells::sift_ht_upsert_batch(
            a0.cast(),
            a1.cast(),
            a2.cast(),
            a3,
            a4.cast(),
        )
    }
}
/// # Safety
/// The caller must satisfy the underlying function’s pointer and lifetime requirements.
pub unsafe extern "C" fn sift_rec_flush_ht(
    a0: *mut sift_pg_agg_abi::vector::CSiftSaltedHT,
    a1: *const sift_pg_agg_abi::group::CSiftRadixShape,
    a2: *mut core::ffi::c_void,
    a3: unsafe extern "C" fn(*mut core::ffi::c_void, u64, *const u8, u32),
    a4: *mut core::ffi::c_void,
) {
    // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    unsafe {
        sift_pg_agg_exec::compat::agg_core_b_ffi::shells::sift_rec_flush_ht(
            a0.cast(),
            a1.cast(),
            a2.cast(),
            a3 as *const core::ffi::c_void,
            a4.cast(),
        )
    }
}
