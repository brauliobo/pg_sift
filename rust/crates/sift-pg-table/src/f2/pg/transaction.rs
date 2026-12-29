use super::{SiftErrBuf, SiftError, SiftStatus, c_void};
use core::ffi::c_char;
use sift_abi::handles::{
    ConditionVariable, SiftDirSnapshot, SiftMetaPageData, SiftMetaReads, SiftPageEdit, SiftXlog,
};
use sift_pg_base::abi::consts::{PGC_S_OVERRIDE, PGC_SUSET};
use sift_pg_base::pg::{externs as pg_externs, server as pg_server};

unsafe extern "C" {
    fn RelationTruncate(rel: *mut sift_abi::HostRel, nblocks: u32);
    fn CheckForSerializableConflictIn(
        relation: *mut sift_abi::HostRel,
        tid: *mut sift_abi::ffi::CItemPointerData,
        buffer: u32,
    );
    fn GetOldestNonRemovableTransactionId(rel: *mut sift_abi::HostRel) -> u32;
    fn StartTransactionCommand();
    fn pgstat_count_heap_insert(rel: *mut sift_abi::HostRel, n: i64);
    fn pgstat_count_heap_delete(rel: *mut sift_abi::HostRel);
    fn pgstat_count_heap_update(
        rel: *mut sift_abi::HostRel,
        hot_update: bool,
        newpage_update: bool,
    );
    fn ConditionVariableSleep(cv: *mut ConditionVariable, wait_event_info: u32);
    fn PreventCommandIfReadOnly(cmdname: *const c_char);
    fn PreventCommandDuringRecovery(cmdname: *const c_char);
}

