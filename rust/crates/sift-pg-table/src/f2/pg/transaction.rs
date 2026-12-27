use super::{SiftErrBuf, SiftError, SiftStatus, c_void};
unsafe extern "C" {
    pub fn sift_table_pg_buffer_page(
        in_buffer: i32,
        out_page: *mut *mut c_void,
        out_block: *mut u32,
    );
    #[link_name = "sift_pg_rel_nblocks"]
    pub fn sift_table_pg_blocks(
        in_relation: *mut sift_abi::HostRel,
        out_value: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_page_init(page: *mut c_void, kind: u16, generation: u64);
    pub fn sift_table_pg_edit_begin(
        pageedit: *mut c_void,
        in_size: usize,
        in_buffer: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_edit_end(
        in_relation: *mut sift_abi::HostRel,
        pageedit: *mut c_void,
        in_number: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_edit_extra(
        pageedit: *mut c_void,
        in_size: usize,
        in_size2: usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_xlog_start(
        in_relation: *mut sift_abi::HostRel,
        in_xlog: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_xlog_register(
        in_xlog: *mut c_void,
        in_number: i32,
        in_buffer: i32,
        out_value: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_xlog_finish(in_xlog: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_table_pg_xlog_abort(in_xlog: *mut c_void);
    pub fn sift_table_pg_create_storage(
        relfilelocator: *mut c_void,
        in_kind: i8,
        out_xmin: *mut u32,
        out_oldest: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_truncate(
        in_relation: *mut sift_abi::HostRel,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_copy_storage(
        in_relation: *mut sift_abi::HostRel,
        relfilelocator: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_estimate_size(
        in_relation: *mut sift_abi::HostRel,
        in_int32: *mut c_void,
        blocknumber: *mut c_void,
        in_double: *mut c_void,
        in_double2: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_read_next(
        readstream: *mut c_void,
        out_value: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_lock_page(
        in_relation: *mut sift_abi::HostRel,
        in_block: u32,
        in_mode: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_unlock_page(
        in_relation: *mut sift_abi::HostRel,
        in_block: u32,
        in_mode: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_try_lock_page(
        in_relation: *mut sift_abi::HostRel,
        in_block: u32,
        in_mode: i32,
        out_value: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_lock_tuple(
        in_relation: *mut sift_abi::HostRel,
        in_tid: *mut c_void,
        in_mode: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_unlock_tuple(
        in_relation: *mut sift_abi::HostRel,
        in_tid: *mut c_void,
        in_mode: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_wait_xact(
        in_relation: *mut sift_abi::HostRel,
        in_tid: *mut c_void,
        in_xid: u32,
        xltw_oper: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_try_lock_relation(
        in_oid: u32,
        in_mode: i32,
        out_value: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_predicate_lock(
        in_relation: *mut sift_abi::HostRel,
        in_snapshot: *mut sift_abi::HostSnap,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_check_conflict(
        in_relation: *mut sift_abi::HostRel,
        in_tid: *mut c_void,
        in_block: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_current_xid(out_value: *mut u32, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_table_pg_oldest_xid(
        in_relation: *mut sift_abi::HostRel,
        out_value: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_start_transaction(err: *mut SiftErrBuf) -> SiftStatus;
    #[link_name = "sift_pg_commit_transaction"]
    pub fn sift_table_pg_commit_transaction(err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_table_pg_set_config(
        in_str: *mut c_void,
        in_str2: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_count_insert(
        in_relation: *mut sift_abi::HostRel,
        pgstat_counter: i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_count_delete(
        in_relation: *mut sift_abi::HostRel,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_count_update(
        in_relation: *mut sift_abi::HostRel,
        in_bool: bool,
        in_bool2: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_transaction_snapshot(
        out_value: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_register_snapshot(
        in_snapshot: *mut sift_abi::HostSnap,
        out_value: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    #[link_name = "sift_pg_unregister_snapshot"]
    pub fn sift_table_pg_unregister_snapshot(
        in_snapshot: *mut sift_abi::HostSnap,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_cv_init(in_condition: *mut c_void);
    pub fn sift_table_pg_cv_prepare(in_condition: *mut c_void);
    pub fn sift_table_pg_cv_sleep(
        in_condition: *mut c_void,
        in_number: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_cv_cancel();
    pub fn sift_table_pg_cv_broadcast(in_condition: *mut c_void);
    pub fn sift_table_pg_alloc_context(
        in_parent: *mut c_void,
        in_bool: bool,
        out_value: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_window_context(
        in_parent: *mut c_void,
        out_value: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_vacuum_delay(err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_table_pg_update_relstats(
        in_relation: *mut sift_abi::HostRel,
        in_block: u32,
        in_count: f64,
        in_xid: u32,
        multixactid: u32,
        in_bool: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_report_vacuum(
        in_relation: *mut sift_abi::HostRel,
        in_count: f64,
        in_count2: f64,
        timestamptz: i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_phase_wait(in_number: i32, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_table_pg_test_gate(in_number: i32, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_table_pg_maintenance_lock(
        in_relation: *mut sift_abi::HostRel,
        in_bool: bool,
        in_xid: u32,
        out_ok: *mut bool,
        out_horizon: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_snapshot_conflict(
        in_relation: *mut sift_abi::HostRel,
        in_amount: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_cache_context(
        out_value: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_check_write(in_str: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_table_pg_check_acl(
        in_oid: u32,
        in_mask: u32,
        out_value: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_missing_relation(in_oid: u32, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_table_pg_report_message(
        in_str: *mut c_void,
        in_str2: *mut c_void,
        in_str2b: *mut c_void,
        in_number: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_vacuum_costs();
    pub fn sift_table_pg_worker_nap(in_number: i32, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_table_pg_log_maintenance(
        in_relation: *mut sift_abi::HostRel,
        in_str: *mut c_void,
        timestamptz: i64,
        in_amount: i64,
        in_amount2: i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_flush_reads(
        in_relation: *mut sift_abi::HostRel,
        metapagedata: *mut c_void,
        metareads: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_count_scan(
        in_relation: *mut sift_abi::HostRel,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_tuple_stats(
        in_relation: *mut sift_abi::HostRel,
        in_oid: u32,
        out_dead: *mut f64,
        out_tuples: *mut f64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_vacuum_deferred(
        in_amount: u64,
        in_number: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_tomb_entries(
        in_relation: *mut sift_abi::HostRel,
        siftdirsnapshot: *mut c_void,
        out_value: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
#[derive(Debug, Default)]
pub struct BufferPage {
    pub page: *mut c_void,
    pub block: u32,
}
#[inline]
pub fn buffer_page(in_buffer: i32) -> Result<BufferPage, SiftError> {
    let mut output: BufferPage = Default::default();
    unsafe { sift_table_pg_buffer_page(in_buffer, &mut output.page, &mut output.block) };
    Ok(output)
}
pg_call!(blocks(in_relation: *mut sift_abi::HostRel) -> u32 => sift_table_pg_blocks);
pg_call!(edit_begin(pageedit: *mut c_void, in_size: usize, in_buffer: i32) => sift_table_pg_edit_begin);
pg_call!(edit_end(in_relation: *mut sift_abi::HostRel, pageedit: *mut c_void, in_number: i32) => sift_table_pg_edit_end);
pg_call!(edit_extra(pageedit: *mut c_void, in_size: usize, in_size2: usize) => sift_table_pg_edit_extra);
pg_call!(xlog_start(in_relation: *mut sift_abi::HostRel, in_xlog: *mut c_void) => sift_table_pg_xlog_start);
pg_call!(xlog_register(
    in_xlog: *mut c_void,
    in_number: i32,
    in_buffer: i32
) -> *mut c_void => sift_table_pg_xlog_register);
pg_call!(xlog_finish(in_xlog: *mut c_void) => sift_table_pg_xlog_finish);
#[inline]
pub fn xlog_abort(in_xlog: *mut c_void) -> Result<(), SiftError> {
    unsafe { sift_table_pg_xlog_abort(in_xlog) };
    Ok(())
}
pg_call!(create_storage(
    relfilelocator: *mut c_void,
    in_kind: i8
) -> CreateStorage { xmin: u32, oldest: u32 } => sift_table_pg_create_storage);
pg_call!(truncate(in_relation: *mut sift_abi::HostRel) => sift_table_pg_truncate);
pg_call!(copy_storage(in_relation: *mut sift_abi::HostRel, relfilelocator: *mut c_void) => sift_table_pg_copy_storage);
pg_call!(estimate_size(
    in_relation: *mut sift_abi::HostRel,
    in_int32: *mut c_void,
    blocknumber: *mut c_void,
    in_double: *mut c_void,
    in_double2: *mut c_void
) => sift_table_pg_estimate_size);
pg_call!(read_next(readstream: *mut c_void) -> bool => sift_table_pg_read_next);
pg_call!(lock_page(in_relation: *mut sift_abi::HostRel, in_block: u32, in_mode: i32) => sift_table_pg_lock_page);
pg_call!(unlock_page(in_relation: *mut sift_abi::HostRel, in_block: u32, in_mode: i32) => sift_table_pg_unlock_page);
pg_call!(try_lock_page(
    in_relation: *mut sift_abi::HostRel,
    in_block: u32,
    in_mode: i32
) -> bool => sift_table_pg_try_lock_page);
pg_call!(lock_tuple(in_relation: *mut sift_abi::HostRel, in_tid: *mut c_void, in_mode: i32) => sift_table_pg_lock_tuple);
pg_call!(unlock_tuple(
    in_relation: *mut sift_abi::HostRel,
    in_tid: *mut c_void,
    in_mode: i32
) => sift_table_pg_unlock_tuple);
pg_call!(wait_xact(
    in_relation: *mut sift_abi::HostRel,
    in_tid: *mut c_void,
    in_xid: u32,
    xltw_oper: i32
) => sift_table_pg_wait_xact);
pg_call!(try_lock_relation(in_oid: u32, in_mode: i32) -> bool => sift_table_pg_try_lock_relation);
pg_call!(predicate_lock(in_relation: *mut sift_abi::HostRel, in_snapshot: *mut sift_abi::HostSnap) => sift_table_pg_predicate_lock);
pg_call!(check_conflict(
    in_relation: *mut sift_abi::HostRel,
    in_tid: *mut c_void,
    in_block: u32
) => sift_table_pg_check_conflict);
pg_call!(current_xid() -> u32 => sift_table_pg_current_xid);
pg_call!(oldest_xid(in_relation: *mut sift_abi::HostRel) -> u32 => sift_table_pg_oldest_xid);
pg_call!(start_transaction() => sift_table_pg_start_transaction);
pg_call!(commit_transaction() => sift_table_pg_commit_transaction);
pg_call!(set_config(in_str: *mut c_void, in_str2: *mut c_void) => sift_table_pg_set_config);
pg_call!(count_insert(in_relation: *mut sift_abi::HostRel, pgstat_counter: i64) => sift_table_pg_count_insert);
pg_call!(count_delete(in_relation: *mut sift_abi::HostRel) => sift_table_pg_count_delete);
pg_call!(count_update(in_relation: *mut sift_abi::HostRel, in_bool: bool, in_bool2: bool) => sift_table_pg_count_update);
pg_call!(transaction_snapshot() -> *mut c_void => sift_table_pg_transaction_snapshot);
pg_call!(register_snapshot(in_snapshot: *mut sift_abi::HostSnap) -> *mut c_void => sift_table_pg_register_snapshot);
pg_call!(unregister_snapshot(in_snapshot: *mut sift_abi::HostSnap) => sift_table_pg_unregister_snapshot);
#[inline]
pub fn cv_init(in_condition: *mut c_void) -> Result<(), SiftError> {
    unsafe { sift_table_pg_cv_init(in_condition) };
    Ok(())
}
#[inline]
pub fn cv_prepare(in_condition: *mut c_void) -> Result<(), SiftError> {
    unsafe { sift_table_pg_cv_prepare(in_condition) };
    Ok(())
}
pg_call!(cv_sleep(in_condition: *mut c_void, in_number: u32) => sift_table_pg_cv_sleep);
#[inline]
pub fn cv_cancel() -> Result<(), SiftError> {
    unsafe { sift_table_pg_cv_cancel() };
    Ok(())
}
#[inline]
pub fn cv_broadcast(in_condition: *mut c_void) -> Result<(), SiftError> {
    unsafe { sift_table_pg_cv_broadcast(in_condition) };
    Ok(())
}
pg_call!(alloc_context(in_parent: *mut c_void, in_bool: bool) -> *mut c_void => sift_table_pg_alloc_context);
pg_call!(window_context(in_parent: *mut c_void) -> *mut c_void => sift_table_pg_window_context);
pg_call!(vacuum_delay() => sift_table_pg_vacuum_delay);
pg_call!(update_relstats(
    in_relation: *mut sift_abi::HostRel,
    in_block: u32,
    in_count: f64,
    in_xid: u32,
    multixactid: u32,
    in_bool: bool
) => sift_table_pg_update_relstats);
pg_call!(report_vacuum(
    in_relation: *mut sift_abi::HostRel,
    in_count: f64,
    in_count2: f64,
    timestamptz: i64
) => sift_table_pg_report_vacuum);
pg_call!(phase_wait(in_number: i32) => sift_table_pg_phase_wait);
pg_call!(test_gate(in_number: i32) => sift_table_pg_test_gate);
pg_call!(maintenance_lock(
    in_relation: *mut sift_abi::HostRel,
    in_bool: bool,
    in_xid: u32
) -> MaintenanceLock { ok: bool, horizon: u64 } => sift_table_pg_maintenance_lock);
pg_call!(snapshot_conflict(in_relation: *mut sift_abi::HostRel, in_amount: u64) => sift_table_pg_snapshot_conflict);
pg_call!(cache_context() -> *mut c_void => sift_table_pg_cache_context);
pg_call!(check_write(in_str: *mut c_void) => sift_table_pg_check_write);
pg_call!(check_acl(in_oid: u32, in_mask: u32) -> i32 => sift_table_pg_check_acl);
pg_call!(missing_relation(in_oid: u32) => sift_table_pg_missing_relation);
pg_call!(report_message(
    in_str: *mut c_void,
    in_str2: *mut c_void,
    in_str2b: *mut c_void,
    in_number: i32
) => sift_table_pg_report_message);
#[inline]
pub fn vacuum_costs() -> Result<(), SiftError> {
    unsafe { sift_table_pg_vacuum_costs() };
    Ok(())
}
pg_call!(worker_nap(in_number: i32) => sift_table_pg_worker_nap);
pg_call!(log_maintenance(
    in_relation: *mut sift_abi::HostRel,
    in_str: *mut c_void,
    timestamptz: i64,
    in_amount: i64,
    in_amount2: i64
) => sift_table_pg_log_maintenance);
pg_call!(flush_reads(
    in_relation: *mut sift_abi::HostRel,
    metapagedata: *mut c_void,
    metareads: *mut c_void
) => sift_table_pg_flush_reads);
pg_call!(count_scan(in_relation: *mut sift_abi::HostRel) => sift_table_pg_count_scan);
pg_call!(tuple_stats(
    in_relation: *mut sift_abi::HostRel,
    in_oid: u32
) -> TupleStats { dead: f64, tuples: f64 } => sift_table_pg_tuple_stats);
pg_call!(vacuum_deferred(in_amount: u64, in_number: i32) => sift_table_pg_vacuum_deferred);
pg_call!(tomb_entries(
    in_relation: *mut sift_abi::HostRel,
    siftdirsnapshot: *mut c_void
) -> u64 => sift_table_pg_tomb_entries);
