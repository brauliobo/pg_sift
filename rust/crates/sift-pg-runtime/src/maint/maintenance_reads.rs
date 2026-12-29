use crate::abi::consts::{B_AUTOVAC_WORKER, SIFT_MAINT_LOCK_BLKNO};
use crate::abi::pg_types::CErrorDataHead;
use crate::shm::maint::types;
use core::ffi::{c_char, c_int, c_void};
use sift_pg_base::pg::{externs, server};
use sift_pg_base::sys;

macro_rules! safe_reads {
    ($($name:ident($($arg:ident: $ty:ty),*) -> $ret:ty => $body:expr;)*) => {
        $(#[inline] pub(super) fn $name($($arg: $ty),*) -> $ret { unsafe { $body } })*
    };
}
safe_reads! {
    my_database_id() -> u64 => u64::from(externs::MyDatabaseId);
    my_proc_pid() -> u64 => externs::MyProcPid as i64 as u64;
    my_proc_number() -> u64 => externs::MyProcNumber as i64 as u64;
    my_backend_type() -> u64 => externs::MyBackendType as i64 as u64;
    is_under_postmaster() -> u64 => u64::from(externs::IsUnderPostmaster);
    am_auto_vacuum_worker_process() -> u64 => u64::from(externs::MyBackendType == B_AUTOVAC_WORKER);
    active_snapshot_set() -> u64 => u64::from(server::ActiveSnapshotSet());
    max_worker_processes() -> u64 => externs::max_worker_processes as i64 as u64;
    pg_wal_usage() -> u64 => externs::pgWalUsage.wal_bytes;
    transaction_in_progress(p0: u32) -> u64 => u64::from(p0 != 0 && externs::TransactionIdIsInProgress(p0));
    transaction_aborted(p0: u32) -> u64 => u64::from(p0 != 0 && externs::TransactionIdDidAbort(p0));
    kill(p0: i32) -> u64 => { externs::kill(p0 as c_int, 15); 1 };
    shm_my_procno() -> u64 => externs::MyProcNumber as i64 as u64;
    max_wal_senders() -> u64 => raw::max_wal_senders as i64 as u64;
    data_directory() -> *const c_char => raw::DataDir;
    config_reload_pending() -> u64 => u64::from(core::ptr::read_volatile(&raw const raw::ConfigReloadPending) != 0);
    proc_exit_inprogress() -> u64 => u64::from(sift_pg_agg_exec::abi::pg_sys::proc_exit_inprogress);
    my_beentry() -> u64 => u64::from(!raw::MyBEEntry.is_null());
    my_proc() -> u64 => u64::from(!sift_pg_agg_exec::abi::pg_sys::MyProc.is_null());
    max_backends() -> u64 => raw::MaxBackends as i64 as u64;
    async_maintenance() -> u64 => u64::from(crate::crt::host::pg_syms::sift_async_maintenance);
    maintenance_naptime() -> u64 => crate::crt::entry::sift_maintenance_naptime as i64 as u64;
    maintenance_cost_delay() -> u64 => crate::crt::entry::sift_maintenance_cost_delay as i64 as u64;
    maintenance_wal_rate() -> u64 => crate::crt::entry::sift_maintenance_wal_rate as i64 as u64;
    standby_conflicts() -> u64 => u64::from(crate::crt::entry::sift_standby_conflicts);
    vacuum_rewrite_limit() -> u64 => crate::crt::entry::sift_vacuum_rewrite_limit as i64 as u64;
    max_derived_workers() -> u64 => crate::crt::entry::sift_max_derived_workers as i64 as u64;
    get_xlog_insert_rec_ptr() -> u64 => raw::GetXLogInsertRecPtr();
    get_top_transaction_id() -> u64 => u64::from(raw::GetTopTransactionId());
    get_background_worker_type_by_pid(p0: i32) -> *const c_char => raw::GetBackgroundWorkerTypeByPid(p0);
    proc_exit(p0: i32) -> u64 => { raw::proc_exit(p0); 1 };
    reset_latch() -> u64 => { sift_pg_agg_exec::abi::pg_sys::ResetLatch(sift_pg_agg_exec::abi::pg_sys::MyLatch); 1 };
}
#[inline]
pub(super) fn server_host() -> *const types::CMaintHost {
    &raw const raw::sift_maint_server_host
}
mod raw {
    use super::*;
    unsafe extern "C" {
        pub(super) static max_wal_senders: c_int;
        pub(super) static DataDir: *const c_char;
        pub(super) static ConfigReloadPending: c_int;
        pub(super) static MyBEEntry: *mut u8;
        pub(super) static MaxBackends: c_int;
        pub(super) static sift_maint_server_host: types::CMaintHost;
        pub(super) fn GetXLogInsertRecPtr() -> u64;
        pub(super) fn GetTopTransactionId() -> u32;
        pub(super) fn GetBackgroundWorkerTypeByPid(pid: c_int) -> *const c_char;
        pub(super) fn proc_exit(code: c_int);
    }
}
macro_rules! generic_reads {
    ($($name:ident($($arg:ident: $ty:ty),*) -> $ret:ty => $body:expr;)*) => {
        $(#[inline] pub(super) unsafe fn $name<T>($($arg: $ty),*) -> $ret { unsafe { $body } })*
    };
}
generic_reads! {
    relation_get_relid(p0: *const T) -> u64 => u64::from(sys::pg_relation_id(p0.cast()));
    index_relation_id(p0: *const T) -> u64 => u64::from(sys::pg_pg_index_indrelid(sys::pg_relation_index(p0.cast())));
    relation_persistence(p0: *const T) -> u64 => u64::from(sys::pg_pg_class_persistence(sys::pg_relation_class(p0.cast())));
    relation_get_relation_name(p0: *const T) -> *const c_char => sys::pg_relation_class(p0.cast()).byte_add(sys::pg_layout().class_name).cast();
    relation_access_method(p0: *const T) -> u64 => u64::from(sys::pg_pg_class_am(sys::pg_relation_class(p0.cast())));
    unlock_page(p0: *const T, p1: i32) -> u64 => { externs::UnlockPage(p0.cast_mut().cast(), SIFT_MAINT_LOCK_BLKNO, p1 as c_int); 1 };
    sqlerrcode(p0: *const T) -> (u32, *const c_char, *const c_char) => { let e = &*p0.cast::<CErrorDataHead>(); (e.sqlerrcode as u32, e.message.cast_const(), e.detail.cast_const()) };
    isnull(p0: *const T) -> u64 => { sys::pg_set_fcinfo_isnull(p0.cast_mut().cast(), true); 1 };
    tranche_new(p0: *const T) -> u64 => externs::sift_pg_tranche_new(p0.cast()) as i64 as u64;
    tranche_register(p0: i32, p1: *const T) -> u64 => { externs::sift_pg_tranche_register(p0 as c_int, p1.cast()); 1 };
}

unsafe extern "C" {
    #[link_name = "GetCurrentTimestamp"]
    pub(super) safe fn get_current_timestamp() -> u64;
    #[link_name = "RecoveryInProgress"]
    pub(super) safe fn recovery_in_progress() -> bool;
    #[link_name = "IsInParallelMode"]
    pub(super) safe fn is_in_parallel_mode() -> bool;
    #[link_name = "sift_pg_maint_read_sync_rep_requested"]
    pub(super) safe fn sync_rep_requested() -> u64;
    #[link_name = "sift_pg_maint_read_xlog_standby_info_active"]
    pub(super) safe fn xlog_standby_info_active() -> u64;
    #[link_name = "GetCurrentSubTransactionId"]
    pub(super) safe fn get_current_sub_transaction_id() -> u32;
    #[link_name = "GetTopTransactionIdIfAny"]
    pub(super) safe fn get_top_transaction_id_if_any() -> u32;
    #[link_name = "sift_pg_maint_read_limit_or"]
    pub(super) safe fn limit_or() -> u64;
    #[link_name = "sift_pg_maint_read_limit"]
    pub(super) safe fn limit() -> u64;
    #[link_name = "sift_pg_maint_read_bgw_extra"]
    pub(super) safe fn bgw_extra() -> *const core::ffi::c_char;
    #[link_name = "sift_pg_maint_read_blcksz"]
    pub(super) safe fn blcksz() -> u64;
    #[link_name = "sift_pg_maint_read_relation_needs_wal"]
    pub(super) fn relation_needs_wal(p0: *const c_void) -> u64;
    #[link_name = "sift_pg_maint_read_find_option"]
    pub(super) safe fn find_option() -> u64;
    #[link_name = "sift_pg_maint_read_instr_time_set_current"]
    pub(super) safe fn instr_time_set_current() -> u64;
    #[link_name = "sift_pg_maint_read_sched_getaffinity"]
    pub(super) safe fn sched_getaffinity() -> u64;
    #[link_name = "sift_pg_maint_read_sched_setscheduler"]
    pub(super) safe fn sched_setscheduler() -> u64;
    #[link_name = "sift_pg_maint_read_pgstat_begin_read_activity"]
    pub(super) fn pgstat_begin_read_activity(p0: i32, p1: *const c_void) -> u64;
    #[link_name = "sift_pg_maint_read_spin_lock_acquire"]
    pub(super) fn spin_lock_acquire(p0: i32, p1: *const c_void) -> u64;
    #[link_name = "sift_pg_maint_read_oid_is_valid"]
    pub(super) safe fn oid_is_valid(p0: u32, p1: u32) -> u64;
    #[link_name = "sift_pg_maint_read_pg_nargs"]
    pub(super) fn pg_nargs(p0: *const c_void, p1: *const c_void) -> u64;
    #[link_name = "sift_pg_maint_read_strstr"]
    pub(super) fn strstr(p0: *const c_void, p1: *const c_void) -> u64;
    #[link_name = "sift_pg_maint_read_resource_id"]
    pub(super) safe fn resource_id(p0: i32) -> u64;
    #[link_name = "sift_pg_maint_read_shm_lock"]
    pub(super) fn shm_lock(p0: *const c_void) -> u64;
    #[link_name = "sift_pg_maint_read_shm_lock_shared"]
    pub(super) fn shm_lock_shared(p0: *const c_void) -> u64;
    #[link_name = "sift_pg_maint_read_shm_unlock"]
    pub(super) fn shm_unlock(p0: *const c_void) -> u64;
    #[link_name = "sift_pg_maint_read_maint_options"]
    pub(super) fn maint_options(p0: *const c_void) -> *const super::CMaintOptions;
    #[link_name = "sift_pg_maint_read_u64set_probe"]
    pub(super) fn u64set_probe(p0: *const c_void, p1: u64) -> u64;
    #[link_name = "sift_pg_maint_read_test_watch"]
    pub(super) fn test_watch(p0: *const c_void, p1: *const c_void) -> u64;
    #[link_name = "sift_pg_maint_read_maint_test_watch_attempt"]
    pub(super) fn maint_test_watch_attempt(p0: *const c_void, p1: *const c_void) -> u64;
    #[link_name = "sift_pg_maint_read_maint_worker_by_pid"]
    pub(super) fn maint_worker_by_pid(p0: *const c_void, p1: *const c_void) -> u64;
    #[link_name = "sift_pg_maint_read_pg_atomic_fetch_add_u64"]
    pub(super) fn pg_atomic_fetch_add_u64(p0: *const c_void) -> u64;
    #[link_name = "sift_pg_maint_read_merge_locked"]
    pub(super) fn has_merge_callback(p0: *const c_void) -> u64;
    #[link_name = "sift_pg_maint_read_pid"]
    pub(super) fn pid(p0: *const c_void) -> u64;
}
