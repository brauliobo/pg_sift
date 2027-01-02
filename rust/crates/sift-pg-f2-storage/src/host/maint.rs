use super::*;
#[derive(Debug)]
pub struct MaintHost {
    pub sift_maint_worker_blocker: sift_pg_base::host_type!(rs_safe, (&CMaintDiag), Option<std::ffi::CString>),
    pub sift_f2_pace_active: sift_pg_base::host_type!(rs_safe, (), bool),
    pub sift_f2_pace_pages: sift_pg_base::host_type!(c_safe, (u64), ()),
    pub sift_f2_pace_pay: sift_pg_base::host_type!(c_safe, (), ()),
    pub sift_f2_maint_note_flushes: sift_pg_base::host_type!(
        c_unsafe,
        (*mut sift_abi::HostRel, *const sift_pg_table::types::CSiftPartitionEntry, c_int),
        ()
    ),
    pub sift_f2_pace_reset: sift_pg_base::host_type!(rs_safe, (), ()),
    pub sift_f2_step_budget: sift_pg_base::host_type!(c_safe, (), u64),
    pub sift_maint_standby_blocks_tail: sift_pg_base::host_type!(c_safe, (), bool),
    pub sift_maint_record_build: sift_pg_base::host_type!(c_safe, (u32), ()),
    pub sift_standby_safe_horizon: sift_pg_base::host_type!(c_safe, (Option<&sift_abi::HostRel>, bool), u64),
    pub sift_maint_worker_budget_bytes: sift_pg_base::host_type!(rs_safe, (c_int, c_int), usize),
    pub sift_pacer_defer: sift_pg_base::host_type!(rs_safe, (u32, u32), bool),
    pub sift_pacer_note_lock_yield: sift_pg_base::host_type!(rs_safe, (u32), ()),
    pub sift_pacer_note_rel_write: sift_pg_base::host_type!(c_safe, (u32, u64), ()),
    pub sift_pacer_should_yield: sift_pg_base::host_type!(c_safe, (u32, u32, i64), bool),
    pub sift_maint_active_workers: sift_pg_base::host_type!(c_safe, (), c_int),
    pub sift_maint_diag: sift_pg_base::host_type!(c_safe, (), CMaintDiag),
    pub sift_maint_enqueue_here: sift_pg_base::host_type!(c_safe, (Option<&CMaintReq>), u32),
    pub sift_maint_here_available: sift_pg_base::host_type!(c_safe, (), bool),
    pub sift_maint_last_run: sift_pg_base::host_type!(rs_safe, (u32, u32), i64),
    pub sift_maint_note_tail_deferred: sift_pg_base::host_type!(c_safe, (u32), ()),
    pub sift_maint_objects: sift_pg_base::host_type!(rs_safe, (u64), ()),
    pub sift_maint_page_write_cost: sift_pg_base::host_type!(rs_safe, (Option<&sift_abi::HostRel>, u64), u64),
    pub sift_maint_set_cursor: sift_pg_base::host_type!(rs_safe, (&CMaintClaim, &CMaintCursor), ()),
    pub sift_maint_skip: sift_pg_base::host_type!(rs_safe, (u32), ()),
    pub sift_maint_skip_until: sift_pg_base::host_type!(rs_safe, (u32, u64), ()),
    pub sift_maint_stage: sift_pg_base::host_type!(c_safe, (u32, u64, u64), ()),
    pub sift_maint_step_active: sift_pg_base::host_type!(c_safe, (), bool),
    pub sift_maint_step_begin: sift_pg_base::host_type!(c_safe, (), bool),
    pub sift_maint_step_bytes: sift_pg_base::host_type!(c_safe, (), u64),
    pub sift_maint_step_can_write_est: sift_pg_base::host_type!(c_safe, (u64, u64, bool), bool),
    pub sift_maint_step_end: sift_pg_base::host_type!(c_safe, (), ()),
    pub sift_maint_step_note_cut: sift_pg_base::host_type!(rs_safe, (), ()),
    pub sift_maint_step_spent: sift_pg_base::host_type!(c_safe, (u64), bool),
    pub sift_maint_written: sift_pg_base::host_type!(c_safe, (u64), ()),
    pub sift_maint_clean_get:
        sift_pg_base::host_type!(rs_safe, (u32, u32, u32), Option<sift_maint::sched_abi_types::CMaintCleanStamp>),
    pub sift_maint_clean_set: sift_pg_base::host_type!(rs_safe, (&sift_maint::sched_abi_types::CMaintCleanStamp), ()),
    pub sift_maint_step_lock: sift_pg_base::host_type!(rs_safe, (u32, u64), c_int),
    pub sift_maint_rel_vacuum_begin: sift_pg_base::host_type!(c_unsafe, (u32, bool), bool),
    pub sift_maint_rel_vacuum_compacted: sift_pg_base::host_type!(rs_safe, (u32, &[u64]), ()),
    pub sift_maint_rel_vacuum_end: sift_pg_base::host_type!(c_unsafe, (u32, bool, bool), ()),
    pub sift_vacuum_owes: sift_pg_base::host_type!(
        c_unsafe,
        (
            *mut sift_pg_sys::pg::IndexVacuumInfo,
            unsafe extern "C" fn(*mut sift_abi::HostRel, *const c_void, c_int),
            *const c_void
        ),
        bool
    ),
    pub sift_vacuum_rewrite_budget: sift_pg_base::host_type!(c_safe, (bool), u64),
    pub sift_vacuum_say_deferred: sift_pg_base::host_type!(c_safe, (c_int, u64), ()),
    pub sift_vacuum_snapshot_blocked: sift_pg_base::host_type!(rs_safe, (), bool),
    pub sift_quarantine_skips: sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::HostRel, u32), bool),
    pub sift_maint_workers_disabled: sift_pg_base::host_type!(c_safe, (), bool),
    pub sift_maint_clear_job_err: sift_pg_base::host_type!(c_safe, (u32, u32), ()),
    pub sift_maint_ring_open: sift_pg_base::host_type!(c_safe, (), ()),
    pub sift_f2_pace_begin: sift_pg_base::host_type!(c_safe, (), ()),
    pub sift_vm_dirty_capture: sift_pg_base::host_type!(
        c_safe,
        (Option<&mut sift_abi::handles::SiftVmDirtySet>, Option<&sift_abi::HostRel>, u8, u32),
        u32
    ),
    pub sift_vm_dirty_build: sift_pg_base::host_type!(
        c_safe,
        (Option<&mut sift_abi::handles::SiftVmDirtySet>, Option<&sift_abi::HostRel>),
        ()
    ),
    pub sift_f2_vacuum_run: sift_pg_base::host_type!(
        c_safe,
        (Option<&mut sift_pg_sys::pg::IndexVacuumInfo>, Option<&mut sift_pg_sys::pg::IndexBulkDeleteResult>, c_int),
        *mut sift_pg_sys::pg::IndexBulkDeleteResult
    ),
    #[cfg(feature = "testing")]
    pub sift_f2_build_set_stats:
        sift_pg_base::host_type!(rs_safe, (Option<&sift_abi::handles::SiftF2StageStats>, i32, i32, i32), ()),
    #[cfg(feature = "testing")]
    pub sift_f2_build_stats_monotonic: sift_pg_base::host_type!(rs_safe, (), ()),
    #[cfg(feature = "testing")]
    pub sift_f2_build_stats_reset: sift_pg_base::host_type!(rs_safe, (), ()),
    #[cfg(feature = "testing")]
    pub sift_f2_build_unique_stats_error:
        sift_pg_base::host_type!(rs_safe, (Option<&sift_abi::handles::SiftF2StageStats>), ()),
}
