use super::*;
use core::ffi::c_void;
use sift_f2_tier::fc_shm::{QUOTA_SLOTS, QuotaSlot};
pub type TierQuota = sift_pg_base::pg::shmem::SpinLock<[QuotaSlot; QUOTA_SLOTS]>;
const _: () = assert!(size_of::<TierQuota>() == 8 + 24 * QUOTA_SLOTS);
#[derive(Debug)]
pub struct CrtHost {
    pub sift_cache_cx_bytes: sift_pg_base::host_type!(rs_unsafe, (*mut sift_abi::HostMemCtx), usize),
    pub sift_cache_limit_bytes: sift_pg_base::host_type!(c_safe, (), usize),
    pub sift_cache_register: sift_pg_base::host_type!(c_unsafe, (*const CCacheKind), ()),
    pub sift_cache_scan_bytes: sift_pg_base::host_type!(c_safe, (), usize),
    pub sift_cache_tick: sift_pg_base::host_type!(c_safe, (), u64),
    pub sift_cache_used_in_xact: sift_pg_base::host_type!(c_safe, (u64), bool),
    pub sift_rs_r3_cache_commit: sift_pg_base::host_type!(rs_unsafe, (*mut bool, *mut SiftErrBuf), SiftStatus),
    pub sift_rs_r3_cache_discard_all: sift_pg_base::host_type!(rs_unsafe, (*mut SiftErrBuf), SiftStatus),
    pub sift_cache_delete_context: sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::HostMemCtx), ()),
    pub sift_rs_r3_cache_adopt_in: sift_pg_base::host_type!(
        rs_unsafe,
        (*mut sift_abi::HostMemCtx, *mut sift_abi::HostMemCtx, *mut SiftErrBuf),
        SiftStatus
    ),
    pub sift_rs_r3_cache_create_context: sift_pg_base::host_type!(
        rs_unsafe,
        (*const c_char, *mut *mut sift_abi::HostMemCtx, *mut SiftErrBuf),
        SiftStatus
    ),
    pub sift_rs_r3_cache_resync_context:
        sift_pg_base::host_type!(rs_unsafe, (*mut sift_abi::HostMemCtx, *mut SiftErrBuf), SiftStatus),
    pub sift_subxact_callback: sift_pg_base::host_type!(c_safe, (CSubXactCb, *mut c_void), ()),
    pub sift_xact_callback: sift_pg_base::host_type!(c_safe, (CXactCb, *mut c_void), i32),
    pub sift_xact_touch: sift_pg_base::host_type!(c_safe, (), ()),
    pub sift_progress_build:
        sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::HostRel, *mut sift_abi::HostRel, *const c_char), ()),
    pub sift_progress_build_end: sift_pg_base::host_type!(c_safe, (), ()),
    pub sift_par_divisor: sift_pg_base::host_type!(c_safe, (i32), f64),
    pub sift_errctx_pop: sift_pg_base::host_type!(c_unsafe, (*mut sift_pg_base::abi::engine::CErrCtx), ()),
    pub sift_errctx_push: sift_pg_base::host_type!(c_unsafe, (*mut sift_pg_base::abi::engine::CErrCtx, u32), ()),
    pub sift_extension_release: sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::HostRel), ()),
    pub sift_horizon_read_unguard: sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::HostRel, bool), ()),
    pub sift_horizon_vacuum_read_end: sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::HostRel), ()),
    pub sift_horizon_vacuum_reading: sift_pg_base::host_type!(rs_unsafe, (*mut sift_abi::HostRel), Result<bool, sift_host::SiftError>),
    pub sift_horizon_vacuum_reading_other:
        sift_pg_base::host_type!(rs_unsafe, (*mut sift_abi::HostRel), Result<Option<u64>, sift_host::SiftError>),
    pub sift_rs_r3_horizon_vac_acquire:
        sift_pg_base::host_type!(rs_unsafe, (*mut sift_abi::HostRel, bool, *mut SiftErrBuf), SiftStatus),
    pub sift_standby_feedback_horizon:
        sift_pg_base::host_type!(rs_safe, (), sift_pg_core::sys::common::CFullTransactionId),
    pub sift_standby_replay_floor: sift_pg_base::host_type!(c_safe, (), u64),
    pub sift_cache_adopt: sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::HostMemCtx), ()),
    pub sift_cache_adopt_in:
        sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::HostMemCtx, *mut sift_abi::HostMemCtx), ()),
    pub sift_cache_commit: sift_pg_base::host_type!(c_unsafe, (), bool),
    pub sift_cache_create_context: sift_pg_base::host_type!(c_unsafe, (*const c_char), *mut sift_abi::HostMemCtx),
    pub sift_cache_create_context_in:
        sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::HostMemCtx, *const c_char), *mut sift_abi::HostMemCtx),
    pub sift_cache_resync_context: sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::HostMemCtx), ()),
    pub sift_cache_retire_context: sift_pg_base::host_type!(rs_unsafe, (*mut sift_abi::HostMemCtx), ()),
    pub sift_cache_room: sift_pg_base::host_type!(c_unsafe, (usize), bool),
    pub sift_meta_is_f2: sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::HostRel), bool),
    pub sift_meta_resolve_minor: sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::HostRel), u16),
    pub sift_wait: sift_pg_base::host_type!(c_unsafe, (u32, i64), ()),
    pub sift_wal_snapshot_conflict: sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::HostRel, u32, u64), bool),
    pub sift_horizon:
        sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::HostRel), sift_pg_core::sys::common::CFullTransactionId),
    pub sift_horizon_vacuum_read_begin: sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::HostRel), ()),
    pub sift_mc_init: sift_pg_base::host_type!(rs_unsafe, (*mut u8, c_int), ()),
    pub sift_part_append_counter: sift_pg_base::host_type!(
        c_unsafe,
        (*const sift_abi::ffi::CRelFileLocator, u32),
        *mut core::sync::atomic::AtomicU64
    ),
    pub sift_part_appends: sift_pg_base::host_type!(c_unsafe, (*const sift_abi::ffi::CRelFileLocator, u32), u64),
    pub sift_part_cd_append_counter: sift_pg_base::host_type!(
        c_unsafe,
        (*const sift_abi::ffi::CRelFileLocator, u32),
        *mut core::sync::atomic::AtomicU64
    ),
    pub sift_part_cd_appends: sift_pg_base::host_type!(rs_unsafe, (*const sift_abi::ffi::CRelFileLocator, u32), u64),
    pub sift_shm_register_before_exit:
        sift_pg_base::host_type!(c_unsafe, (unsafe extern "C" fn(i32, usize), usize), ()),
    pub sift_index_ident: sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::HostRel), *const c_char),
    pub sift_mem_allocset_create:
        sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::HostMemCtx, *const c_char), *mut sift_abi::HostMemCtx),
    pub sift_mem_allocset_exact_create:
        sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::HostMemCtx, *const c_char), *mut sift_abi::HostMemCtx),
    pub sift_r3_host_maint_ring: sift_pg_base::host_type!(rs_unsafe, (), *mut c_void),
    pub sift_shm_is_exiting: sift_pg_base::host_type!(c_safe, (), bool),
    pub sift_comb_queue_init: sift_pg_base::host_type!(rs_unsafe, (*mut u8, c_int), ()),
    pub sift_tier_index: sift_pg_base::host_type!(
        rs_safe,
        (),
        Result<Option<&'static crate::storage::tier::index::TierIndex>, sift_host::SiftError>
    ),
    pub sift_shm_dhash_attach: sift_pg_base::host_type!(
        c_unsafe,
        (*mut sift_abi::handles::SiftShmDHashLocal, *mut sift_abi::handles::SiftShmDHashCtrl, bool, *const c_char),
        bool
    ),
    pub sift_shm_dhash_ctrl_init:
        sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::handles::SiftShmDHashCtrl, c_int, u32, u32), ()),
    pub sift_struct_epoch_advance: sift_pg_base::host_type!(rs_unsafe, (u64), u64),
    pub sift_struct_epoch_attach: sift_pg_base::host_type!(rs_safe, (), Result<bool, sift_host::SiftError>),
    pub sift_struct_epoch_enter: sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::HostRel), bool),
    pub sift_struct_epoch_floor: sift_pg_base::host_type!(rs_unsafe, (*mut sift_abi::HostRel), u64),
    pub sift_struct_epoch_leave: sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::HostRel), ()),
    pub sift_tier_quota: sift_pg_base::host_type!(rs_safe, (), *mut TierQuota),
    pub sift_try_index_open_nowait: sift_pg_base::host_type!(c_unsafe, (u32, c_int, *mut bool), *mut sift_abi::HostRel),
    pub sift_par_end: sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::HostParallelLeader), ()),
    pub sift_par_enter: sift_pg_base::host_type!(c_unsafe, (bool), *mut sift_abi::HostParallelLeader),
    pub sift_par_launch: sift_pg_base::host_type!(
        c_unsafe,
        (
            *mut sift_abi::HostParallelLeader,
            *const c_char,
            *mut sift_abi::HostRel,
            c_int,
            *mut sift_pg_base::abi::engine::CParMember
        ),
        bool
    ),
    pub sift_par_launch_workers: sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::HostParallelLeader), c_int),
    pub sift_par_setup: sift_pg_base::host_type!(
        c_unsafe,
        (*mut sift_abi::HostParallelLeader, *const c_char, c_int, usize, usize, *mut sift_abi::HostSnap),
        bool
    ),
    pub sift_par_stop: sift_pg_base::host_type!(rs_unsafe, (*mut sift_abi::HostParallelLeader), ()),
    pub sift_par_terminate: sift_pg_base::host_type!(rs_unsafe, (*mut sift_abi::HostParallelLeader), ()),
    pub sift_par_wait: sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::HostParallelLeader), ()),
    pub sift_par_worker_begin:
        sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::handles::SiftParWorker, *mut c_void), ()),
    pub sift_par_worker_end: sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::handles::SiftParWorker), ()),
    pub sift_tranche_shared: sift_pg_base::host_type!(c_unsafe, (*const c_char), c_int),
    pub sift_maint_set_slice_kb: sift_pg_base::host_type!(rs_safe, (i32), i32),
    pub sift_mem_budget_bytes: sift_pg_base::host_type!(c_safe, (i32, i32, i32), usize),
    pub sift_mem_delete_release: sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::HostMemCtx), ()),
    pub sift_mem_reset_release: sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::HostMemCtx), ()),
    pub sift_mem_end: sift_pg_base::host_type!(c_unsafe, (*mut sift_pg_base::abi::engine::CMemTracker), ()),
    pub maintenance_tracker: sift_pg_base::host_type!(
        rs_unsafe,
        (&'static core::ffi::CStr, &sift_abi::HostMemCtx, usize),
        sift_pg_base::abi::engine::CMemTracker
    ),
    pub sift_mem_maint_kb: sift_pg_base::host_type!(c_safe, (), i32),
    pub sift_mem_pressure: sift_pg_base::host_type!(c_unsafe, (*mut sift_pg_base::abi::engine::CMemTracker, bool), i32),
    pub sift_mem_release_os: sift_pg_base::host_type!(c_safe, (usize), ()),
    pub sift_mem_trim_if_free: sift_pg_base::host_type!(c_safe, (usize), ()),
    pub sift_mem_trim_os: sift_pg_base::host_type!(c_safe, (), ()),
    pub sift_mem_used: sift_pg_base::host_type!(c_unsafe, (*mut sift_pg_base::abi::engine::CMemTracker), usize),
    pub sift_rs_r3_mem_init: sift_pg_base::host_type!(
        rs_unsafe,
        (
            *mut sift_pg_base::abi::engine::CMemTracker,
            *const c_char,
            *mut sift_abi::HostMemCtx,
            bool,
            i32,
            i32,
            i32,
            *mut SiftErrBuf
        ),
        SiftStatus
    ),
    pub sift_meta_memo_inval: sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::HostRel), ()),
    pub sift_rs_r3_meta_resolve_minor:
        sift_pg_base::host_type!(rs_unsafe, (*mut sift_abi::HostRel, *mut u16, *mut SiftErrBuf), SiftStatus),
    pub sift_par_barrier_finish: sift_pg_base::host_type!(c_unsafe, (*mut sift_pg_base::abi::engine::CParMember), ()),
    pub sift_par_barrier_init: sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::handles::SiftParBarrier), ()),
    pub sift_par_barrier_await:
        sift_pg_base::host_type!(c_unsafe, (*mut sift_pg_base::abi::engine::CParMember, c_int, u32), ()),
    pub sift_par_barrier_lead:
        sift_pg_base::host_type!(c_unsafe, (*mut sift_pg_base::abi::engine::CParMember, u32), ()),
    pub sift_par_barrier_arrive:
        sift_pg_base::host_type!(c_unsafe, (*mut sift_pg_base::abi::engine::CParMember, u32), bool),
    pub sift_par_barrier_join: sift_pg_base::host_type!(
        c_unsafe,
        (
            *mut sift_pg_base::abi::engine::CParMember,
            *mut sift_abi::handles::SiftParBarrier,
            *mut sift_pg_sys::pg::ParallelContext
        ),
        ()
    ),
    pub sift_par_barrier_leave: sift_pg_base::host_type!(c_unsafe, (*mut sift_pg_base::abi::engine::CParMember), ()),
    pub sift_part_shard_stripe:
        sift_pg_base::host_type!(c_unsafe, (*const sift_abi::ffi::CRelFileLocator, u64, u32), u32),
    pub sift_part_stripes: sift_pg_base::host_type!(c_safe, (), *mut c_void),
    pub sift_progress_begin: sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::HostRel, i32), bool),
    pub sift_progress_build_count: sift_pg_base::host_type!(c_safe, (u64, u64), ()),
    pub sift_progress_build_mem: sift_pg_base::host_type!(c_safe, (u64, u64, u64), ()),
    pub sift_progress_build_phase: sift_pg_base::host_type!(c_unsafe, (*const c_char, u64), ()),
    pub sift_progress_build_rows: sift_pg_base::host_type!(c_safe, (u32), ()),
    pub sift_progress_build_unit: sift_pg_base::host_type!(c_safe, (), ()),
    pub sift_progress_end: sift_pg_base::host_type!(c_safe, (bool), ()),
    pub sift_progress_page: sift_pg_base::host_type!(c_safe, (), ()),
    pub sift_progress_phase: sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::HostRel, *const c_char), ()),
    pub sift_progress_phase_total:
        sift_pg_base::host_type!(rs_unsafe, (*mut sift_abi::HostRel, *const c_char, u64), ()),
    pub sift_progress_requests: sift_pg_base::host_type!(c_safe, (u64), ()),
    pub sift_progress_spill: sift_pg_base::host_type!(rs_safe, (bool), ()),
    pub sift_progress_step: sift_pg_base::host_type!(rs_safe, (i64, u64), ()),
    #[cfg(feature = "testing")]
    pub sift_maint_enq_name: sift_pg_base::host_type!(rs_safe, (u32), *const c_char),
    pub sift_worker_paced: sift_pg_base::host_type!(c_safe, (), bool),
    pub sift_worker_should_yield: sift_pg_base::host_type!(rs_safe, (u32), bool),
    pub sift_xid_cache_init: sift_pg_base::host_type!(c_unsafe, (*mut CXidCache, *mut sift_abi::HostSnap), ()),
    pub sift_xid_cache_status: sift_pg_base::host_type!(c_unsafe, (*mut CXidCache, u32), i32),
    pub sift_xid_horizon_init:
        sift_pg_base::host_type!(c_unsafe, (*mut CXidHorizonCache, sift_pg_core::sys::common::CFullTransactionId), ()),
    pub sift_quarantine_skips: sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::HostRel, u32), bool),
    pub sift_fsm_struct_reuse_log: sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::HostRel, *const c_void, u32), ()),
    #[cfg(feature = "testing")]
    pub sift_shm_manifest_test_postwal_fault: sift_pg_base::host_type!(c_unsafe, (), ()),
    pub sift_extend_zeroed_to: sift_pg_base::host_type!(c_safe, (Option<&sift_abi::HostRel>, u32), c_int),
    pub sift_log_pages:
        sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::HostRel, *mut c_int, *mut *mut c_char, c_int), ()),
    #[cfg(feature = "testing")]
    pub sift_test_check_disk_full: sift_pg_base::host_type!(c_unsafe, (u32), ()),
    pub sift_extension_prepare: sift_pg_base::host_type!(c_safe, (Option<&sift_abi::HostRel>), ()),
    pub sift_check_maintain: sift_pg_base::host_type!(c_unsafe, (u32), ()),
    pub sift_inspect_maintain_table_acl: sift_pg_base::host_type!(c_safe, (Option<&sift_abi::HostRel>), ()),
    pub sift_mem_init: sift_pg_base::host_type!(
        c_unsafe,
        (
            *mut sift_pg_base::abi::engine::CMemTracker,
            *const c_char,
            *mut sift_abi::HostMemCtx,
            bool,
            c_int,
            c_int,
            c_int
        ),
        ()
    ),
    pub sift_mem_alloc: sift_pg_base::host_type!(
        c_unsafe,
        (*mut sift_pg_base::abi::engine::CMemTracker, *mut sift_abi::HostMemCtx, usize),
        *mut c_void
    ),
    pub sift_mem_would_exceed:
        sift_pg_base::host_type!(c_unsafe, (*mut sift_pg_base::abi::engine::CMemTracker, usize), bool),
    pub sift_default_btree_opfamily: sift_pg_base::host_type!(c_unsafe, (u32), u32),
    #[cfg(feature = "testing")]
    pub sift_resolve_resource_id: sift_pg_base::host_type!(rs_safe, (&[u8], &[u8]), Option<usize>),
    #[cfg(feature = "testing")]
    pub sift_inc_resource_visit: sift_pg_base::host_type!(rs_safe, (usize), ()),
    pub sift_xid_horizon_status: sift_pg_base::host_type!(c_unsafe, (*mut CXidHorizonCache, u32), i32),
    pub sift_inspect_expect: sift_pg_base::host_type!(c_unsafe, (u32, *const c_char, *const c_char), ()),
    pub sift_try_open_index: sift_pg_base::host_type!(c_safe, (u32, c_int), *mut sift_abi::HostRel),
    pub sift_check_inspect: sift_pg_base::host_type!(c_safe, (u32), ()),
    pub sift_inspect_require_ready: sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::HostRel), ()),
    pub sift_new_relation_format_minor: sift_pg_base::host_type!(c_safe, (), u16),
    pub sift_open_target: sift_pg_base::host_type!(c_safe, (u32, c_int, u32), *mut c_void),
    pub sift_try_open_listed: sift_pg_base::host_type!(c_safe, (u32, c_int, Option<&mut bool>), *mut c_void),
    pub sift_require_writable: sift_pg_base::host_type!(c_unsafe, (*const c_char), ()),
    pub sift_meta_resolve_major: sift_pg_base::host_type!(c_safe, (Option<&sift_abi::HostRel>), u16),
    #[cfg(feature = "testing")]
    pub sift_crash_point: sift_pg_base::host_type!(c_safe, (i32), ()),
    #[cfg(feature = "testing")]
    pub sift_rel_must_exist: sift_pg_base::host_type!(rs_safe, (u32), Result<u32, sift_host::SiftError>),
}
