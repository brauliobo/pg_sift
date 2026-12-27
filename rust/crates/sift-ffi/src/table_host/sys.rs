use sift_pg_table::host::SysHost;

pub(super) static TABLE: SysHost = SysHost {
    #[cfg(feature = "host-pg")]
    dsm_host_code_id: crate::sys::crt::vis_dsm_ops::dsm_host_code_id,
    #[cfg(feature = "host-pg")]
    sift_cache_charge: crate::sys::crt::cachebudget_ops::sift_cache_charge,
    #[cfg(feature = "host-pg")]
    sift_errctx_push: crate::sys::crt::errctx_extlock::sift_errctx_push,
    #[cfg(feature = "host-pg")]
    sift_errctx_pop: crate::sys::crt::errctx_extlock::sift_errctx_pop,
    #[cfg(feature = "host-pg")]
    sift_cache_commit: crate::sys::crt::host::cache_prog::sift_cache_commit,
    #[cfg(feature = "host-pg")]
    sift_cache_create_context: crate::sys::crt::host::cache_prog::sift_cache_create_context,
    #[cfg(feature = "host-pg")]
    sift_cache_delete_context: crate::sys::crt::cachebudget_ops::sift_cache_delete_context,
    #[cfg(feature = "host-pg")]
    sift_cache_discard_all: crate::sys::crt::host::cache_prog::sift_cache_discard_all,
    #[cfg(feature = "host-pg")]
    sift_cache_free: crate::sys::crt::host::cache_prog::sift_cache_free,
    #[cfg(feature = "host-pg")]
    sift_cache_limit_bytes: crate::sys::crt::cachebudget_evict::sift_cache_limit_bytes,
    #[cfg(feature = "host-pg")]
    sift_cache_register: crate::sys::crt::cachebudget_evict::sift_cache_register,
    #[cfg(feature = "host-pg")]
    sift_cache_resync_context: crate::sys::crt::host::cache_prog::sift_cache_resync_context,
    #[cfg(feature = "host-pg")]
    sift_cache_room: crate::sys::crt::host::cache_prog::sift_cache_room,
    #[cfg(feature = "host-pg")]
    sift_cache_scan_bytes: crate::sys::crt::cachebudget_evict::sift_cache_scan_bytes,
    #[cfg(feature = "host-pg")]
    sift_cache_tick: crate::sys::crt::cachebudget_evict::sift_cache_tick,
    #[cfg(feature = "host-pg")]
    sift_cache_used_in_xact: crate::sys::crt::cachebudget_evict::sift_cache_used_in_xact,
    #[cfg(feature = "host-pg")]
    sift_col_shred_leaf: |a, attno, i, def| {
        // SAFETY: the caller upholds the contract of the target.
        unsafe { crate::sys::root::col::jsonb::sift_col_shred_leaf(a.cast(), attno, i, def) }
    },
    #[cfg(feature = "host-pg")]
    sift_col_shred_nleaves: |a, attno| {
        // SAFETY: the caller upholds the contract of the target.
        unsafe { crate::sys::root::col::jsonb::sift_col_shred_nleaves(a.cast(), attno) }
    },
    #[cfg(feature = "host-pg")]
    sift_col_shred_reset_keys: |a| {
        // SAFETY: the caller upholds the contract of the target.
        unsafe { crate::sys::root::col::jsonb::sift_col_shred_reset_keys(a.cast()) }
    },
    #[cfg(feature = "host-pg")]
    sift_dsm_why: crate::sys::csys::shm_dsmreg::sift_dsm_why,
    #[cfg(feature = "host-pg")]
    sift_esc_buckets: crate::sys::shm::tbl_fast_intent::sift_esc_buckets,
    #[cfg(feature = "host-pg")]
    sift_esc_coarse_enter: crate::sys::shm::tbl_fast_intent::sift_esc_coarse_enter,
    #[cfg(feature = "host-pg")]
    sift_esc_coarse_leave: crate::sys::shm::tbl_fast_intent::sift_esc_coarse_leave,
    #[cfg(feature = "host-pg")]
    sift_esc_dir_cap: crate::sys::shm::tbl_fast_intent::sift_esc_dir_cap,
    #[cfg(feature = "host-pg")]
    sift_esc_dir_drop: crate::sys::shm::tbl_fast_intent::sift_esc_dir_drop,
    #[cfg(feature = "host-pg")]
    sift_esc_dir_reap: crate::sys::shm::tbl_fast_intent::sift_esc_dir_reap,
    #[cfg(feature = "host-pg")]
    sift_esc_entries: crate::sys::shm::tbl_fast_intent::sift_esc_entries,
    #[cfg(feature = "host-pg")]
    sift_esc_in_the_way: crate::sys::shm::tbl_fast_intent::sift_esc_in_the_way,
    #[cfg(feature = "host-pg")]
    sift_f2_pace_pages: crate::sys::maint::pace_crash::sift_f2_pace_pages,
    #[cfg(feature = "host-pg")]
    sift_f2_pace_reset: crate::sys::maint::pace_crash::sift_f2_pace_reset,
    #[cfg(feature = "host-pg")]
    sift_f2_step_budget: crate::sys::maint::pace_crash::sift_f2_step_budget,
    #[cfg(feature = "host-pg")]
    sift_fast_intent_bytes: crate::sys::shm::tbl_fast_intent::sift_fast_intent_bytes,
    #[cfg(feature = "host-pg")]
    sift_fast_intent_conflict: crate::sys::shm::tbl_fast_intent::sift_fast_intent_conflict,
    #[cfg(feature = "host-pg")]
    sift_fast_intent_init: crate::sys::shm::tbl_fast_intent::sift_fast_intent_init,
    #[cfg(feature = "host-pg")]
    sift_fast_intent_release_all: crate::sys::shm::tbl_fast_intent::sift_fast_intent_release_all,
    #[cfg(feature = "host-pg")]
    sift_fast_intent_restore: crate::sys::shm::tbl_fast_intent::sift_fast_intent_restore,
    #[cfg(feature = "host-pg")]
    sift_fast_intent_set: crate::sys::shm::tbl_fast_intent::sift_fast_intent_set,
    #[cfg(feature = "host-pg")]
    sift_horizon: crate::sys::crt::host::runtime::sift_horizon,
    #[cfg(feature = "host-pg")]
    sift_horizon_read_guard: crate::sys::crt::host::runtime::sift_horizon_read_guard,
    #[cfg(feature = "host-pg")]
    sift_horizon_read_unguard: crate::sys::crt::horizon::sift_horizon_read_unguard,
    #[cfg(feature = "host-pg")]
    sift_horizon_vacuum_read_end: crate::sys::crt::horizon::sift_horizon_vacuum_read_end,
    #[cfg(feature = "host-pg")]
    sift_index_retirement_begin: crate::sys::crt::host::worker_par::sift_index_retirement_begin,
    #[cfg(feature = "host-pg")]
    sift_lease_gen_cursor: crate::sys::shm::shm_lease::sift_lease_gen_cursor,
    #[cfg(feature = "host-pg")]
    sift_lease_vblock_cursor: crate::sys::shm::shm_lease::sift_lease_vblock_cursor,
    #[cfg(feature = "host-pg")]
    #[cfg(feature = "testing")]
    sift_lease_vblock_forget: crate::sys::shm::shm_lease::sift_lease_vblock_forget,
    #[cfg(feature = "host-pg")]
    sift_maint_busy: crate::sys::maint::core_ops_req::sift_maint_busy,
    #[cfg(feature = "host-pg")]
    sift_maint_here_available: crate::sys::maint::runtime::sift_maint_here_available,
    #[cfg(feature = "host-pg")]
    sift_maint_rel_vacuum_begin: crate::sys::maint::step_drain_ops::sift_maint_rel_vacuum_begin,
    #[cfg(feature = "host-pg")]
    sift_maint_rel_vacuum_end: crate::sys::maint::step_drain_ops::sift_maint_rel_vacuum_end,
    #[cfg(feature = "host-pg")]
    sift_maint_step_active: crate::sys::maint::runtime_loops::sift_maint_step_active,
    #[cfg(feature = "host-pg")]
    sift_maint_step_begin: crate::sys::maint::runtime_loops::sift_maint_step_begin,
    #[cfg(feature = "host-pg")]
    sift_maint_step_bytes: crate::sys::maint::runtime_loops::sift_maint_step_bytes,
    #[cfg(feature = "host-pg")]
    sift_maint_step_can_write_est: crate::sys::maint::runtime_loops::sift_maint_step_can_write_est,
    #[cfg(feature = "host-pg")]
    sift_maint_step_end: crate::sys::maint::runtime_loops::sift_maint_step_end,
    #[cfg(feature = "host-pg")]
    sift_maint_step_spent: crate::sys::maint::runtime_loops::sift_maint_step_spent,
    #[cfg(feature = "host-pg")]
    sift_mem_budget_bytes: crate::sys::crt::memtrack::sift_mem_budget_bytes,
    #[cfg(feature = "host-pg")]
    sift_mem_delete_release: crate::sys::crt::memtrack::sift_mem_delete_release,
    #[cfg(feature = "host-pg")]
    sift_mem_end: |t| {
        // SAFETY: the caller upholds the contract of the target.
        unsafe { crate::sys::crt::memtrack::sift_mem_end(t.cast()) }
    },
    #[cfg(feature = "host-pg")]
    sift_mem_maint_kb: crate::sys::crt::memtrack::sift_mem_maint_kb,
    #[cfg(feature = "host-pg")]
    sift_mem_release_os: crate::sys::crt::memtrack::sift_mem_release_os,
    #[cfg(feature = "host-pg")]
    sift_mem_trim_if_free: crate::sys::crt::memtrack::sift_mem_trim_if_free,
    #[cfg(feature = "host-pg")]
    sift_mem_trim_os: crate::sys::crt::memtrack::sift_mem_trim_os,
    #[cfg(feature = "host-pg")]
    sift_mem_used: |t| {
        // SAFETY: the caller upholds the contract of the target.
        unsafe { crate::sys::crt::memtrack::sift_mem_used(t.cast()) }
    },
    #[cfg(feature = "host-pg")]
    sift_names_option_names_column:
        crate::sys::root::col::names_text::sift_names_option_names_column,
    #[cfg(feature = "host-pg")]
    sift_new_relation_format_major: crate::sys::crt::meta_peek::sift_new_relation_format_major,
    #[cfg(feature = "host-pg")]
    sift_pacer_note_lock_yield: crate::sys::maint::pacer::sift_pacer_note_lock_yield,
    #[cfg(feature = "host-pg")]
    sift_pacer_record_foreground: crate::sys::maint::pacer::sift_pacer_record_foreground,
    #[cfg(feature = "host-pg")]
    sift_part_append_counter: crate::sys::crt::host::runtime::sift_part_append_counter,
    #[cfg(feature = "host-pg")]
    sift_part_appends: crate::sys::crt::host::runtime::sift_part_appends,
    #[cfg(feature = "host-pg")]
    sift_part_cd_append_counter: crate::sys::crt::host::runtime::sift_part_cd_append_counter,
    #[cfg(feature = "host-pg")]
    sift_part_lock_acquire: crate::sys::crt::host::runtime::sift_part_lock_acquire,
    #[cfg(feature = "host-pg")]
    sift_part_lock_mode_held: crate::sys::crt::part_lock::sift_part_lock_mode_held,
    #[cfg(feature = "host-pg")]
    sift_part_lock_release: crate::sys::crt::part_lock::sift_part_lock_release,
    #[cfg(feature = "host-pg")]
    sift_r3_host_current_subxid: crate::sys::crt::host::runtime::sift_r3_host_current_subxid,
    #[cfg(feature = "host-pg")]
    sift_r3_host_guc_work_mem: crate::sys::crt::host::runtime_ext::sift_r3_host_guc_work_mem,
    #[cfg(feature = "host-pg")]
    sift_r3_host_has_own_xid: crate::sys::crt::host::runtime::sift_r3_host_has_own_xid,
    #[cfg(feature = "host-pg")]
    sift_r3_host_horizon_removable: crate::sys::crt::host::runtime::sift_r3_host_horizon_removable,
    #[cfg(feature = "host-pg")]
    sift_r3_host_in_parallel_mode: crate::sys::crt::host::runtime::sift_r3_host_in_parallel_mode,
    #[cfg(feature = "host-pg")]
    sift_r3_host_maint_is_autovacuum:
        crate::sys::crt::host::runtime_ext::sift_r3_host_maint_is_autovacuum,
    #[cfg(feature = "host-pg")]
    sift_r3_host_pstrdup_in_cur: crate::sys::crt::host::runtime_ext::sift_r3_host_pstrdup_in_cur,
    #[cfg(feature = "host-pg")]
    sift_r3_host_rel_lock_id: crate::sys::crt::host::runtime::sift_r3_host_rel_lock_id,
    #[cfg(feature = "host-pg")]
    sift_r3_host_snap_is_mvcc: crate::sys::crt::host::runtime::sift_r3_host_snap_is_mvcc,
    #[cfg(feature = "host-pg")]
    sift_rel_label: crate::sys::crt::entry_pg_ops_ext::sift_rel_label,
    #[cfg(feature = "host-pg")]
    sift_rs_dsm_find_build: crate::sys::csys::shm_dsmreg::sift_rs_dsm_find_build,
    #[cfg(feature = "host-pg")]
    sift_rs_dsm_try: crate::sys::csys::shm_dsmreg::sift_rs_dsm_try,
    #[cfg(feature = "host-pg")]
    sift_rs_r3_cache_create_context:
        crate::sys::crt::cachebudget_ops::sift_rs_r3_cache_create_context,
    #[cfg(feature = "host-pg")]
    sift_rs_r3_horizon_read_guard: crate::sys::crt::horizon::sift_rs_r3_horizon_read_guard,
    #[cfg(feature = "host-pg")]
    sift_rs_r3_mem_init: |t, name, parent_cx, create_child, cls, nparticipants, noperators, err| {
        // SAFETY: the caller upholds the contract of the target.
        unsafe {
            crate::sys::crt::memtrack::sift_rs_r3_mem_init(
                t.cast(),
                name,
                parent_cx,
                create_child,
                cls,
                nparticipants,
                noperators,
                err,
            )
        }
    },
};
