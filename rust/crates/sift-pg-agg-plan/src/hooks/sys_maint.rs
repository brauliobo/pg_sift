//! Hooks into `sift-ffi`: sys maint.

crate::agg_plan_hooks! {
    sys_maint: SysMaintHooks;
    [unsafe ] unsafe fn host_async_request_try(ops: *const sift_abi::HostMaintOps, index: *mut sift_abi::HostRel, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
    [unsafe ] unsafe fn host_bulk_load_pending(index: *mut sift_abi::HostRel) -> bool;
    [unsafe ] unsafe fn host_bulk_load_publish(index: *mut sift_abi::HostRel);
    [unsafe ] unsafe fn host_check_interrupts_try(err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
    [unsafe ] unsafe fn host_cut_free_end_try(ops: *const sift_abi::HostMaintOps, index: *mut sift_abi::HostRel, released: bool, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
    [unsafe ] unsafe fn host_dir_snap_info_try(index: *mut sift_abi::HostRel, out: *mut crate::plan::maint::orch::DirSnapInfo, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
    [unsafe ] unsafe fn host_errctx_pop(ctx: *mut core::ffi::c_void);
    [unsafe ] unsafe fn host_errctx_push(ctx: *mut core::ffi::c_void, index: *mut sift_abi::HostRel);
    [unsafe ] unsafe fn host_imm_extents_try(index: *mut sift_abi::HostRel, seg: *const sift_pg_base::abi::engine::CSiftSegEntry, ext_out: *mut *const sift_abi::ffi::CSiftExtent, k_out: *mut core::ffi::c_int, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
    [unsafe ] unsafe fn host_lock_try(index: *mut sift_abi::HostRel, wait: bool, mode: core::ffi::c_int, got_out: *mut bool, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
    [unsafe ] unsafe fn host_log_rewrite_try(index: *mut sift_abi::HostRel, all: bool, why: *const core::ffi::c_char, start_us: i64, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
    [unsafe ] unsafe fn host_log_stall_try(index: *mut sift_abi::HostRel, start_us: i64, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
    [unsafe ] unsafe fn host_merge_next_try(ops: *const sift_abi::HostMaintOps, index: *mut sift_abi::HostRel, force: bool, goal: core::ffi::c_int, propagate: bool, busy_out: *mut u64, res_out: *mut core::ffi::c_int, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
    [unsafe ] unsafe fn host_mops_is_index_try(ops: *const core::ffi::c_void, index: *mut sift_abi::HostRel, out: *mut bool, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
    [] safe fn host_note_wait_done(start_us: i64);
    [] safe fn host_now_us() -> i64;
    [unsafe ] unsafe fn host_page_unlock(index: *mut sift_abi::HostRel, mode: core::ffi::c_int);
    [unsafe ] unsafe fn host_progress_begin_try(index: *mut sift_abi::HostRel, job: core::ffi::c_int, phase: *const core::ffi::c_char, began_out: *mut bool, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
    [unsafe ] unsafe fn host_progress_end(began: bool);
    [unsafe ] unsafe fn host_promote_next_try(ops: *const sift_abi::HostMaintOps, index: *mut sift_abi::HostRel, propagate: bool, busy_out: *mut u64, res_out: *mut core::ffi::c_int, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
    [unsafe ] unsafe fn host_rewrite_due_try(ops: *const sift_abi::HostMaintOps, index: *mut sift_abi::HostRel, why_out: *mut *const core::ffi::c_char, all_out: *mut bool, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
    [unsafe ] unsafe fn host_schedule_f1_retry_try(index: *mut sift_abi::HostRel, retry_at: i64, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
    [unsafe ] unsafe fn host_seal_try(ops: *const sift_abi::HostMaintOps, index: *mut sift_abi::HostRel, force: bool, gen_out: *mut u64, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
    [unsafe ] unsafe fn host_step_lock_mode(ops: *const sift_abi::HostMaintOps) -> core::ffi::c_int;
    [unsafe ] unsafe fn host_wait_claim_try(index: *mut sift_abi::HostRel, generation: u64, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
    [unsafe ] unsafe fn host_worker_ok_try(index: *mut sift_abi::HostRel, job: core::ffi::c_int, began_us: i64, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
    [unsafe ] unsafe fn host_fill_progress(rel: u32, e: *mut crate::plan::maint::inspect::CMaintHistoryEntry);
    [] safe fn host_now() -> i64;
    [unsafe ] unsafe fn host_obs_view(m: *mut sift_abi::HostMaintTable, out: *mut crate::plan::maint::inspect::CMaintObsView);
    [] safe fn host_phase_visit_obs(which: core::ffi::c_int);
    [] safe fn host_rel_am_id(rel: u32) -> u8;
    [] safe fn host_rss_log(before: u64, after: u64, released: u64, budget: u64);
    [unsafe ] unsafe fn host_rss_sample(budget_out: *mut u64, rss_before_out: *mut u64, cache_bytes_out: *mut u64, heap_free_out: *mut u64);
    [] safe fn host_rss_trim(full_trim: bool) -> u64;
    [extern "C" ] safe fn sift_maint_table() -> *mut sift_abi::HostMaintTable;
    [unsafe ] unsafe fn host_lock(m: *mut sift_abi::HostMaintTable);
    [unsafe ] unsafe fn host_unlock(m: *mut sift_abi::HostMaintTable);
    [unsafe extern "C" ] unsafe fn sift_maint_begin(m: *mut sift_abi::HostMaintTable);
    [unsafe extern "C" ] unsafe fn sift_maint_end(m: *mut sift_abi::HostMaintTable);
    [unsafe ] unsafe fn host_claim_wait_try(index: *mut sift_abi::HostRel, generation: u64, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
    [unsafe ] unsafe fn host_vac_budget_try(limit_out: *mut u64, _err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
    [unsafe ] unsafe fn host_vac_ops_flags(ops: *const sift_abi::HostMaintOps, to_fixed_point: *mut bool, has_budget: *mut bool);
    [unsafe ] unsafe fn host_vac_say_deferred_try(msg_level: core::ffi::c_int, written: u64, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
}
