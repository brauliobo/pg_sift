use super::{SiftError, c_void};
use core::cell::UnsafeCell;
use sift_abi::handles::{SiftDirSnapshot, SiftMetaPageData, SiftMetaReads, SiftPageEdit, SiftXlog};
use sift_pg_base::abi::consts::{PGC_S_OVERRIDE, PGC_SUSET};
use sift_pg_base::pg::{externs as pg_externs, server as pg_server};
use sift_pg_sys::pg::ConditionVariable;
use sift_pg_sys::pg::{PreventCommandDuringRecovery, PreventCommandIfReadOnly, StartTransactionCommand};

use sift_pg_sys::pg::ConditionVariableSleep;
unsafe extern "C" {
    fn RelationTruncate(rel: *mut sift_abi::HostRel, nblocks: u32);
    fn CheckForSerializableConflictIn(
        relation: *mut sift_abi::HostRel,
        tid: *mut sift_abi::ffi::CItemPointerData,
        buffer: u32,
    );
    fn GetOldestNonRemovableTransactionId(rel: *mut sift_abi::HostRel) -> u32;
    fn pgstat_count_heap_insert(rel: *mut sift_abi::HostRel, n: i64);
    fn pgstat_count_heap_delete(rel: *mut sift_abi::HostRel);
    fn pgstat_count_heap_update(rel: *mut sift_abi::HostRel, hot_update: bool, newpage_update: bool);
    fn sift_cache_create_context(name: *const core::ffi::c_char) -> *mut sift_abi::HostMemCtx;
}
#[inline]
pub unsafe fn sift_table_pg_page_init(page: *mut core::ffi::c_char, kind: u16, generation: u64) {
    unsafe { crate::host::sift_page_init(page, i32::from(kind), generation) };
}
sift_pg_base::pg_try_status_fns! {
    pub sift_table_pg_wait_xact(in_relation: *mut sift_abi::HostRel, in_tid: *mut sift_abi::ffi::CItemPointerData, in_xid: u32, xltw_oper: i32) => sift_pg_sys::pg::XactLockTableWait(in_xid, in_relation.cast(), in_tid.cast(), sift_pg_sys::pg::XLTW_Oper(xltw_oper as u32));
}
pg_try! {
    edit_end(in_relation: *mut sift_abi::HostRel, pageedit: *mut SiftPageEdit, in_number: i32) => (crate::host::page().page_edit_end)(in_relation, pageedit, in_number);
    truncate(in_relation: *mut sift_abi::HostRel) => RelationTruncate(in_relation, 0);
    unlock_page(in_relation: *mut sift_abi::HostRel, in_block: u32, in_mode: i32) => pg_externs::UnlockPage(in_relation, in_block, in_mode);
    try_lock_page(in_relation: *mut sift_abi::HostRel, in_block: u32, in_mode: i32) -> bool => pg_externs::ConditionalLockPage(in_relation, in_block, in_mode);
    predicate_lock(in_relation: *mut sift_abi::HostRel, in_snapshot: *mut sift_abi::HostSnap) => pg_server::PredicateLockRelation(in_relation, in_snapshot);
    check_conflict(in_relation: *mut sift_abi::HostRel, in_tid: *mut sift_abi::ffi::CItemPointerData, in_block: u32) => CheckForSerializableConflictIn(in_relation, in_tid, in_block);
    current_xid() -> u32 => sift_pg_sys::pg::GetCurrentTransactionId();
    oldest_xid(in_relation: *mut sift_abi::HostRel) -> u32 => GetOldestNonRemovableTransactionId(in_relation);
    start_transaction() => StartTransactionCommand();
    set_config(in_str: *mut core::ffi::c_char, in_str2: *mut core::ffi::c_char) => pg_externs::SetConfigOption(in_str, in_str2, PGC_SUSET, PGC_S_OVERRIDE);
    count_insert(in_relation: *mut sift_abi::HostRel, pgstat_counter: i64) => pgstat_count_heap_insert(in_relation, pgstat_counter);
    count_delete(in_relation: *mut sift_abi::HostRel) => pgstat_count_heap_delete(in_relation);
    count_update(in_relation: *mut sift_abi::HostRel, in_bool: bool, in_bool2: bool) => pgstat_count_heap_update(in_relation, in_bool, in_bool2);
    cv_sleep(in_condition: &UnsafeCell<ConditionVariable>, in_number: u32) => ConditionVariableSleep(in_condition.get(), in_number);
    check_write(in_str: *mut core::ffi::c_char) => { PreventCommandIfReadOnly(in_str); PreventCommandDuringRecovery(in_str); };
    xid_in_snapshot(in_xid: u32, in_snapshot: *mut sift_abi::HostSnap) -> bool => sift_pg_sys::pg::XidInMVCCSnapshot(in_xid, in_snapshot.cast());
    xid_did_abort(in_xid: u32) -> bool => in_xid >= 3
        && !sift_pg_sys::pg::TransactionIdDidCommit(in_xid)
        && !sift_pg_sys::pg::TransactionIdIsInProgress(in_xid)
        && !sift_pg_sys::pg::TransactionIdDidCommit(in_xid);
    alloc_context(in_parent: *mut sift_abi::HostMemCtx, in_bool: bool) -> *mut sift_abi::HostMemCtx => {
        let parent = if in_parent.is_null() { pg_externs::CurrentMemoryContext } else { in_parent };
        let (init, max) = if in_bool { (8 * 1024, 8 * 1024 * 1024) } else { (1024, 8 * 1024) };
        sift_pg_sys::pg::AllocSetContextCreateInternal(parent.cast(), c"sift_table f1".as_ptr(), 0, init, max).cast()
    };
    lock_page(in_relation: *mut sift_abi::HostRel, in_block: u32, in_mode: i32) => sift_pg_sys::pg::LockPage(in_relation.cast(), in_block, in_mode);
    lock_tuple(in_relation: *mut sift_abi::HostRel, in_tid: *mut sift_abi::ffi::CItemPointerData, in_mode: i32) => sift_pg_sys::pg::LockTuple(in_relation.cast(), in_tid.cast(), in_mode);
    unlock_tuple(in_relation: *mut sift_abi::HostRel, in_tid: *mut sift_abi::ffi::CItemPointerData, in_mode: i32) => sift_pg_sys::pg::UnlockTuple(in_relation.cast(), in_tid.cast(), in_mode);
    wait_xact(in_relation: *mut sift_abi::HostRel, in_tid: *mut sift_abi::ffi::CItemPointerData, in_xid: u32, xltw_oper: i32) => sift_pg_sys::pg::XactLockTableWait(in_xid, in_relation.cast(), in_tid.cast(), sift_pg_sys::pg::XLTW_Oper(xltw_oper as u32));
    try_lock_relation(in_oid: u32, in_mode: i32) -> bool => sift_pg_sys::pg::ConditionalLockRelationOid(in_oid, in_mode);
    transaction_snapshot() -> *mut sift_abi::HostSnap => sift_pg_sys::pg::GetTransactionSnapshot().cast();
    register_snapshot(in_snapshot: *mut sift_abi::HostSnap) -> *mut sift_abi::HostSnap => sift_pg_sys::pg::RegisterSnapshot(in_snapshot.cast()).cast();
    cache_context() -> *mut sift_abi::HostMemCtx => sift_cache_create_context(c"sift cache table".as_ptr());
    check_acl(in_oid: u32, in_mask: u32) -> i32 => sift_pg_sys::pg::pg_class_aclcheck(in_oid, sift_pg_sys::pg::GetUserId(), u64::from(in_mask)).0 as i32;
    read_next(readstream: *mut sift_abi::HostReadStream) -> bool => {
        let buf = sift_pg_sys::pg::read_stream_next_buffer(readstream.cast(), core::ptr::null_mut());
        if buf != 0 { sift_pg_sys::pg::ReleaseBuffer(buf); }
        buf != 0
    };
}
sift_pg_base::pg_plain_fns! {
    pub safe window_context(in_parent: *mut sift_abi::HostMemCtx) -> Result<*mut sift_abi::HostMemCtx, SiftError> => { let mut out = core::ptr::null_mut(); sift_pg_base::guard::call_host(|eb| sift_pg_col::pg_prim::sift_cpg_mcxt_create(in_parent.as_ref(), c"sift_table f1 window".as_ptr(), false, &mut out, eb))?; Ok(out) };
    pub safe report_message(in_str: *mut core::ffi::c_char, in_str2: *mut core::ffi::c_char, in_str2b: *mut core::ffi::c_char, in_number: i32) -> Result<(), SiftError> => sift_pg_base::guard::call_host(|eb| sift_pg_col::pg_prim::sift_cpg_ereport_msg(in_number, in_str, in_str2, in_str2b, &mut *eb));
    pub safe log_maintenance(in_relation: *mut sift_abi::HostRel, in_str: *mut core::ffi::c_char, timestamptz: i64, in_amount: i64, in_amount2: i64) -> Result<(), SiftError> => sift_pg_base::guard::call_host(|eb| sift_pg_col::pg_prim::sift_cpg_log_maint(&*in_relation, in_str, timestamptz, in_amount2, in_amount, eb));
}
#[derive(Debug, Default)]
pub struct BufferPage {
    pub page: *mut c_void,
    pub block: u32,
}
#[inline]
pub fn buffer_page(in_buffer: i32) -> Result<BufferPage, SiftError> {
    // SAFETY: `in_buffer` is a valid pinned PG buffer.
    unsafe {
        Ok(BufferPage {
            page: sift_pg_sys::pg::BufferGetPage(in_buffer).cast(),
            block: sift_pg_sys::pg::BufferGetBlockNumber(in_buffer),
        })
    }
}
pg_try! {
    blocks(in_relation: *mut sift_abi::HostRel) -> u32 =>
        sift_pg_base::pg::server::RelationGetNumberOfBlocksInFork(in_relation, sift_pg_sys::pg_layout().main_forknum);
    commit_transaction() => sift_pg_sys::pg::CommitTransactionCommand();
    unregister_snapshot(in_snapshot: *mut sift_abi::HostSnap) => pg_externs::UnregisterSnapshot(in_snapshot);
}
#[derive(Debug, Default)]
pub struct CreateStorage {
    pub xmin: u32,
    pub oldest: u32,
}
const SIFT_TBL_REC_OVERHEAD: usize = 24 + core::mem::size_of::<u16>();
const SIFT_TBL_USABLE_PAGE: usize = sift_abi::SIFT_RS_BLCKSZ - 24;
pg_try! {
    edit_begin(pageedit: *mut SiftPageEdit, in_size: usize, in_buffer: i32) => (crate::host::page().page_edit_begin)(pageedit, in_buffer, in_size);
    edit_extra(pageedit: *mut SiftPageEdit, in_size: usize, in_size2: usize) => (crate::host::page().page_edit_extra)(pageedit, in_size, in_size2);
    xlog_start(in_relation: *mut sift_abi::HostRel, in_xlog: *mut SiftXlog) => {
        let x = in_xlog.cast::<crate::types::CSiftXlog>();
        *x = crate::types::CSiftXlog {
            index: in_relation,
            state: sift_pg_sys::pg::GenericXLogStart(in_relation.cast()).cast(),
            n: 0,
            buf: [0; 4],
            page: [core::ptr::null_mut(); 4],
            full: [false; 4],
        };
    };
    xlog_register(in_xlog: *mut SiftXlog, in_number: i32, in_buffer: i32) -> *mut core::ffi::c_char => {
        let x = &mut *in_xlog.cast::<crate::types::CSiftXlog>();
        let n = (x.n.max(0) as usize).min(x.buf.len());
        if let Some(i) = x.buf[..n].iter().position(|&b| b == in_buffer) {
            return x.page[i];
        }
        let page = sift_pg_sys::pg::GenericXLogRegisterBuffer(x.state.cast(), in_buffer, in_number);
        x.buf[n] = in_buffer;
        x.page[n] = page;
        x.full[n] = (in_number & (sift_pg_sys::pg::GENERIC_XLOG_FULL_IMAGE as i32)) != 0;
        x.n = (n + 1) as i32;
        page
    };
    create_storage(relfilelocator: *mut sift_abi::ffi::CRelFileLocator, in_kind: i8) -> CreateStorage => {
        let nl: sift_pg_sys::pg::RelFileLocator = *relfilelocator.cast();
        let sr = sift_pg_sys::pg::RelationCreateStorage(nl, in_kind as core::ffi::c_char, true);
        if (in_kind as u8) == (sift_pg_sys::pg::RELPERSISTENCE_UNLOGGED as u8) {
            sift_pg_sys::pg::smgrcreate(sr, sift_pg_sys::pg::ForkNumber::INIT_FORKNUM, false);
            sift_pg_sys::pg::log_smgrcreate(&nl, sift_pg_sys::pg::ForkNumber::INIT_FORKNUM);
        }
        sift_pg_sys::pg::smgrclose(sr);
        CreateStorage {
            xmin: sift_pg_sys::pg::RecentXmin,
            oldest: sift_pg_sys::pg::GetOldestMultiXactId(),
        }
    };
    copy_storage(in_relation: *mut sift_abi::HostRel, relfilelocator: *mut sift_abi::ffi::CRelFileLocator) => {
        let rel = in_relation.cast::<sift_pg_sys::pg::RelationData>();
        let nl: sift_pg_sys::pg::RelFileLocator = *relfilelocator.cast();
        let d = sift_pg_sys::pg::smgropen(nl, (*rel).rd_backend);
        let pers = (*(*rel).rd_rel).relpersistence;
        let _ = sift_pg_sys::pg::RelationCreateStorage(nl, pers, true);
        sift_pg_sys::pg::FlushRelationBuffers(rel);
        let src = sift_pg_sys::version::relation_get_smgr(rel);
        sift_pg_sys::pg::RelationCopyStorage(src, d, sift_pg_sys::pg::ForkNumber::MAIN_FORKNUM, pers);
        let mut fork = sift_pg_sys::pg::ForkNumber::MAIN_FORKNUM.0 + 1;
        while fork <= sift_pg_sys::pg::MAX_FORKNUM.0 {
            let f = sift_pg_sys::pg::ForkNumber(fork);
            if sift_pg_sys::pg::smgrexists(src, f) {
                sift_pg_sys::pg::smgrcreate(d, f, false);
                if pers == sift_pg_sys::pg::RELPERSISTENCE_PERMANENT
                    || (pers == sift_pg_sys::pg::RELPERSISTENCE_UNLOGGED
                        && f == sift_pg_sys::pg::ForkNumber::INIT_FORKNUM)
                {
                    sift_pg_sys::pg::log_smgrcreate(&nl, f);
                }
                sift_pg_sys::pg::RelationCopyStorage(src, d, f, pers);
            }
            fork += 1;
        }
        sift_pg_sys::pg::RelationDropStorage(rel);
        sift_pg_sys::pg::smgrclose(d);
    };
    estimate_size(
        in_relation: *mut sift_abi::HostRel,
        in_int32: *mut i32,
        blocknumber: *mut u32,
        in_double: *mut f64,
        in_double2: *mut f64,
    ) => sift_pg_sys::pg::table_block_relation_estimate_size(
        in_relation.cast(),
        in_int32,
        blocknumber,
        in_double,
        in_double2,
        SIFT_TBL_REC_OVERHEAD,
        SIFT_TBL_USABLE_PAGE,
    );
}
fn validate_xlog_page(
    blk: u32,
    before: Option<&[u8; sift_abi::SIFT_RS_BLCKSZ]>,
    after: &[u8; sift_abi::SIFT_RS_BLCKSZ],
) -> Result<(), SiftError> {
    use sift_host::page_guard::validate::{PageValidator, SiftPageValidator};
    match before {
        Some(before) => SiftPageValidator.validate_delta(sift_host::BlockNo(blk), before, after),
        None => SiftPageValidator.validate_page(sift_host::BlockNo(blk), after),
    }
}
#[inline]
pub fn xlog_finish(in_xlog: *mut SiftXlog) -> Result<(), SiftError> {
    unsafe extern "C" {
        static mut sift_xlog_pages_written: u64;
    }
    // SAFETY: `in_xlog` is an active `CSiftXlog` with `x.n` registered PG buffers and page images.
    unsafe {
        let x = &mut *in_xlog.cast::<crate::types::CSiftXlog>();
        let n = (x.n.max(0) as usize).min(x.buf.len());
        for i in 0..n {
            let after = &*x.page[i].cast::<[u8; sift_abi::SIFT_RS_BLCKSZ]>();
            let before = (!x.full[i]).then(|| &*sift_pg_sys::pg::BufferGetPage(x.buf[i]).cast());
            if let Err(err) = validate_xlog_page(sift_pg_sys::pg::BufferGetBlockNumber(x.buf[i]), before, after) {
                let _ = sift_pg_base::pg::pg_try_call(|| sift_pg_sys::pg::GenericXLogAbort(x.state.cast()));
                x.state = core::ptr::null_mut();
                return Err(err);
            }
        }
        sift_pg_base::pg::pg_try_call(|| {
            sift_pg_sys::pg::GenericXLogFinish(x.state.cast());
            sift_xlog_pages_written = sift_xlog_pages_written.wrapping_add(n as u64);
            x.state = core::ptr::null_mut();
        })
    }
}
#[inline]
pub fn cv_init(in_condition: &UnsafeCell<ConditionVariable>) -> Result<(), SiftError> {
    // SAFETY: `in_condition` points to a PG `ConditionVariable`.
    unsafe { pg_externs::ConditionVariableInit(in_condition.get()) };
    Ok(())
}
#[inline]
pub fn cv_prepare(in_condition: &UnsafeCell<ConditionVariable>) -> Result<(), SiftError> {
    // SAFETY: `in_condition` points to a PG `ConditionVariable`.
    unsafe { pg_externs::ConditionVariablePrepareToSleep(in_condition.get()) };
    Ok(())
}
#[inline]
pub fn cv_cancel() -> Result<(), SiftError> {
    // SAFETY: cancels any pending condition variable sleep on this backend.
    unsafe { sift_pg_sys::pg::ConditionVariableCancelSleep() };
    Ok(())
}
#[inline]
pub fn cv_broadcast(in_condition: &UnsafeCell<ConditionVariable>) -> Result<(), SiftError> {
    // SAFETY: `in_condition` points to a PG `ConditionVariable`.
    unsafe { pg_externs::ConditionVariableBroadcast(in_condition.get()) };
    Ok(())
}
pg_try! {
    vacuum_delay() => sift_pg_sys::pg::vacuum_delay_point_compat();
}
#[inline]
pub fn phase_wait(in_number: i32) -> Result<(), SiftError> {
    #[cfg(feature = "testing")]
    {
        sift_pg_base::pg::phase_test::test_phase_wait_id(in_number).map_err(SiftError::from)
    }
    #[cfg(not(feature = "testing"))]
    {
        let _ = in_number;
        Ok(())
    }
}
#[inline]
pub fn test_gate(in_number: i32) -> Result<(), SiftError> {
    #[cfg(feature = "testing")]
    {
        unsafe extern "C-unwind" {
            fn sift_test_hold(key: i64);
        }
        unsafe { sift_pg_base::pg::pg_try_call(|| sift_test_hold(i64::from(in_number))) }
    }
    #[cfg(not(feature = "testing"))]
    {
        let _ = in_number;
        Ok(())
    }
}
#[inline]
pub fn missing_relation(in_oid: u32) -> Result<(), SiftError> {
    Err(SiftError::host_sqlstate(
        sift_pg_sys::pg::ERRCODE_UNDEFINED_TABLE as u32,
        format!("relation with OID {in_oid} does not exist"),
    ))
}
#[derive(Debug, Default)]
pub struct MaintenanceLock {
    pub ok: bool,
    pub horizon: u64,
}
pg_try! {
    maintenance_lock(in_relation: *mut sift_abi::HostRel, in_bool: bool, in_xid: u32) -> MaintenanceLock => {
        let next = sift_pg_sys::pg::ReadNextFullTransactionId().value;
        let horizon = sift_pg_sys::pg::full_xid_from_allowable_at(next, in_xid);
        let ok = (crate::host::page().maint_lock)(in_relation, in_bool);
        MaintenanceLock { ok, horizon }
    };
    snapshot_conflict(in_relation: *mut sift_abi::HostRel, in_amount: u64) => {
        let mut h = in_amount;
        if (h as u32) <= 3 {
            h = h.wrapping_sub(3);
        } else {
            h = h.wrapping_sub(1);
        }
        (crate::host::page().wal_snapshot_conflict)(in_relation, h)
    };
}
#[inline]
pub fn vacuum_costs() -> Result<(), SiftError> {
    // SAFETY: updates PG vacuum cost balance.
    unsafe { sift_pg_sys::pg::VacuumUpdateCosts() };
    Ok(())
}
#[derive(Debug, Default)]
pub struct TupleStats {
    pub dead: f64,
    pub tuples: f64,
}
pg_try! {
    count_scan(in_relation: *mut sift_abi::HostRel) => sift_pg_sys::pg::pgstat_count_index_scan(in_relation.cast());
    tuple_stats(in_relation: *mut sift_abi::HostRel, in_oid: u32) -> TupleStats => {
        let tab = sift_pg_sys::pg::pgstat_fetch_stat_tabentry(in_oid);
        let dead = if tab.is_null() { 0.0 } else { ((*tab).dead_tuples as f64).max(0.0) };
        let tuples = f64::from((*(*in_relation.cast::<sift_pg_sys::pg::RelationData>()).rd_rel).reltuples);
        TupleStats { dead, tuples }
    };
    vacuum_deferred(in_amount: u64, in_number: i32) => crate::host::sift_vacuum_say_deferred(in_number, in_amount);
    update_relstats(
        in_relation: *mut sift_abi::HostRel,
        in_block: u32,
        in_count: f64,
        in_xid: u32,
        multixactid: u32,
        in_bool: bool,
    ) => sift_pg_sys::pg::vac_update_relstats_compat(in_relation.cast(), in_block, in_count, in_bool, in_xid, multixactid);
    report_vacuum(in_relation: *mut sift_abi::HostRel, in_count: f64, in_count2: f64, timestamptz: i64) => {
        sift_pg_sys::pg::pgstat_report_vacuum_compat(in_relation.cast(), in_count, in_count2, timestamptz)
    };
    worker_nap(in_number: i32) => crate::host::sift_worker_nap(i64::from(in_number));
    flush_reads(in_relation: *mut sift_abi::HostRel, metapagedata: *mut SiftMetaPageData, metareads: *mut SiftMetaReads) => {
        crate::host::sift_scans_note(in_relation, metapagedata.cast());
        crate::host::sift_reads_flush_scans(in_relation, metareads.cast());
    };
    tomb_entries(in_relation: *mut sift_abi::HostRel, siftdirsnapshot: *mut SiftDirSnapshot) -> u64 => {
        crate::host::sift_tomb_entries(in_relation, siftdirsnapshot.cast())
    };
}
