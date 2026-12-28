use core::ffi::c_void;
use sift_abi::{HostBufFile, HostMemCtx, PgSharedFileSet, SiftErrBuf, SiftStatus};
unsafe extern "C" {
    pub(super) fn sift_f2s_pg_error_seg_corrupt(
        p0: *mut c_void,
        p1: *mut c_void,
        u1: u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_error_corrupt(
        p0: *mut c_void,
        p1: *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_error_damage_other_data(
        p0: *mut c_void,
        p1: *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_error_invariant_fail(
        p0: *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_error_bad_opt_err(
        p0: *mut c_void,
        p1: *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_error_unsupported_member_err(
        p0: *mut c_void,
        p1: *mut c_void,
        u1: u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_error_limit_exceeded_err(
        p0: *mut c_void,
        p1: *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_error_w4_unsupported_dims_err(error: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_f2s_pg_error_w5b_open_stale_err(
        i0: i64,
        p0: *mut c_void,
        u1: u64,
        u2: u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_error_w6a_err_budget_small(
        u1: u64,
        u2: u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_error_w5b_check_pair_types(
        p0: *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_error_pred_lf(
        p0: *mut c_void,
        p1: *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_error_w6a_validate_index_shape(
        p0: *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_error_fileset_open_files(
        p0: *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_error_w5a_batch_alloc(u1: u64, error: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_f2s_pg_error_flip_page(error: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_f2s_pg_gate_scope(error: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "testing")]
    pub(super) fn sift_f2s_pg_gate_scope_lookup(error: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_f2s_pg_gate_scope_handoff(error: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_f2s_pg_gate_scope_handoff_end(error: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_f2s_pg_gate_scope_next(error: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_f2s_pg_gate_build_scan(error: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_f2s_pg_gate_scope_deltas(error: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_f2s_pg_call_sec_read_raw(
        p0: *mut c_void,
        p1: *mut c_void,
        p2: *mut c_void,
        u1: u64,
        u2: u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_call_write_append(
        p0: *mut c_void,
        p1: *mut c_void,
        p2: *mut c_void,
        u1: u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_call_write_at(
        p0: *mut c_void,
        p1: *mut c_void,
        p2: *mut c_void,
        u1: u64,
        u2: u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_call_write_mark(
        p0: *mut c_void,
        p1: *mut c_void,
        u1: u64,
        u2: u64,
        u3: u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_call_write_mark_reused(
        p0: *mut c_void,
        p1: *mut c_void,
        u1: u64,
        u2: u64,
        u3: u64,
        out_u4: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_call_added_cube(
        i0: i64,
        p0: *mut c_void,
        p1: *mut c_void,
        p2: *mut c_void,
        p3: *mut c_void,
        out_u1: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_owns(
        i0: i64,
        i1: i64,
        p0: *mut sift_abi::HostScope,
        out_u1: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_alloc_set_context_create_internal(
        p0: *mut HostMemCtx,
        p1: *mut c_void,
        u1: u64,
        out_p2: *mut *mut HostMemCtx,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_mem_allocset_exact_create(
        p0: *mut HostMemCtx,
        p1: *mut c_void,
        out_p2: *mut *mut HostMemCtx,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_cache_create_context_in(
        p0: *mut c_void,
        out_p2: *mut *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_mem_delete_release(
        p0: *mut HostMemCtx,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_memory_context_alloc_zero(
        p0: *mut HostMemCtx,
        p1: *mut c_void,
        p2: *mut c_void,
        u1: u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_memory_context_delete(
        p0: *mut HostMemCtx,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_memory_context_reset(
        p0: *mut HostMemCtx,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_memory_context_alloc_huge(
        u1: u64,
        u2: u64,
        out_p0: *mut *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_repalloc_huge(
        p0: *mut c_void,
        u1: u64,
        out_p0: *mut *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_mem_alloc(
        p0: *mut c_void,
        p1: *mut HostMemCtx,
        u1: u64,
        out_p2: *mut *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_mem_init(
        i0: i64,
        p0: *mut c_void,
        p1: *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_mem_init_sub(
        p0: *mut c_void,
        p1: *mut c_void,
        p2: *mut HostMemCtx,
        u1: u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_mem_used_fuse_par_merge_worker(
        p0: *mut c_void,
        out_u1: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_mem_end(p0: *mut c_void, error: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_f2s_pg_init_string_info(
        p0: *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_explain_property_uinteger(
        p0: *mut c_void,
        p1: *mut c_void,
        u1: u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_explain_property_text(
        p0: *mut c_void,
        p1: *mut c_void,
        p2: *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_explain_open_group(
        p0: *mut c_void,
        p1: *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_explain_close_group(
        p0: *mut c_void,
        p1: *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_spool_new_file(
        p0: *mut c_void,
        p1: *mut c_void,
        out_p3: *mut *mut HostBufFile,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_fs_create(
        p0: *mut HostMemCtx,
        p1: *mut PgSharedFileSet,
        p2: *mut c_void,
        u1: u64,
        out_p3: *mut *mut HostBufFile,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_fs_open(
        p0: *mut c_void,
        p1: *mut PgSharedFileSet,
        p2: *mut c_void,
        u1: u64,
        out_p3: *mut *mut HostBufFile,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_buffile_write(
        p0: *mut HostBufFile,
        p1: *mut c_void,
        u1: u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_buf_file_read_exact(
        p0: *mut HostBufFile,
        p1: *mut c_void,
        u1: u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_buf_file_export_file_set(
        p0: *mut c_void,
        u1: u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_palloc_object(
        p0: *mut PgSharedFileSet,
        p1: *mut c_void,
        p2: *mut HostMemCtx,
        u1: u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_file_set_create(
        p0: *mut PgSharedFileSet,
        p1: *mut c_void,
        out_i0: *mut i64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_file_set_open(
        p0: *mut c_void,
        p1: *mut c_void,
        out_i0: *mut i64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_check_for_interrupts(
        i0: i64,
        i1: i64,
        p0: *mut c_void,
        u1: u64,
        u3: u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_scope_spill_init(
        p0: *mut c_void,
        p1: *mut c_void,
        p2: *mut HostMemCtx,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_scope_spill_append(
        p0: *mut c_void,
        p1: *mut c_void,
        u1: u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_scope_spill_seal(
        p0: *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_scope_spill_seek(
        p0: *mut c_void,
        u1: u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_scope_spill_position(
        p0: *mut c_void,
        p1: *mut c_void,
        u1: u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_scope_spill_read(
        p0: *mut c_void,
        p1: *mut c_void,
        u1: u64,
        u2: u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_scope_spill_free(
        p0: *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_colz_require(
        i0: i64,
        p0: *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_opt_stream_verify_v2(
        p0: *mut c_void,
        p1: *mut c_void,
        u1: u64,
        out_u2: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_spool_write(
        p0: *mut c_void,
        p1: *mut c_void,
        u1: u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_spool_rewind(p0: *mut c_void, error: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_f2s_pg_spool_read(
        p0: *mut c_void,
        p1: *mut c_void,
        u1: u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_spool_budget(
        u1: u64,
        out_p0: *mut *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_spool_close(p0: *mut c_void, error: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_f2s_pg_xid_to_fxid(
        i0: i64,
        p0: *mut c_void,
        p1: *mut c_void,
        p2: *mut c_void,
        p3: *mut c_void,
        p4: *mut c_void,
        u1: u64,
        u2: u64,
        u3: u64,
        u4: u64,
        u5: u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_part_set_read_page_w5a_part_set_read_page(
        p0: *mut sift_pg_col::host::types::CSiftPart,
        p1: *mut c_void,
        u1: u64,
        u2: u64,
        out_p1: *mut *mut c_void,
        out_u2: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_manifest_new_gen(
        p0: *mut c_void,
        u1: u64,
        out_u2: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_manifest_read_parts(
        p0: *mut c_void,
        p1: *mut c_void,
        out_i0: *mut i64,
        out_p2: *mut *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_manifest_read_range(
        p0: *mut c_void,
        p1: *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_manifest_any_partition(
        p0: *mut c_void,
        p1: *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_struct_read_begin(
        p0: *mut c_void,
        p1: *mut c_void,
        p2: *mut c_void,
        u1: u64,
        u3: u64,
        out_u2: *mut u64,
        out_u4: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_tail_write_preferred(
        i0: i64,
        p0: *mut c_void,
        p1: *mut c_void,
        p2: *mut c_void,
        p3: *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_horizon_u64(
        p0: *mut c_void,
        out_u1: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_horizon_vacuum_read_begin(
        p0: *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_xact_touch_bridge_pin_rel(
        p0: *mut c_void,
        out_u1: *mut u64,
        out_u2: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_horizon_read_guard(
        p0: *mut c_void,
        out_u1: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_vacuum_delay_point(error: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_f2s_pg_f2_pace_pay(error: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_f2s_pg_maxalign(
        u1: u64,
        u2: u64,
        out_p0: *mut *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
}