sift_pg_base::pg_extern! {
    pub fn sift_table_pg_buffer_page(in_buffer: i32, out_page: *mut *mut core::ffi::c_char, out_block: *mut u32);
    pub fn sift_table_pg_page_init(page: *mut core::ffi::c_char, kind: u16, generation: u64);
    pub fn sift_table_pg_xlog_abort(in_xlog: *mut SiftXlog);
    pub fn sift_table_pg_vacuum_costs();
}
sift_pg_base::pg_status! {
    #[link_name = "sift_pg_rel_nblocks"]
    pub fn sift_table_pg_blocks(in_relation: *mut sift_abi::HostRel, out_value: *mut u32);
    pub fn sift_table_pg_edit_begin(pageedit: *mut SiftPageEdit, in_size: usize, in_buffer: i32);
    pub fn sift_table_pg_edit_extra(pageedit: *mut SiftPageEdit, in_size: usize, in_size2: usize);
    pub fn sift_table_pg_xlog_start(in_relation: *mut sift_abi::HostRel, in_xlog: *mut SiftXlog);
    pub fn sift_table_pg_xlog_register(in_xlog: *mut SiftXlog, in_number: i32, in_buffer: i32, out_value: *mut *mut core::ffi::c_char);
    pub fn sift_table_pg_xlog_finish(in_xlog: *mut SiftXlog);
    pub fn sift_table_pg_create_storage(relfilelocator: *mut sift_abi::ffi::CRelFileLocator, in_kind: i8, out_xmin: *mut u32, out_oldest: *mut u32);
    pub fn sift_table_pg_copy_storage(in_relation: *mut sift_abi::HostRel, relfilelocator: *mut sift_abi::ffi::CRelFileLocator);
    pub fn sift_table_pg_estimate_size(in_relation: *mut sift_abi::HostRel, in_int32: *mut i32, blocknumber: *mut u32, in_double: *mut f64, in_double2: *mut f64);
    pub fn sift_table_pg_read_next(readstream: *mut sift_abi::HostReadStream, out_value: *mut bool);
    pub fn sift_table_pg_lock_page(in_relation: *mut sift_abi::HostRel, in_block: u32, in_mode: i32);
    pub fn sift_table_pg_lock_tuple(in_relation: *mut sift_abi::HostRel, in_tid: *mut sift_abi::ffi::CItemPointerData, in_mode: i32);
    pub fn sift_table_pg_unlock_tuple(in_relation: *mut sift_abi::HostRel, in_tid: *mut sift_abi::ffi::CItemPointerData, in_mode: i32);
    pub fn sift_table_pg_wait_xact(in_relation: *mut sift_abi::HostRel, in_tid: *mut sift_abi::ffi::CItemPointerData, in_xid: u32, xltw_oper: i32);
    pub fn sift_table_pg_try_lock_relation(in_oid: u32, in_mode: i32, out_value: *mut bool);
    #[link_name = "sift_pg_commit_transaction"]
    pub fn sift_table_pg_commit_transaction();
    pub fn sift_table_pg_transaction_snapshot(out_value: *mut *mut sift_abi::HostSnap);
    pub fn sift_table_pg_register_snapshot(in_snapshot: *mut sift_abi::HostSnap, out_value: *mut *mut sift_abi::HostSnap);
    #[link_name = "sift_pg_unregister_snapshot"]
    pub fn sift_table_pg_unregister_snapshot(in_snapshot: *mut sift_abi::HostSnap);
    pub fn sift_table_pg_window_context(in_parent: *mut sift_abi::HostMemCtx, out_value: *mut *mut sift_abi::HostMemCtx);
    pub fn sift_table_pg_vacuum_delay();
    pub fn sift_table_pg_update_relstats(in_relation: *mut sift_abi::HostRel, in_block: u32, in_count: f64, in_xid: u32, multixactid: u32, in_bool: bool);
    pub fn sift_table_pg_report_vacuum(in_relation: *mut sift_abi::HostRel, in_count: f64, in_count2: f64, timestamptz: i64);
    pub fn sift_table_pg_phase_wait(in_number: i32);
    pub fn sift_table_pg_test_gate(in_number: i32);
    pub fn sift_table_pg_maintenance_lock(in_relation: *mut sift_abi::HostRel, in_bool: bool, in_xid: u32, out_ok: *mut bool, out_horizon: *mut u64);
    pub fn sift_table_pg_snapshot_conflict(in_relation: *mut sift_abi::HostRel, in_amount: u64);
    pub fn sift_table_pg_cache_context(out_value: *mut *mut sift_abi::HostMemCtx);
    pub fn sift_table_pg_check_acl(in_oid: u32, in_mask: u32, out_value: *mut i32);
    pub fn sift_table_pg_missing_relation(in_oid: u32);
    pub fn sift_table_pg_report_message(in_str: *mut core::ffi::c_char, in_str2: *mut core::ffi::c_char, in_str2b: *mut core::ffi::c_char, in_number: i32);
    pub fn sift_table_pg_worker_nap(in_number: i32);
    pub fn sift_table_pg_log_maintenance(in_relation: *mut sift_abi::HostRel, in_str: *mut core::ffi::c_char, timestamptz: i64, in_amount: i64, in_amount2: i64);
    pub fn sift_table_pg_flush_reads(in_relation: *mut sift_abi::HostRel, metapagedata: *mut SiftMetaPageData, metareads: *mut SiftMetaReads);
    pub fn sift_table_pg_count_scan(in_relation: *mut sift_abi::HostRel);
    pub fn sift_table_pg_tuple_stats(in_relation: *mut sift_abi::HostRel, in_oid: u32, out_dead: *mut f64, out_tuples: *mut f64);
    pub fn sift_table_pg_vacuum_deferred(in_amount: u64, in_number: i32);
    pub fn sift_table_pg_tomb_entries(in_relation: *mut sift_abi::HostRel, siftdirsnapshot: *mut SiftDirSnapshot, out_value: *mut u64);
}
pg_try! {
    edit_end(in_relation: *mut sift_abi::HostRel, pageedit: *mut SiftPageEdit, in_number: i32) => pg_server::sift_page_edit_end(in_relation, pageedit, in_number);
    truncate(in_relation: *mut sift_abi::HostRel) => RelationTruncate(in_relation, 0);
    unlock_page(in_relation: *mut sift_abi::HostRel, in_block: u32, in_mode: i32) => pg_externs::UnlockPage(in_relation, in_block, in_mode);
    try_lock_page(in_relation: *mut sift_abi::HostRel, in_block: u32, in_mode: i32) -> bool => pg_externs::ConditionalLockPage(in_relation, in_block, in_mode);
    predicate_lock(in_relation: *mut sift_abi::HostRel, in_snapshot: *mut sift_abi::HostSnap) => pg_server::PredicateLockRelation(in_relation, in_snapshot);
    check_conflict(in_relation: *mut sift_abi::HostRel, in_tid: *mut sift_abi::ffi::CItemPointerData, in_block: u32) => CheckForSerializableConflictIn(in_relation, in_tid, in_block);
    current_xid() -> u32 => pg_externs::GetCurrentTransactionId();
    oldest_xid(in_relation: *mut sift_abi::HostRel) -> u32 => GetOldestNonRemovableTransactionId(in_relation);
    start_transaction() => StartTransactionCommand();
    set_config(in_str: *mut core::ffi::c_char, in_str2: *mut core::ffi::c_char) => pg_externs::SetConfigOption(in_str, in_str2, PGC_SUSET, PGC_S_OVERRIDE);
    count_insert(in_relation: *mut sift_abi::HostRel, pgstat_counter: i64) => pgstat_count_heap_insert(in_relation, pgstat_counter);
    count_delete(in_relation: *mut sift_abi::HostRel) => pgstat_count_heap_delete(in_relation);
    count_update(in_relation: *mut sift_abi::HostRel, in_bool: bool, in_bool2: bool) => pgstat_count_heap_update(in_relation, in_bool, in_bool2);
    cv_sleep(in_condition: *mut ConditionVariable, in_number: u32) => ConditionVariableSleep(in_condition, in_number);
    check_write(in_str: *mut core::ffi::c_char) => { PreventCommandIfReadOnly(in_str); PreventCommandDuringRecovery(in_str); };
    alloc_context(in_parent: *mut sift_abi::HostMemCtx, in_bool: bool) -> *mut sift_abi::HostMemCtx => {
        let parent = if in_parent.is_null() { pg_externs::CurrentMemoryContext } else { in_parent };
        let (init, max) = if in_bool { (8 * 1024, 8 * 1024 * 1024) } else { (1024, 8 * 1024) };
        pg_server::AllocSetContextCreateInternal(parent, c"sift_table f1".as_ptr(), 0, init, max)
    };
}
#[derive(Debug, Default)]
pub struct BufferPage {
    pub page: *mut c_void,
    pub block: u32,
}
#[inline]
pub fn buffer_page(in_buffer: i32) -> Result<BufferPage, SiftError> {
    let mut output: BufferPage = Default::default();
    // SAFETY: `sift_table_pg_buffer_page` initializes `output.page` and `output.block`.
    unsafe {
        sift_table_pg_buffer_page(in_buffer, (&raw mut output.page).cast(), &mut output.block)
    };
    Ok(output)
}
pg_call!(blocks(in_relation: *mut sift_abi::HostRel) -> u32 => sift_table_pg_blocks);
pg_call!(edit_begin(pageedit: *mut SiftPageEdit, in_size: usize, in_buffer: i32) => sift_table_pg_edit_begin);
pg_call!(edit_extra(pageedit: *mut SiftPageEdit, in_size: usize, in_size2: usize) => sift_table_pg_edit_extra);
pg_call!(xlog_start(in_relation: *mut sift_abi::HostRel, in_xlog: *mut SiftXlog) => sift_table_pg_xlog_start);
pg_call!(xlog_register(
    in_xlog: *mut SiftXlog,
    in_number: i32,
    in_buffer: i32
) -> *mut core::ffi::c_char => sift_table_pg_xlog_register);
pg_call!(xlog_finish(in_xlog: *mut SiftXlog) => sift_table_pg_xlog_finish);
#[inline]
pub fn xlog_abort(in_xlog: *mut c_void) -> Result<(), SiftError> {
    // SAFETY: `in_xlog` is a valid `SiftXlog` pointer.
    unsafe { sift_table_pg_xlog_abort(in_xlog.cast()) };
    Ok(())
}
pg_call!(create_storage(
    relfilelocator: *mut sift_abi::ffi::CRelFileLocator,
    in_kind: i8
) -> CreateStorage { xmin: u32, oldest: u32 } => sift_table_pg_create_storage);
pg_call!(copy_storage(in_relation: *mut sift_abi::HostRel, relfilelocator: *mut sift_abi::ffi::CRelFileLocator) => sift_table_pg_copy_storage);
pg_call!(estimate_size(
    in_relation: *mut sift_abi::HostRel,
    in_int32: *mut i32,
    blocknumber: *mut u32,
    in_double: *mut f64,
    in_double2: *mut f64
) => sift_table_pg_estimate_size);
pg_call!(read_next(readstream: *mut sift_abi::HostReadStream) -> bool => sift_table_pg_read_next);
pg_call!(lock_page(in_relation: *mut sift_abi::HostRel, in_block: u32, in_mode: i32) => sift_table_pg_lock_page);
pg_call!(lock_tuple(in_relation: *mut sift_abi::HostRel, in_tid: *mut sift_abi::ffi::CItemPointerData, in_mode: i32) => sift_table_pg_lock_tuple);
pg_call!(unlock_tuple(in_relation: *mut sift_abi::HostRel, in_tid: *mut sift_abi::ffi::CItemPointerData, in_mode: i32) => sift_table_pg_unlock_tuple);
pg_call!(wait_xact(in_relation: *mut sift_abi::HostRel, in_tid: *mut sift_abi::ffi::CItemPointerData, in_xid: u32, xltw_oper: i32) => sift_table_pg_wait_xact);
pg_call!(try_lock_relation(in_oid: u32, in_mode: i32) -> bool => sift_table_pg_try_lock_relation);
pg_call!(commit_transaction() => sift_table_pg_commit_transaction);
pg_call!(transaction_snapshot() -> *mut sift_abi::HostSnap => sift_table_pg_transaction_snapshot);
pg_call!(register_snapshot(in_snapshot: *mut sift_abi::HostSnap) -> *mut sift_abi::HostSnap => sift_table_pg_register_snapshot);
pg_call!(unregister_snapshot(in_snapshot: *mut sift_abi::HostSnap) => sift_table_pg_unregister_snapshot);
#[inline]
pub fn cv_init(in_condition: *mut c_void) -> Result<(), SiftError> {
    // SAFETY: `in_condition` points to a PG `ConditionVariable`.
    unsafe { pg_externs::ConditionVariableInit(in_condition.cast()) };
    Ok(())
}
#[inline]
pub fn cv_prepare(in_condition: *mut c_void) -> Result<(), SiftError> {
    // SAFETY: `in_condition` points to a PG `ConditionVariable`.
    unsafe { pg_externs::ConditionVariablePrepareToSleep(in_condition.cast()) };
    Ok(())
}
#[inline]
pub fn cv_cancel() -> Result<(), SiftError> {
    // SAFETY: cancels any pending condition variable sleep on this backend.
    unsafe { pg_externs::ConditionVariableCancelSleep() };
    Ok(())
}
#[inline]
pub fn cv_broadcast(in_condition: *mut c_void) -> Result<(), SiftError> {
    // SAFETY: `in_condition` points to a PG `ConditionVariable`.
    unsafe { pg_externs::ConditionVariableBroadcast(in_condition.cast()) };
    Ok(())
}
pg_call!(window_context(in_parent: *mut sift_abi::HostMemCtx) -> *mut sift_abi::HostMemCtx => sift_table_pg_window_context);
pg_call!(vacuum_delay() => sift_table_pg_vacuum_delay);
pg_call!(phase_wait(in_number: i32) => sift_table_pg_phase_wait);
pg_call!(test_gate(in_number: i32) => sift_table_pg_test_gate);
pg_call!(maintenance_lock(
    in_relation: *mut sift_abi::HostRel,
    in_bool: bool,
    in_xid: u32
) -> MaintenanceLock { ok: bool, horizon: u64 } => sift_table_pg_maintenance_lock);
pg_call!(snapshot_conflict(in_relation: *mut sift_abi::HostRel, in_amount: u64) => sift_table_pg_snapshot_conflict);
pg_call!(cache_context() -> *mut sift_abi::HostMemCtx => sift_table_pg_cache_context);
pg_call!(check_acl(in_oid: u32, in_mask: u32) -> i32 => sift_table_pg_check_acl);
pg_call!(report_message(
    in_str: *mut core::ffi::c_char,
    in_str2: *mut core::ffi::c_char,
    in_str2b: *mut core::ffi::c_char,
    in_number: i32
) => sift_table_pg_report_message);
#[inline]
pub fn vacuum_costs() -> Result<(), SiftError> {
    // SAFETY: updates PG vacuum cost balance.
    unsafe { sift_table_pg_vacuum_costs() };
    Ok(())
}
pg_call!(log_maintenance(
    in_relation: *mut sift_abi::HostRel,
    in_str: *mut core::ffi::c_char,
    timestamptz: i64,
    in_amount: i64,
    in_amount2: i64
) => sift_table_pg_log_maintenance);
pg_call!(count_scan(in_relation: *mut sift_abi::HostRel) => sift_table_pg_count_scan);
pg_call!(tuple_stats(
    in_relation: *mut sift_abi::HostRel,
    in_oid: u32
) -> TupleStats { dead: f64, tuples: f64 } => sift_table_pg_tuple_stats);
pg_call!(vacuum_deferred(in_amount: u64, in_number: i32) => sift_table_pg_vacuum_deferred);
pg_call!(update_relstats(in_relation: *mut sift_abi::HostRel, in_block: u32, in_count: f64, in_xid: u32, multixactid: u32, in_bool: bool) => sift_table_pg_update_relstats);
pg_call!(report_vacuum(in_relation: *mut sift_abi::HostRel, in_count: f64, in_count2: f64, timestamptz: i64) => sift_table_pg_report_vacuum);
pg_call!(missing_relation(in_oid: u32) => sift_table_pg_missing_relation);
pg_call!(worker_nap(in_number: i32) => sift_table_pg_worker_nap);
pg_call!(flush_reads(in_relation: *mut sift_abi::HostRel, metapagedata: *mut SiftMetaPageData, metareads: *mut SiftMetaReads) => sift_table_pg_flush_reads);
pg_call!(tomb_entries(in_relation: *mut sift_abi::HostRel, siftdirsnapshot: *mut SiftDirSnapshot) -> u64 => sift_table_pg_tomb_entries);
