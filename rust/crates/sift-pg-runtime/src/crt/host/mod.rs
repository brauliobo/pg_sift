pub mod cache_prog;
pub(crate) mod cb_hooks;
pub(crate) mod cb_sql;
pub mod hybrid_driver;
pub mod io_meta;
pub mod io_reader;
pub mod io_stream;
pub(crate) mod leaf;
pub mod memory_transactions;
pub mod misc;
pub mod par;
mod pg;
pub mod pg_syms;
pub(crate) mod prog_sql;
pub mod prog_sql_emit;
pub(crate) mod prog_sql_rows;
pub mod runtime;
pub mod shm;
pub mod shm_budget;
pub mod sql;
pub mod sql_inspect;
pub mod store;
pub use memory_transactions as runtime_ext;
pub(crate) mod sql_entry;
pub mod worker_par;
use super::set_err;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
trait CastPtrExt {
    fn cast_ptr<T>(self) -> *mut T;
}
impl CastPtrExt for u64 {
    fn cast_ptr<T>(self) -> *mut T {
        self as usize as *mut T
    }
}
pub(crate) use crate::abi::consts::{
    ERRCODE_INSUFFICIENT_PRIVILEGE, ERRCODE_NULL_NOT_ALLOWED, ERRCODE_PROGRAM_LIMIT_EXCEEDED,
    ERRCODE_TRIGGER_VIOLATED, ERRCODE_UNDEFINED_TABLE, ERRCODE_WRONG_OBJECT_TYPE, pg_sqlstate,
};
pub(crate) use crate::common::ERRCODE_OBJECT_NOT_IN_PREREQ;
pub(crate) use crate::pg::externs::sift_fc_host_my_pid;
pub(crate) use crate::pg::externs::{
    sift_par_host_pfree, sift_r3_host_alloc_exact_cx, sift_r3_host_check_interrupts,
    sift_r3_host_now_us, sift_r3_host_recovery_in_progress, sift_r3_host_rel_name,
    sift_r3_host_rel_oid, sift_shm_host_backoff_no_cfi, sift_shm_host_lwlock_acq,
    sift_shm_host_lwlock_rel, sift_shm_host_spin_lock, sift_shm_host_spin_unlock,
};
pub(crate) const ERRCODE_INVALID_PARAM: u32 = crate::abi::consts::ERRCODE_INVALID_PARAMETER_VALUE;
pub(crate) unsafe fn set_pg_err(
    err: *mut SiftErrBuf,
    sqlstate: u32,
    msg: &str,
    detail: Option<&str>,
    hint: Option<&str>,
) -> SiftStatus {
    unsafe {
        let st = set_err(err, SiftStatus::ErrHostPropagate, msg, detail, hint);
        if let Some(eb) = err.as_mut() {
            eb.arg0 = sqlstate;
        }
        st
    }
}
pub(crate) unsafe fn open_relation(
    relid: u32,
    lock: c_int,
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    let mut oa_ret = 0u64;
    let oa_u0: u64 = u64::from(relid);
    let oa_i1: i64 = i64::from(lock);
    let st = unsafe { pg::sift_crt_pg_open_relation(oa_u0, oa_i1, &mut oa_ret, err) };
    if st == SiftStatus::Ok {
        Ok(oa_ret as usize as *mut c_void)
    } else {
        Err(st)
    }
}
pub(crate) unsafe fn open_table(
    relid: u32,
    lock: c_int,
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    let mut oa_ret = 0u64;
    let oa_u0: u64 = u64::from(relid);
    let oa_i1: i64 = i64::from(lock);
    let st = unsafe { pg::sift_crt_pg_open_table(oa_u0, oa_i1, &mut oa_ret, err) };
    if st == SiftStatus::Ok {
        Ok(oa_ret as usize as *mut c_void)
    } else {
        Err(st)
    }
}
pub(crate) unsafe fn palloc_copy_bytes(
    src: *const u8,
    bytes: usize,
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    if bytes == 0 {
        return Ok(ptr::null_mut());
    }
    let pa_p0: *mut c_void = core::ptr::null_mut();
    let mut pa_ret: u64 = 0;
    let pa_u0: u64 = bytes as u64;
    let st = unsafe { pg::sift_crt_pg_alloc(pa_p0, pa_u0, &mut pa_ret, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let dst = pa_ret as usize as *mut u8;
    unsafe { ptr::copy_nonoverlapping(src, dst, bytes) };
    Ok(dst.cast())
}
unsafe fn create_context(
    parent: *mut HostMemCtx,
    name: *const c_char,
    create: unsafe extern "C" fn(
        *mut HostMemCtx,
        *mut c_void,
        *mut u64,
        *mut SiftErrBuf,
    ) -> SiftStatus,
) -> *mut HostMemCtx {
    unsafe {
        sift_pg_f2_storage::storage::common::pg_rs_call_out(
            ptr::null_mut(),
            ptr::null_mut(),
            |out, eb| {
                return_value(out, |result| {
                    create(parent, name.cast_mut().cast(), result, eb)
                })
            },
        )
    }
}
pub(crate) unsafe fn crt_put_srf_row(
    rsi: *mut c_void,
    vals: &[usize],
    nulls: &[bool],
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg::sift_crt_pg_put_values(
            rsi,
            vals.as_ptr().cast_mut().cast(),
            nulls.as_ptr().cast_mut().cast(),
            err,
        )
    }
}
pub(crate) unsafe fn crt_pg_void3_inspect_cat_trig_chk(
    p0: *mut c_void,
    p1: *const c_char,
    p2: *const c_char,
) {
    unsafe {
        super::pg_rs_call(ptr::null_mut(), |eb| {
            crate::crt::host::leaf::actions::inspect_cat_trig_chk(
                p0,
                p1.cast_mut().cast(),
                p2.cast_mut().cast(),
                eb,
            )
        });
    }
}
pub(crate) unsafe fn crt_pg_void3_explain_prop_text(
    p0: *mut sift_abi::PgExplainState,
    p1: *const c_char,
    p2: *const c_char,
) {
    unsafe {
        super::pg_rs_call(ptr::null_mut(), |eb| {
            pg::sift_crt_pg_explain_text(p0, p1.cast_mut().cast(), p2.cast_mut().cast(), eb)
        });
    }
}
#[inline]
pub(crate) unsafe fn set_invariant(err: *mut SiftErrBuf, msg: &str) -> SiftStatus {
    unsafe { set_err(err, SiftStatus::ErrInvariant, msg, None, None) }
}
pub(crate) trait LeafResult {
    fn from_word(word: u64) -> Self;
}
impl<T> LeafResult for *const T {
    fn from_word(word: u64) -> Self {
        word.cast_ptr()
    }
}
impl<T> LeafResult for *mut T {
    fn from_word(word: u64) -> Self {
        word.cast_ptr()
    }
}
impl LeafResult for bool {
    fn from_word(word: u64) -> Self {
        word != 0
    }
}
impl LeafResult for u32 {
    fn from_word(word: u64) -> Self {
        word as u32
    }
}
impl LeafResult for c_int {
    fn from_word(word: u64) -> Self {
        word as c_int
    }
}
impl LeafResult for u64 {
    fn from_word(word: u64) -> Self {
        word
    }
}
unsafe fn return_value<T: LeafResult>(
    out: *mut T,
    call: impl FnOnce(&mut u64) -> SiftStatus,
) -> SiftStatus {
    let mut value = 0;
    let status = call(&mut value);
    if status == SiftStatus::Ok && !out.is_null() {
        unsafe { *out = T::from_word(value) }
    }
    status
}
fn outputs<T: Default>(call: impl FnOnce(&mut T) -> SiftStatus) -> Result<T, SiftStatus> {
    let mut result = T::default();
    match call(&mut result) {
        SiftStatus::Ok => Ok(result),
        st => Err(st),
    }
}
#[unsafe(no_mangle)]
pub static sift_vtbl_runtime_crt_host: sift_pg_base::FnTable<117> = sift_pg_base::FnTable([
    cache_prog::sift_cache_discard_all as *const ::core::ffi::c_void,
    cache_prog::sift_cache_free as *const ::core::ffi::c_void,
    cache_prog::sift_cache_resync_context as *const ::core::ffi::c_void,
    cache_prog::sift_cache_retire_context as *const ::core::ffi::c_void,
    io_meta::sift_maint_rescan_db as *const ::core::ffi::c_void,
    io_meta::sift_maint_storage_failed as *const ::core::ffi::c_void,
    io_meta::sift_maint_storage_step as *const ::core::ffi::c_void,
    io_meta::sift_meta_is_f2 as *const ::core::ffi::c_void,
    io_meta::sift_meta_peek_format as *const ::core::ffi::c_void,
    io_meta::sift_meta_resolve_major as *const ::core::ffi::c_void,
    io_meta::sift_quar_meta_info as *const ::core::ffi::c_void,
    io_meta::sift_store_extent_map as *const ::core::ffi::c_void,
    io_meta::sift_store_immutable_extents as *const ::core::ffi::c_void,
    io_meta::sift_store_verify as *const ::core::ffi::c_void,
    io_stream::sift_store_init_meta as *const ::core::ffi::c_void,
    io_stream::sift_store_init_meta_ex as *const ::core::ffi::c_void,
    io_stream::sift_wt_expect as *const ::core::ffi::c_void,
    io_stream::sift_wt_pace_worker as *const ::core::ffi::c_void,
    io_stream::sift_wt_publish as *const ::core::ffi::c_void,
    io_stream::sift_wt_release as *const ::core::ffi::c_void,
    io_stream::sift_wt_reserve_below as *const ::core::ffi::c_void,
    memory_transactions::sift_check_relation as *const ::core::ffi::c_void,
    memory_transactions::sift_check_step as *const ::core::ffi::c_void,
    memory_transactions::sift_errctx_name as *const ::core::ffi::c_void,
    memory_transactions::sift_extend_zeroed_locked_to as *const ::core::ffi::c_void,
    memory_transactions::sift_extension_lock as *const ::core::ffi::c_void,
    memory_transactions::sift_extension_prepare as *const ::core::ffi::c_void,
    memory_transactions::sift_mem_alloc as *const ::core::ffi::c_void,
    memory_transactions::sift_mem_commit as *const ::core::ffi::c_void,
    memory_transactions::sift_mem_generation_create as *const ::core::ffi::c_void,
    memory_transactions::sift_mem_init as *const ::core::ffi::c_void,
    misc::sift_bgw_check_build as *const ::core::ffi::c_void,
    misc::sift_bgw_stamp_build as *const ::core::ffi::c_void,
    misc::sift_collation_ascii_lower as *const ::core::ffi::c_void,
    misc::sift_default_btree_opclass as *const ::core::ffi::c_void,
    misc::sift_default_btree_opfamily as *const ::core::ffi::c_void,
    misc::sift_depend_scan_begin as *const ::core::ffi::c_void,
    misc::sift_depend_scan_end as *const ::core::ffi::c_void,
    misc::sift_depend_scan_next as *const ::core::ffi::c_void,
    misc::sift_explain_resource as *const ::core::ffi::c_void,
    misc::sift_explain_wanted as *const ::core::ffi::c_void,
    misc::sift_log_pages as *const ::core::ffi::c_void,
    misc::sift_resource_identity as *const ::core::ffi::c_void,
    misc::sift_wait as *const ::core::ffi::c_void,
    misc::sift_wal_snapshot_conflict as *const ::core::ffi::c_void,
    runtime::sift_horizon as *const ::core::ffi::c_void,
    runtime::sift_horizon_read_guard as *const ::core::ffi::c_void,
    runtime::sift_horizon_vacuum_read_begin as *const ::core::ffi::c_void,
    runtime::sift_horizon_vacuum_read_pin as *const ::core::ffi::c_void,
    runtime::sift_mc_commit as *const ::core::ffi::c_void,
    runtime::sift_part_appends as *const ::core::ffi::c_void,
    runtime::sift_part_lock_acquire as *const ::core::ffi::c_void,
    runtime::sift_part_lock_conditional as *const ::core::ffi::c_void,
    runtime::sift_part_lock_pair as *const ::core::ffi::c_void,
    runtime::sift_part_stripes as *const ::core::ffi::c_void,
    runtime::sift_part_unlock as *const ::core::ffi::c_void,
    runtime::sift_part_unlock_pair as *const ::core::ffi::c_void,
    shm_budget::sift_shm_exit_after_connect as *const ::core::ffi::c_void,
    shm_budget::sift_shm_is_exiting as *const ::core::ffi::c_void,
    shm_budget::sift_shm_mem_admit as *const ::core::ffi::c_void,
    shm_budget::sift_shm_mem_pressure as *const ::core::ffi::c_void,
    shm_budget::sift_shm_mem_release as *const ::core::ffi::c_void,
    shm_budget::sift_shm_server_memory_limit as *const ::core::ffi::c_void,
    shm_budget::sift_shm_server_memory_used as *const ::core::ffi::c_void,
    shm::sift_comb_submit as *const ::core::ffi::c_void,
    shm::sift_lease_take as *const ::core::ffi::c_void,
    shm::sift_shm_dhash_attach as *const ::core::ffi::c_void,
    shm::sift_shm_dhash_ctrl_init as *const ::core::ffi::c_void,
    shm::sift_shm_registry as *const ::core::ffi::c_void,
    shm::sift_struct_epoch_floor as *const ::core::ffi::c_void,
    shm::sift_struct_epoch_hold as *const ::core::ffi::c_void,
    sql::sift_api_check_desc as *const ::core::ffi::c_void,
    sql::sift_api_close as *const ::core::ffi::c_void,
    sql::sift_api_open as *const ::core::ffi::c_void,
    sql::sift_api_ratio as *const ::core::ffi::c_void,
    sql::sift_inspect_lock_busy as *const ::core::ffi::c_void,
    sql::sift_inspect_maintain_table_acl as *const ::core::ffi::c_void,
    sql::sift_maintain_f2 as *const ::core::ffi::c_void,
    sql_inspect::sift_check_catalog_trigger as *const ::core::ffi::c_void,
    sql_inspect::sift_check_inspect as *const ::core::ffi::c_void,
    sql_inspect::sift_facet_recheck_begin as *const ::core::ffi::c_void,
    sql_inspect::sift_facet_recheck_end as *const ::core::ffi::c_void,
    sql_inspect::sift_fsm_struct_reuse_log as *const ::core::ffi::c_void,
    sql_inspect::sift_fsm_struct_reuse_redo as *const ::core::ffi::c_void,
    sql_inspect::sift_inspect_expect as *const ::core::ffi::c_void,
    sql_inspect::sift_inspect_require_ready as *const ::core::ffi::c_void,
    sql_inspect::sift_json_build_object_swap as *const ::core::ffi::c_void,
    sql_inspect::sift_may_inspect_as as *const ::core::ffi::c_void,
    sql_inspect::sift_may_inspect_rel as *const ::core::ffi::c_void,
    sql_inspect::sift_may_read_stats as *const ::core::ffi::c_void,
    sql_inspect::sift_open_target as *const ::core::ffi::c_void,
    sql_inspect::sift_refuse_partitioned_index as *const ::core::ffi::c_void,
    sql_inspect::sift_require_acl as *const ::core::ffi::c_void,
    sql_inspect::sift_require_stats_reader as *const ::core::ffi::c_void,
    sql_inspect::sift_require_writable as *const ::core::ffi::c_void,
    sql_inspect::sift_try_index_open_nowait as *const ::core::ffi::c_void,
    sql_inspect::sift_try_open_listed as *const ::core::ffi::c_void,
    store::sift_store_commute_opexpr as *const ::core::ffi::c_void,
    store::sift_store_deconstruct_array as *const ::core::ffi::c_void,
    store::sift_store_ops_for_oid as *const ::core::ffi::c_void,
    store::sift_store_ops_register as *const ::core::ffi::c_void,
    store::sift_store_order_ops as *const ::core::ffi::c_void,
    store::sift_store_table_qual as *const ::core::ffi::c_void,
    worker_par::sift_check_maintain as *const ::core::ffi::c_void,
    worker_par::sift_par_barrier_arrive as *const ::core::ffi::c_void,
    worker_par::sift_par_barrier_init as *const ::core::ffi::c_void,
    worker_par::sift_par_end as *const ::core::ffi::c_void,
    worker_par::sift_par_enter as *const ::core::ffi::c_void,
    worker_par::sift_par_launch as *const ::core::ffi::c_void,
    worker_par::sift_par_launch_workers as *const ::core::ffi::c_void,
    worker_par::sift_par_setup as *const ::core::ffi::c_void,
    worker_par::sift_par_worker_begin as *const ::core::ffi::c_void,
    worker_par::sift_par_worker_end as *const ::core::ffi::c_void,
    worker_par::sift_worker_ok as *const ::core::ffi::c_void,
    worker_par::sift_worker_register as *const ::core::ffi::c_void,
    worker_par::sift_worker_subject as *const ::core::ffi::c_void,
    worker_par::sift_worker_subject_db as *const ::core::ffi::c_void,
]);
