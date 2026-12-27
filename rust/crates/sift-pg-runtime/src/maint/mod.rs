pub mod core;
mod maintenance_reads;
pub(crate) mod pg;
use crate::maint::pg::Request;
pub(crate) use sift_pg_f2_scope::preagg::pdl::derived_bind::sift_am_oid_is_derived;
pub mod core_ops_req;
pub mod inspect_sql;
pub mod pace_crash;
pub mod pacer;
pub mod runtime;
pub mod runtime_loops;
pub mod sched;
pub mod step_drain;
pub mod step_drain_ops;
pub mod vacuum;
pub(crate) use crate::abi::consts::{
    ACCESS_SHARE_LOCK, B_BACKEND, SHARE_UPDATE_EXCLUSIVE_LOCK, SIFT_BGW_BUILD_OFFSET,
    SIFT_DSM_CODE_ID_BYTES, SIFT_MAINT_MAX_WORKERS, SIFT_MAINT_MODE_DYNAMIC,
    SIFT_MAINT_MODE_LAUNCHER, SIFT_MAINT_REL_HOLDS, SIFT_MEM_MIN_MAINT_BYTES,
    SIFT_SKIP_CAP_REACHED, SIFT_SKIP_ERROR, SIFT_SKIP_LOCK_BUSY, SIFT_SKIP_NONE,
    SIFT_SKIP_PACER_OLTP, SIFT_SKIP_PAUSED, SIFT_SKIP_PREPARED_XACT, SIFT_SKIP_QUARANTINED,
    SIFT_SKIP_STANDBY_LAG, SIFT_SKIP_STANDBY_STREAM, SIFT_WK_TBL_SETTLE,
};
use ::core::ffi::{c_char, c_int, c_void};
use ::core::ptr;
use sift_host::SiftError;
pub(crate) use sift_pg_col::host::types::{EXCLUSIVE_LOCK, ROW_EXCLUSIVE_LOCK, SIFT_FORMAT_MAJOR};
pub(crate) use sift_pg_table::types::RELPERSISTENCE_TEMP;
pub(crate) const B_BG_WORKER: i64 = 5;
pub(crate) const PGC_S_DATABASE: u64 = 6;
pub(crate) const PGC_S_USER: u64 = 7;
pub(crate) const SIFT_MAINT_SLOTS: usize = 65_536;
pub(crate) const SIFT_MAINT_IDLE_NAPS: i32 = 2;
pub(crate) const SIFT_MAINT_YIELD_CHECK_US: i64 = 100_000;
pub(crate) const SIFT_STANDBY_DEFER_LAG: u64 = 64 * 1024 * 1024;
pub(crate) const SIFT_F2_PACE_UNIT_PAGES: u64 = 16;
pub(crate) const SIFT_PACE_FULL: u32 = 0;
pub(crate) const SIFT_PACE_MODERATE: u32 = 1;
pub(crate) const SIFT_PACE_THROTTLED: u32 = 2;
pub(crate) const SIFT_PACE_DEFERRED: u32 = 3;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::SIFT_JOB_VACUUM;
pub(crate) use sift_pg_base::abi::engine::SIFT_WK_BM25_READ_PROMOTE;
pub(crate) const SIFT_WK_COL_READ_PROMOTE: u32 = 3;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::SIFT_DTRIG_NONE;
pub(crate) const SIFT_MAINT_REAPED: i32 = 6;
/// Mirror of `SiftMaintOptions` (`src/core/sift.h`, size 16).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMaintOptions {
    pub vl_len_: i32,
    pub enabled: bool,
    pub _pad: [u8; 3],
    pub delay: c_int,
    pub wal_rate: c_int,
}
/// Mirror of `SiftBackendActivity` (`src/core/runtime.h`, size 24).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CBackendActivity {
    pub btype: c_int,
    pub running: bool,
    pub db: u32,
    pub pid: c_int,
    pub activity_at: i64,
}
unsafe extern "C" {
    pub(crate) fn sift_maint_shmem_ptrs(m: *mut sift_abi::HostMaintTable, ptrs: *mut *mut c_void);
    pub(crate) fn sift_maint_shmem_size() -> usize;
    pub(crate) fn sift_maint_shmem_init(
        m: *mut sift_abi::HostMaintTable,
        tranche_id: c_int,
        max_workers: u32,
        naptime_ms: u32,
    );
}
pub(crate) use crate::crt::host::cache_prog::{sift_cache_discard_all, sift_cache_total_bytes};
pub(crate) use crate::crt::host::runtime::sift_part_lock_held;
pub(crate) use crate::crt::host::sql_inspect::sift_may_read_stats;
pub(crate) use crate::crt::host::worker_par::sift_maint_context;
pub(crate) use crate::crt::vis_dsm::sift_dsm_code_id;
pub use sift_pg_agg_plan::plan::quarantine::pg::sift_damage_caught;
pub(crate) use sift_pg_f2_storage::manifest::core_f2::{
    sift_vm_rmgr_active, sift_xid_unassignable,
};
#[inline]
pub(crate) unsafe fn sift_dir_clear_order(snap: *const c_void, order: *mut c_int) -> c_int {
    unsafe { crate::f1::lane::live::sift_dir_clear_order(snap.cast(), order) }
}
#[inline]
pub(crate) unsafe fn sift_dir_free(snap: *mut c_void) {
    unsafe { crate::f1::store::store_abi2::sift_dir_free(snap.cast()) }
}
pub(crate) type ShmemPtrs = [*mut c_void; 95];
#[inline]
pub(crate) fn fetch_shmem_ptrs(m: *mut sift_abi::HostMaintTable) -> ShmemPtrs {
    let mut ptrs = [ptr::null_mut(); 95];
    unsafe { sift_maint_shmem_ptrs(m, ptrs.as_mut_ptr()) };
    ptrs
}
#[inline]
pub(crate) fn pg_call(f: impl FnOnce() -> Result<(), SiftError>) {
    let body = |eb| {
        let _f = || f();
        unsafe { sift_pg_base::guard::run_ffi(eb, _f) }
    };
    unsafe { sift_pg_f2_storage::storage::common::pg_rs_call(ptr::null_mut(), body) };
}
pub(crate) fn leaf_q(op: u32, p0: *const c_void, p1: *const c_void, i0: i64) -> u64 {
    unsafe { crate::maint::maintenance_reads::invoke(op, p0, p1, i0) }
}
#[inline]
pub(crate) fn now_ts() -> i64 {
    leaf_q(1, ptr::null(), ptr::null(), 0) as i64
}
#[inline]
pub(crate) fn my_db_id() -> u32 {
    leaf_q(1, ptr::null(), ptr::null(), 1) as u32
}
#[inline]
pub(crate) fn my_proc_pid() -> i32 {
    leaf_q(1, ptr::null(), ptr::null(), 2) as i64 as i32
}
#[inline]
pub(crate) fn my_proc_num() -> i32 {
    leaf_q(1, ptr::null(), ptr::null(), 3) as i64 as i32
}
#[inline]
pub(crate) fn recovery_in_progress() -> bool {
    leaf_q(1, ptr::null(), ptr::null(), 5) != 0
}
#[inline]
pub(crate) fn wal_bytes_now() -> u64 {
    leaf_q(1, ptr::null(), ptr::null(), 15)
}
#[inline]
pub(crate) fn server_host_ptr() -> *const crate::shm::maint::types::CMaintHost {
    leaf_q(2, ptr::null(), ptr::null(), 8) as usize as *const crate::shm::maint::types::CMaintHost
}
#[inline]
pub(crate) fn rel_id(rel: *const c_void) -> u32 {
    leaf_q(2, rel, ptr::null(), 14) as u32
}
#[inline]
pub(crate) fn maint_opts(rel: *const c_void) -> *const CMaintOptions {
    leaf_q(4, rel, ptr::null(), 6) as usize as *const CMaintOptions
}
pub(crate) fn err_wrong_index(rel: *const c_void, suffix: &str) -> SiftError {
    let rn = leaf_q(2, rel, ptr::null(), 17) as usize as *const c_char;
    let rns = unsafe { ::core::ffi::CStr::from_ptr(rn) }.to_string_lossy();
    sift_pg_agg_plan::plan::bridge::support::err_sqlstate(
        b"42809",
        format!("\"{rns}\" {suffix}"),
        "",
        "",
    )
}
pub(crate) fn init_bgw_signals_and_table(sig_die: i64) -> *mut sift_abi::HostMaintTable {
    pg_call(|| {
        let mut a = crate::maint::pg::Pqsignal { number1: sig_die };
        a.execute()
    });
    step_drain_ops::sift_maint_check_worker_build();
    let m = runtime::sift_maint_table();
    if m.is_null() {
        let _ = leaf_q(3, ptr::null(), ptr::null(), 6);
    }
    m
}
pub(crate) fn visit_bgw_types(mut f: impl FnMut(&CBackendActivity, &[u8])) {
    if leaf_q(1, ptr::null(), ptr::null(), 19) == 0 {
        return;
    }
    let max_be = leaf_q(1, ptr::null(), ptr::null(), 21) as i64 as c_int;
    for i in 0..max_be {
        let mut act = CBackendActivity::default();
        if leaf_q(3, i as usize as *const c_void, (&raw mut act).cast(), 9) == 0
            || act.btype != B_BG_WORKER as c_int
        {
            continue;
        }
        let tp =
            leaf_q(2, act.pid as usize as *const c_void, ptr::null(), 20) as usize as *const c_char;
        if !tp.is_null() {
            f(&act, unsafe { ::core::ffi::CStr::from_ptr(tp) }.to_bytes());
        }
    }
}
#[unsafe(no_mangle)]
pub static sift_vtbl_runtime_maint: sift_pg_base::FnTable<63> = sift_pg_base::FnTable([
    core::sift_maint_lock as *const ::core::ffi::c_void,
    core::sift_maint_options_written as *const ::core::ffi::c_void,
    core::sift_maint_unlock as *const ::core::ffi::c_void,
    core_ops_req::sift_maint_f1_has_sealed as *const ::core::ffi::c_void,
    core_ops_req::sift_maint_kind_backoff_ms as *const ::core::ffi::c_void,
    core_ops_req::sift_maint_replace as *const ::core::ffi::c_void,
    core_ops_req::sift_maint_request_worker as *const ::core::ffi::c_void,
    core_ops_req::sift_maint_schedule_f1_retry as *const ::core::ffi::c_void,
    core_ops_req::sift_maint_worker_connect as *const ::core::ffi::c_void,
    core_ops_req::sift_mops_open_maintain as *const ::core::ffi::c_void,
    core_ops_req::sift_try_open_index as *const ::core::ffi::c_void,
    core_ops_req::sift_try_open_index_under as *const ::core::ffi::c_void,
    pace_crash::sift_f2_pace_begin as *const ::core::ffi::c_void,
    pace_crash::sift_f2_pace_fg_enter as *const ::core::ffi::c_void,
    pace_crash::sift_f2_step_budget as *const ::core::ffi::c_void,
    pace_crash::sift_maint_standby_blocks_tail as *const ::core::ffi::c_void,
    pace_crash::sift_standby_safe_horizon as *const ::core::ffi::c_void,
    pace_crash::sift_standby_sender_active as *const ::core::ffi::c_void,
    pacer::sift_maint_ring_open as *const ::core::ffi::c_void,
    pacer::sift_maint_worker_options as *const ::core::ffi::c_void,
    pacer::sift_pacer_cold_ready as *const ::core::ffi::c_void,
    pacer::sift_pacer_note_rel_write as *const ::core::ffi::c_void,
    pacer::sift_pacer_record_foreground as *const ::core::ffi::c_void,
    pacer::sift_pacer_should_yield as *const ::core::ffi::c_void,
    pacer::sift_pacer_snapshot as *const ::core::ffi::c_void,
    pacer::sift_pacer_wal_rate_kbps as *const ::core::ffi::c_void,
    runtime::sift_maint_active_workers as *const ::core::ffi::c_void,
    runtime::sift_maint_diag as *const ::core::ffi::c_void,
    runtime::sift_maint_here_available as *const ::core::ffi::c_void,
    runtime::sift_maint_record_build as *const ::core::ffi::c_void,
    runtime::sift_maint_table as *const ::core::ffi::c_void,
    runtime::sift_maint_wake_here as *const ::core::ffi::c_void,
    runtime_loops::sift_maint_stage as *const ::core::ffi::c_void,
    runtime_loops::sift_maint_step_active as *const ::core::ffi::c_void,
    runtime_loops::sift_maint_step_begin as *const ::core::ffi::c_void,
    runtime_loops::sift_maint_step_bytes as *const ::core::ffi::c_void,
    runtime_loops::sift_maint_step_can_write_est as *const ::core::ffi::c_void,
    runtime_loops::sift_maint_step_can_write_since as *const ::core::ffi::c_void,
    runtime_loops::sift_maint_step_end as *const ::core::ffi::c_void,
    runtime_loops::sift_maint_step_spent as *const ::core::ffi::c_void,
    sched::sift_maint_begin as *const ::core::ffi::c_void,
    sched::sift_maint_end as *const ::core::ffi::c_void,
    sched::sift_maint_heat_note as *const ::core::ffi::c_void,
    sched::sift_maint_idx_init as *const ::core::ffi::c_void,
    sched::sift_maint_tail_cursor as *const ::core::ffi::c_void,
    sched::sift_maint_tail_cursor_set as *const ::core::ffi::c_void,
    sched::sift_maint_worker_exit as *const ::core::ffi::c_void,
    step_drain::sift_maint_relation_step as *const ::core::ffi::c_void,
    step_drain::sift_maint_step_failed as *const ::core::ffi::c_void,
    step_drain::sift_maint_step_lock_waiter as *const ::core::ffi::c_void,
    step_drain_ops::sift_maint_rel_vacuum_begin as *const ::core::ffi::c_void,
    step_drain_ops::sift_maint_rel_vacuum_end as *const ::core::ffi::c_void,
    step_drain_ops::sift_mops_sql_merge as *const ::core::ffi::c_void,
    step_drain_ops::sift_mops_sql_promote as *const ::core::ffi::c_void,
    vacuum::sift_mops_bulkdelete as *const ::core::ffi::c_void,
    vacuum::sift_mops_reclaim_space as *const ::core::ffi::c_void,
    vacuum::sift_mops_vacuumcleanup as *const ::core::ffi::c_void,
    vacuum::sift_vacuum_defer as *const ::core::ffi::c_void,
    vacuum::sift_vacuum_maint_snap as *const ::core::ffi::c_void,
    vacuum::sift_vacuum_owes as *const ::core::ffi::c_void,
    vacuum::sift_vacuum_rewrite_budget as *const ::core::ffi::c_void,
    vacuum::sift_vacuum_rewrite_cap as *const ::core::ffi::c_void,
    vacuum::sift_vacuum_say_deferred as *const ::core::ffi::c_void,
]);
