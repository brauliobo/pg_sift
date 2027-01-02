use sift_pg_base::pg::frame::global as pg_global;
pub mod cache_prog;
pub(crate) mod cb_hooks;
pub(crate) mod cb_sql;
#[cfg(feature = "host-pg")]
pub(crate) mod hooks_pg;
pub mod hybrid_driver;
pub mod io_meta;
pub mod io_reader;
pub mod io_stream;
#[cfg(feature = "host-pg")]
pub(crate) mod json_build;
pub(crate) mod leaf;
pub mod memory_transactions;
pub mod misc;
pub mod par;
pub(crate) mod pg;
pub(crate) mod pg_direct;
pub(crate) mod pg_rt;
pub mod pg_syms;
pub(crate) mod prog_sql;
pub mod prog_sql_emit;
pub(crate) mod prog_sql_rows;
pub mod runtime;
pub(crate) mod session_pg;
pub mod shm;
pub mod shm_budget;
pub mod sql;
#[cfg(feature = "host-pg")]
pub mod sql_functions;
pub mod sql_inspect;
pub mod store;
pub mod target;
#[cfg(feature = "host-pg")]
pub(crate) mod vis_pg;
pub use memory_transactions as runtime_ext;
pub mod worker_par;
pub(crate) use crate::abi::consts::{
    ERRCODE_INSUFFICIENT_PRIVILEGE, ERRCODE_NULL_NOT_ALLOWED, ERRCODE_PROGRAM_LIMIT_EXCEEDED, ERRCODE_TRIGGER_VIOLATED,
    ERRCODE_UNDEFINED_TABLE, ERRCODE_WRONG_OBJECT_TYPE, pg_sqlstate,
};
pub(crate) use crate::common::ERRCODE_OBJECT_NOT_IN_PREREQ;
pub(crate) use crate::pg::externs::{
    sift_par_host_pfree, sift_r3_host_alloc_exact_cx, sift_r3_host_check_interrupts, sift_r3_host_now_us,
    sift_r3_host_recovery_in_progress, sift_r3_host_rel_name,
};
use core::ffi::c_char;
use core::ptr;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg::rel::OpenRel;
use sift_pg_base::pg::types::LockMode;
pub(crate) const ERRCODE_INVALID_PARAM: u32 = crate::abi::consts::ERRCODE_INVALID_PARAMETER_VALUE;
macro_rules! host_fns {
    ($($vis:vis fn $name:ident($($arg:ident: $ty:ty),* $(,)?) $(-> $ret:ty)? => $body:expr;)*) => {
        $(#[inline] $vis fn $name($($arg: $ty),*) $(-> $ret)? { $body })*
    };
    (safe $($vis:vis fn $name:ident($($arg:ident: $ty:ty),* $(,)?) $(-> $ret:ty)? => $body:expr;)*) => {
        $(#[inline] $vis fn $name($($arg: $ty),*) $(-> $ret)? { #[allow(unused_unsafe)] unsafe { $body } })*
    };
    (unsafe $($vis:vis fn $name:ident($($arg:ident: $ty:ty),* $(,)?) $(-> $ret:ty)? => $body:expr;)*) => {
        $(#[inline] $vis unsafe fn $name($($arg: $ty),*) $(-> $ret)? { #[allow(unused_unsafe)] unsafe { $body } })*
    };
}
pub(super) use host_fns;
#[inline]
pub(super) fn ne_u32(b: &[u8], o: usize) -> u32 {
    u32::from_ne_bytes(b[o..o + 4].try_into().unwrap_or_default())
}
#[inline]
pub(super) fn ne_u64(b: &[u8], o: usize) -> u64 {
    u64::from_ne_bytes(b[o..o + 8].try_into().unwrap_or_default())
}
#[inline]
pub(crate) fn pg_err(sqlstate: u32, msg: &str, detail: Option<&str>, hint: Option<&str>) -> SiftError {
    SiftError::host_sqlstate(sqlstate, msg).with_detail(detail.unwrap_or("")).with_hint(hint.unwrap_or(""))
}
#[inline]
pub(crate) fn write_res(err: Option<&mut SiftErrBuf>, res: Result<(), SiftError>) -> SiftStatus {
    match res {
        Ok(()) => SiftStatus::Ok,
        Err(e) => unsafe { sift_pg_base::guard::write_error(err.map_or(ptr::null_mut(), ptr::from_mut), &e) },
    }
}
#[inline]
pub(crate) fn write_out_res<T>(out: Option<&mut T>, err: &mut SiftErrBuf, res: Result<T, SiftError>) -> SiftStatus {
    match res {
        Ok(val) => {
            if let Some(slot) = out {
                *slot = val;
            }
            SiftStatus::Ok
        }
        Err(e) => unsafe { sift_pg_base::guard::write_error(err, &e) },
    }
}
/// Opens a relation in `lock`; it closes when dropped.
pub(crate) fn open_relation(relid: u32, lock: LockMode) -> Result<OpenRel, SiftError> {
    // SAFETY: it takes any object id, raises for one that is none, and gives one open with `lock`.
    unsafe {
        let rel = pg::sift_crt_pg_open_relation(u64::from(relid), i64::from(lock.as_raw()))?;
        OpenRel::from_raw(rel.cast(), lock).ok_or_else(|| SiftError::invariant("an opened relation"))
    }
}
/// As [`open_relation`], for a relation that holds rows.
pub(crate) fn open_table(relid: u32, lock: LockMode) -> Result<OpenRel, SiftError> {
    // SAFETY: as in `open_relation`.
    unsafe {
        let rel = pg::sift_crt_pg_open_table(u64::from(relid), i64::from(lock.as_raw()))?;
        OpenRel::from_raw(rel.cast(), lock).ok_or_else(|| SiftError::invariant("an opened table"))
    }
}
fn create_context(
    parent: Option<&HostMemCtx>,
    name: Option<&core::ffi::CStr>,
    create: impl FnOnce(*mut HostMemCtx, *const c_char) -> Result<*mut HostMemCtx, SiftError>,
) -> *mut HostMemCtx {
    let (parent, name) =
        (parent.map_or(ptr::null_mut(), HostMemCtx::as_ptr), name.map_or(ptr::null(), core::ffi::CStr::as_ptr));
    pg_global::result_out(ptr::null_mut(), |out| Ok(*out = create(parent, name)?))
}
pub(crate) fn crt_put_srf_row(
    rsi: &mut sift_pg_sys::pg::ReturnSetInfo,
    vals: &[usize],
    nulls: &[bool],
) -> Result<(), SiftError> {
    Ok(sift_pg_base::pg::guard(|| unsafe {
        sift_pg_sys::pg::tuplestore_putvalues(
            rsi.setResult,
            rsi.setDesc,
            vals.as_ptr().cast_mut(),
            nulls.as_ptr().cast_mut(),
        );
    })?)
}
#[unsafe(no_mangle)]
pub static sift_vtbl_runtime_crt_host: sift_pg_base::FnTable<103> = sift_pg_base::FnTable([
    cache_prog::sift_cache_discard_all as *const (),
    cache_prog::sift_cache_free as *const (),
    cache_prog::sift_cache_resync_context as *const (),
    io_meta::sift_maint_rescan_db as *const (),
    io_meta::sift_meta_is_f2 as *const (),
    io_meta::sift_meta_peek_format as *const (),
    io_meta::sift_meta_resolve_major as *const (),
    io_meta::sift_quar_meta_info as *const (),
    io_meta::sift_store_extent_map as *const (),
    io_meta::sift_store_immutable_extents as *const (),
    io_meta::sift_store_verify as *const (),
    io_stream::sift_store_init_meta as *const (),
    io_stream::sift_store_init_meta_ex as *const (),
    io_stream::sift_wt_expect as *const (),
    io_stream::sift_wt_pace_worker as *const (),
    io_stream::sift_wt_publish as *const (),
    io_stream::sift_wt_release as *const (),
    io_stream::sift_wt_reserve_below as *const (),
    memory_transactions::sift_check_relation as *const (),
    memory_transactions::sift_check_step as *const (),
    memory_transactions::sift_errctx_name as *const (),
    memory_transactions::sift_extend_zeroed_locked_to as *const (),
    memory_transactions::sift_extension_lock as *const (),
    memory_transactions::sift_extension_prepare as *const (),
    memory_transactions::sift_mem_alloc as *const (),
    memory_transactions::sift_mem_commit as *const (),
    memory_transactions::sift_mem_generation_create as *const (),
    memory_transactions::sift_mem_init as *const (),
    misc::sift_bgw_check_build as *const (),
    misc::sift_bgw_stamp_build as *const (),
    misc::sift_collation_ascii_lower as *const (),
    misc::sift_default_btree_opclass as *const (),
    misc::sift_default_btree_opfamily as *const (),
    misc::sift_depend_scan_begin as *const (),
    misc::sift_depend_scan_end as *const (),
    misc::sift_depend_scan_next as *const (),
    misc::sift_explain_resource as *const (),
    misc::sift_explain_wanted as *const (),
    misc::sift_log_pages as *const (),
    misc::sift_resource_identity as *const (),
    misc::sift_wait as *const (),
    misc::sift_wal_snapshot_conflict as *const (),
    crate::crt::horizon::sift_horizon as *const (),
    crate::crt::horizon::sift_horizon_read_guard as *const (),
    crate::crt::horizon::sift_horizon_vacuum_read_begin as *const (),
    crate::crt::horizon::sift_horizon_vacuum_read_pin as *const (),
    runtime::sift_mc_commit as *const (),
    runtime::sift_part_appends as *const (),
    runtime::sift_part_stripes as *const (),
    shm_budget::sift_shm_exit_after_connect as *const (),
    shm_budget::sift_shm_is_exiting as *const (),
    shm_budget::sift_shm_mem_admit as *const (),
    shm_budget::sift_shm_mem_pressure as *const (),
    shm_budget::sift_shm_mem_release as *const (),
    shm_budget::sift_shm_server_memory_limit as *const (),
    shm_budget::sift_shm_server_memory_used as *const (),
    shm::sift_comb_submit as *const (),
    crate::shm::lease::sift_lease_take as *const (),
    crate::shm::dhash::sift_shm_dhash_attach as *const (),
    crate::shm::dhash::sift_shm_dhash_ctrl_init as *const (),
    shm::sift_struct_epoch_hold as *const (),
    sql::sift_api_check_desc as *const (),
    sql::sift_api_close as *const (),
    sql::sift_api_open as *const (),
    sql::sift_api_ratio as *const (),
    sql::sift_inspect_lock_busy as *const (),
    sql::sift_inspect_maintain_table_acl as *const (),
    sql_inspect::sift_check_catalog_trigger as *const (),
    sql_inspect::sift_check_inspect as *const (),
    sql_inspect::sift_fsm_struct_reuse_log as *const (),
    sql_inspect::sift_fsm_struct_reuse_redo as *const (),
    sql_inspect::sift_inspect_expect as *const (),
    sql_inspect::sift_inspect_require_ready as *const (),
    sql_inspect::sift_json_build_object_swap as *const (),
    sql_inspect::sift_may_inspect_as as *const (),
    sql_inspect::sift_may_inspect_rel as *const (),
    sql_inspect::sift_may_read_stats as *const (),
    sql_inspect::sift_open_target as *const (),
    sql_inspect::sift_refuse_partitioned_index as *const (),
    sql_inspect::sift_require_acl as *const (),
    sql_inspect::sift_require_stats_reader as *const (),
    sql_inspect::sift_require_writable as *const (),
    sql_inspect::sift_try_index_open_nowait as *const (),
    sql_inspect::sift_try_open_listed as *const (),
    store::sift_store_commute_opexpr as *const (),
    store::sift_store_deconstruct_array as *const (),
    store::sift_store_ops_for_oid as *const (),
    store::sift_store_ops_register as *const (),
    store::sift_store_order_ops as *const (),
    store::sift_store_table_qual as *const (),
    worker_par::sift_check_maintain as *const (),
    worker_par::sift_par_barrier_arrive as *const (),
    worker_par::sift_par_barrier_init as *const (),
    worker_par::sift_par_end as *const (),
    worker_par::sift_par_enter as *const (),
    worker_par::sift_par_launch as *const (),
    worker_par::sift_par_launch_workers as *const (),
    worker_par::sift_par_setup as *const (),
    worker_par::sift_par_worker_begin as *const (),
    worker_par::sift_par_worker_end as *const (),
    worker_par::sift_worker_ok as *const (),
    worker_par::sift_worker_register as *const (),
    worker_par::sift_worker_subject_db as *const (),
]);
