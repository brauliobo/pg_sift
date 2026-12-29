use sift_pg_base::pg::frame::global as pg_global;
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
pub(crate) mod pg;
mod pg_direct;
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
use core::ffi::{c_char, c_int};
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
pub(crate) use crate::pg::externs::{
    sift_fc_host_my_pid, sift_par_host_pfree, sift_r3_host_alloc_exact_cx,
    sift_r3_host_check_interrupts, sift_r3_host_now_us, sift_r3_host_recovery_in_progress,
    sift_r3_host_rel_name, sift_r3_host_rel_oid, sift_shm_host_backoff_no_cfi,
    sift_shm_host_lwlock_acq, sift_shm_host_lwlock_rel, sift_shm_host_spin_lock,
    sift_shm_host_spin_unlock,
};
pub(crate) const ERRCODE_INVALID_PARAM: u32 = crate::abi::consts::ERRCODE_INVALID_PARAMETER_VALUE;
macro_rules! host_fns {
    ($($vis:vis fn $name:ident($($arg:ident: $ty:ty),* $(,)?) $(-> $ret:ty)? => $body:expr;)*) => {
        $(#[inline] $vis fn $name($($arg: $ty),*) $(-> $ret)? { $body })*
    };
    (unsafe $($vis:vis fn $name:ident($($arg:ident: $ty:ty),* $(,)?) $(-> $ret:ty)? => $body:expr;)*) => {
        $(#[inline] $vis unsafe fn $name($($arg: $ty),*) $(-> $ret)? { #[allow(unused_unsafe)] unsafe { $body } })*
    };
}
pub(super) use host_fns;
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
) -> Result<*mut u8, SiftStatus> {
    let mut oa_ret = 0u64;
    let oa_u0: u64 = u64::from(relid);
    let oa_i1: i64 = i64::from(lock);
    let st = unsafe { pg::sift_crt_pg_open_relation(oa_u0, oa_i1, &mut oa_ret, err) };
    if st == SiftStatus::Ok {
        Ok(core::ptr::with_exposed_provenance_mut(oa_ret as usize))
    } else {
        Err(st)
    }
}
pub(crate) unsafe fn open_table(
    relid: u32,
    lock: c_int,
    err: *mut SiftErrBuf,
) -> Result<*mut u8, SiftStatus> {
    let mut oa_ret = 0u64;
    let oa_u0: u64 = u64::from(relid);
    let oa_i1: i64 = i64::from(lock);
    let st = unsafe { pg::sift_crt_pg_open_table(oa_u0, oa_i1, &mut oa_ret, err) };
    if st == SiftStatus::Ok {
        Ok(core::ptr::with_exposed_provenance_mut(oa_ret as usize))
    } else {
        Err(st)
    }
}
pub(crate) unsafe fn palloc_copy_bytes(
    src: *const u8,
    bytes: usize,
    err: *mut SiftErrBuf,
) -> Result<*mut u8, SiftStatus> {
    if bytes == 0 {
        return Ok(ptr::null_mut());
    }
    let pa_p0: *mut u8 = core::ptr::null_mut();
    let mut pa_ret: u64 = 0;
    let pa_u0: u64 = bytes as u64;
    let st = unsafe { pg::sift_crt_pg_alloc(pa_p0.cast(), pa_u0, &mut pa_ret, err) };
    st.into_result()?;
    let dst = pa_ret as usize as *mut u8;
    unsafe { ptr::copy_nonoverlapping(src, dst, bytes) };
    Ok(dst.cast())
}
unsafe fn create_context(
    parent: *mut HostMemCtx,
    name: *const c_char,
    create: impl FnOnce(*mut HostMemCtx, *mut c_char, *mut u64, *mut SiftErrBuf) -> SiftStatus,
) -> *mut HostMemCtx {
    unsafe {
        pg_global::call_out(ptr::null_mut(), |out, eb| {
            return_value(out, |result| {
                create(parent, name.cast_mut().cast(), result, eb)
            })
        })
    }
}
pub(crate) unsafe fn crt_put_srf_row(
    rsi: *mut sift_abi::handles::ReturnSetInfo,
    vals: &[usize],
    nulls: &[bool],
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg::sift_crt_pg_put_values(
            rsi.cast(),
            vals.as_ptr().cast_mut().cast(),
            nulls.as_ptr().cast_mut().cast(),
            err,
        )
    }
}
pub(crate) unsafe fn crt_pg_void3_inspect_cat_trig_chk(
    p0: *mut u8,
    p1: *const c_char,
    p2: *const c_char,
) {
    unsafe {
        pg_global::call(|eb| {
            crate::crt::host::leaf::actions::inspect_cat_trig_chk(
                p0.cast(),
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
        pg_global::call(|eb| {
            pg::sift_crt_pg_explain_text(p0, p1.cast_mut().cast(), p2.cast_mut().cast(), eb)
        });
    }
}
#[inline]
pub(crate) unsafe fn set_invariant(err: &mut SiftErrBuf, msg: &str) -> SiftStatus {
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
        word as i32
    }
}
impl LeafResult for u64 {
    fn from_word(word: u64) -> Self {
        word
    }
}
impl LeafResult for usize {
    fn from_word(word: u64) -> Self {
        word as usize
    }
}
#[inline]
pub(crate) fn ret_val<T: LeafResult>(
    call: impl FnOnce(&mut u64) -> SiftStatus,
) -> Result<T, SiftStatus> {
    let mut value = 0;
    call(&mut value).into_result()?;
    Ok(T::from_word(value))
}
pub(crate) unsafe fn return_value<T: LeafResult>(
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
#[inline]
pub(crate) fn status_from_result(r: Result<(), SiftStatus>) -> SiftStatus {
    match r {
        Ok(()) => SiftStatus::Ok,
        Err(st) => st,
    }
}
#[inline]
pub(crate) fn try_status(f: impl FnOnce() -> Result<(), SiftStatus>) -> SiftStatus {
    status_from_result(f())
}
#[inline]
pub(crate) unsafe fn write_out_result<T>(out: *mut T, r: Result<T, SiftStatus>) -> SiftStatus {
    match r {
        Ok(val) => {
            if !out.is_null() {
                unsafe { *out = val };
            }
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}
pub(crate) fn outputs<T: Default>(
    call: impl FnOnce(&mut T) -> SiftStatus,
) -> Result<T, SiftStatus> {
    let mut result = T::default();
    match call(&mut result) {
        SiftStatus::Ok => Ok(result),
        st => Err(st),
    }
}
#[unsafe(no_mangle)]
pub static sift_vtbl_runtime_crt_host: sift_pg_base::FnTable<117> = sift_pg_base::FnTable([
    cache_prog::sift_cache_discard_all as *const (),
    cache_prog::sift_cache_free as *const (),
    cache_prog::sift_cache_resync_context as *const (),
    cache_prog::sift_cache_retire_context as *const (),
    io_meta::sift_maint_rescan_db as *const (),
    io_meta::sift_maint_storage_failed as *const (),
    io_meta::sift_maint_storage_step as *const (),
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
    runtime::sift_horizon as *const (),
    runtime::sift_horizon_read_guard as *const (),
    runtime::sift_horizon_vacuum_read_begin as *const (),
    runtime::sift_horizon_vacuum_read_pin as *const (),
    runtime::sift_mc_commit as *const (),
    runtime::sift_part_appends as *const (),
    runtime::sift_part_lock_acquire as *const (),
    runtime::sift_part_lock_conditional as *const (),
    runtime::sift_part_lock_pair as *const (),
    runtime::sift_part_stripes as *const (),
    runtime::sift_part_unlock as *const (),
    runtime::sift_part_unlock_pair as *const (),
    shm_budget::sift_shm_exit_after_connect as *const (),
    shm_budget::sift_shm_is_exiting as *const (),
    shm_budget::sift_shm_mem_admit as *const (),
    shm_budget::sift_shm_mem_pressure as *const (),
    shm_budget::sift_shm_mem_release as *const (),
    shm_budget::sift_shm_server_memory_limit as *const (),
    shm_budget::sift_shm_server_memory_used as *const (),
    shm::sift_comb_submit as *const (),
    shm::sift_lease_take as *const (),
    shm::sift_shm_dhash_attach as *const (),
    shm::sift_shm_dhash_ctrl_init as *const (),
    shm::sift_shm_registry as *const (),
    shm::sift_struct_epoch_floor as *const (),
    shm::sift_struct_epoch_hold as *const (),
    sql::sift_api_check_desc as *const (),
    sql::sift_api_close as *const (),
    sql::sift_api_open as *const (),
    sql::sift_api_ratio as *const (),
    sql::sift_inspect_lock_busy as *const (),
    sql::sift_inspect_maintain_table_acl as *const (),
    sql::sift_maintain_f2 as *const (),
    sql_inspect::sift_check_catalog_trigger as *const (),
    sql_inspect::sift_check_inspect as *const (),
    sql_inspect::sift_facet_recheck_begin as *const (),
    sql_inspect::sift_facet_recheck_end as *const (),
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
    worker_par::sift_worker_subject as *const (),
    worker_par::sift_worker_subject_db as *const (),
]);
