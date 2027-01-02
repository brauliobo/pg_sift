//! Table PG leaf helpers ported from `postgres/am/table/dml.c` (lines 517–739).

use core::ffi::{c_char, c_int, c_long, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, HostSnap, PgList};
use sift_host::SiftError;
use sift_pg_base::backend_cell::PgBackendRaw;
use sift_pg_base::guard::{copy_opt, cstr_or_empty};
use sift_pg_sys::pg as pg_sys;

pub const SIFT_TBL_RMGR_ID: u8 = 152;
pub const SIFT_TBL_LEGACY_RMGR_ID: u8 = 128;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct SiftTblChange {
    rlocator: pg_sys::RelFileLocator,
    newlen: u32,
    oldlen: u32,
}
const _: () = assert!(size_of::<SiftTblChange>() == 20);

#[repr(C)]
struct IndexHeapLock {
    oid: u32,
    lock: i32,
}

#[repr(C)]
pub(crate) struct DropIndexSessionC {
    pub(crate) heap: pg_sys::LockRelId,
    pub(crate) index: pg_sys::LockRelId,
    pub(crate) changed: *mut pg_sys::List,
}

#[repr(C)]
pub(crate) struct BuildSnapshotC {
    pub(crate) cx: pg_sys::MemoryContext,
    pub(crate) cleanup: pg_sys::MemoryContextCallback,
    pub(crate) blocks: u64,
    pub(crate) scans: u64,
    pub(crate) snapshot: *mut HostSnap,
}

#[repr(C)]
struct SiftOwnerSqlC {
    sql: *const c_char,
    nargs: c_int,
    types: *const u32,
    values: *const usize,
    nulls: *const c_char,
    read_only: bool,
    limit: c_long,
    expect: c_int,
    rows: Option<unsafe extern "C-unwind" fn(*mut c_void)>,
    out: *mut c_void,
}

type RebindPushCb = unsafe extern "C" fn(*mut c_void, u32, u32, u32, *const u8);
type OidPushCb = unsafe extern "C" fn(*mut c_void, u32);

#[repr(C)]
struct RebindEmitArg {
    cb: RebindPushCb,
    arg: *mut c_void,
}

static VAL_BUILDS_CX: PgBackendRaw<pg_sys::MemoryContext> = PgBackendRaw::new(ptr::null_mut());
static VALIDATION_AM: PgBackendRaw<Option<pg_sys::TableAmRoutine>> = PgBackendRaw::new(None);

unsafe extern "C-unwind" fn lock_idx_heap_cb(_rv: *const pg_sys::RangeVar, oid: u32, _old: u32, arg: *mut c_void) {
    unsafe {
        let h = &mut *arg.cast::<IndexHeapLock>();
        let next = if oid != 0 { pg_sys::IndexGetRelation(oid, true) } else { 0 };
        if next == h.oid {
            return;
        }
        if h.oid != 0 {
            pg_sys::UnlockRelationOid(h.oid, h.lock);
        }
        if next != 0 {
            pg_sys::LockRelationOid(next, h.lock);
        }
        h.oid = next;
    }
}

unsafe extern "C-unwind" fn read_rebuilt_spi(arg: *mut c_void) {
    unsafe {
        let ea = &*arg.cast::<RebindEmitArg>();
        let tuptab = pg_sys::SPI_tuptable;
        for i in 0..pg_sys::SPI_processed as usize {
            let mut nl = false;
            let tup = *(*tuptab).vals.add(i);
            let relid = pg_sys::SPI_getbinval(tup, (*tuptab).tupdesc, 1, &raw mut nl) as u32;
            let table = pg_sys::IndexGetRelation(relid, true);
            let tp = pg_sys::SearchSysCache1(pg_sys::SysCacheIdentifier::RELOID, relid as usize);
            if !tp.is_null() {
                let fc = pg_sys::GETSTRUCT::<pg_sys::FormData_pg_class>(tp);
                if (*fc).relkind == pg_sys::RELKIND_INDEX as c_char && table != 0 {
                    (ea.cb)(ea.arg, relid, table, (*fc).relnamespace, (*fc).relname.data.as_ptr().cast());
                }
                pg_sys::ReleaseSysCache(tp);
            }
        }
    }
}

unsafe extern "C" fn val_forget_cx(arg: *mut c_void) {
    unsafe {
        if *VAL_BUILDS_CX.as_ptr() == arg.cast() {
            *VAL_BUILDS_CX.as_ptr() = ptr::null_mut();
        }
    }
}

unsafe extern "C-unwind" fn restore_heapam(arg: usize) {
    unsafe {
        let rel = arg as *mut pg_sys::RelationData;
        (*rel).rd_tableam = pg_sys::GetHeapamTableAmRoutine();
    }
}

struct SyncResOwnerDesc(pg_sys::ResourceOwnerDesc);
unsafe impl Sync for SyncResOwnerDesc {}

static VALIDATION_RESOURCE: SyncResOwnerDesc = SyncResOwnerDesc(pg_sys::ResourceOwnerDesc {
    name: c"sift validation heap AM".as_ptr(),
    release_phase: pg_sys::ResourceReleasePhase::RESOURCE_RELEASE_BEFORE_LOCKS,
    release_priority: (pg_sys::RELEASE_PRIO_RELCACHE_REFS - 1) as u32,
    ReleaseResource: Some(restore_heapam),
    DebugPrint: None,
});

#[inline]
pub(crate) unsafe fn lock_index_heap(rv: *mut pg_sys::RangeVar, in_mode: i32, in_mode2: i32) -> u32 {
    unsafe {
        let mut hl = IndexHeapLock { oid: 0, lock: in_mode };
        pg_sys::RangeVarGetRelidExtended(
            rv,
            in_mode2,
            pg_sys::RVR_MISSING_OK as u32,
            Some(lock_idx_heap_cb),
            (&raw mut hl).cast(),
        )
    }
}

#[inline]
pub(crate) unsafe fn delete_policy(in_str: *const c_char, in_str2: *const c_char, in_oid: u32) {
    unsafe {
        let nsp = pg_sys::get_namespace_oid(c"sift".as_ptr(), true);
        let c = if nsp != 0 { pg_sys::get_relname_relid(in_str, nsp) } else { 0 };
        if c != 0 {
            let tp = sift_abi::pg::OIDOID;
            let vl = in_oid as usize;
            let sql_s = format!(
                "DELETE FROM sift.{} WHERE {}::pg_catalog.oid = $1\0",
                cstr_or_empty(in_str),
                cstr_or_empty(in_str2)
            );
            let q = SiftOwnerSqlC {
                sql: sql_s.as_ptr().cast(),
                nargs: 1,
                types: &raw const tp,
                values: &raw const vl,
                nulls: ptr::null(),
                read_only: false,
                limit: 0,
                expect: pg_sys::SPI_OK_DELETE as c_int,
                rows: None,
                out: ptr::null_mut(),
            };
            (crate::host::page().owner_sql)(c, (&raw const q).cast());
        }
    }
}

#[inline]
pub(crate) unsafe fn read_policies(in_str: *const c_char, cb: RebindPushCb, in_arg: *mut c_void) {
    unsafe {
        let nsp = pg_sys::get_namespace_oid(c"sift".as_ptr(), true);
        let c = if nsp != 0 { pg_sys::get_relname_relid(in_str, nsp) } else { 0 };
        if c != 0 {
            let mut ea = RebindEmitArg { cb, arg: in_arg };
            let q = SiftOwnerSqlC {
                sql: c"SELECT relid::pg_catalog.oid FROM sift.tier_policies".as_ptr(),
                nargs: 0,
                types: ptr::null(),
                values: ptr::null(),
                nulls: ptr::null(),
                read_only: true,
                limit: 0,
                expect: pg_sys::SPI_OK_SELECT as c_int,
                rows: Some(read_rebuilt_spi),
                out: (&raw mut ea).cast(),
            };
            (crate::host::page().owner_sql)(c, (&raw const q).cast());
        }
    }
}

#[inline]
pub(crate) unsafe fn rebind_policy(in_str: *const c_char, in_oid: u32, in_oid2: u32) {
    unsafe {
        let nsp = pg_sys::get_namespace_oid(c"sift".as_ptr(), true);
        let c = if nsp != 0 { pg_sys::get_relname_relid(in_str, nsp) } else { 0 };
        if c != 0 {
            let tp = [sift_abi::pg::OIDOID, sift_abi::pg::OIDOID];
            let vl = [in_oid as usize, in_oid2 as usize];
            let q = SiftOwnerSqlC {
                sql: c"UPDATE sift.tier_policies SET relid = $2 WHERE relid::pg_catalog.oid = $1".as_ptr(),
                nargs: 2,
                types: tp.as_ptr(),
                values: vl.as_ptr(),
                nulls: ptr::null(),
                read_only: false,
                limit: 0,
                expect: pg_sys::SPI_OK_UPDATE as c_int,
                rows: None,
                out: ptr::null_mut(),
            };
            (crate::host::page().owner_sql)(c, (&raw const q).cast());
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone)]
struct PublicationActionsC {
    pubinsert: bool,
    pubupdate: bool,
    pubdelete: bool,
    pubtruncate: bool,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct PublicationDescC {
    pubactions: PublicationActionsC,
    rf_valid_for_update: bool,
    rf_valid_for_delete: bool,
    cols_valid_for_update: bool,
    cols_valid_for_delete: bool,
    gencols_valid_for_update: bool,
    gencols_valid_for_delete: bool,
}

#[repr(C)]
struct ReplicationSlotPersistentDataC {
    name: pg_sys::NameData,
    database: pg_sys::Oid,
    persistency: u32,
    xmin: pg_sys::TransactionId,
    catalog_xmin: pg_sys::TransactionId,
    restart_lsn: pg_sys::XLogRecPtr,
    invalidated: u32,
    confirmed_flush: pg_sys::XLogRecPtr,
    two_phase_at: pg_sys::XLogRecPtr,
    two_phase: bool,
    plugin: pg_sys::NameData,
    synced: c_char,
    failover: bool,
}

#[repr(C)]
struct ReplicationSlotC {
    mutex: pg_sys::slock_t,
    in_use: bool,
    active_pid: i32,
    just_dirtied: bool,
    dirty: bool,
    effective_xmin: pg_sys::TransactionId,
    effective_catalog_xmin: pg_sys::TransactionId,
    data: ReplicationSlotPersistentDataC,
    io_in_progress_lock: pg_sys::LWLock,
    active_cv: pg_sys::ConditionVariable,
    candidate_catalog_xmin: pg_sys::TransactionId,
    candidate_xmin_lsn: pg_sys::XLogRecPtr,
    candidate_restart_valid: pg_sys::XLogRecPtr,
    candidate_restart_lsn: pg_sys::XLogRecPtr,
    last_saved_confirmed_flush: pg_sys::XLogRecPtr,
    inactive_since: i64,
    last_saved_restart_lsn: pg_sys::XLogRecPtr,
}

#[inline]
pub(crate) unsafe fn publication(in_relation: *mut HostRel) -> (bool, bool, u64) {
    unsafe {
        let rel = in_relation.cast::<pg_sys::RelationData>();
        let lp = pg_sys::wal_level >= pg_sys::WAL_LEVEL_LOGICAL
            && (*(*rel).rd_rel).relpersistence == pg_sys::RELPERSISTENCE_PERMANENT as c_char;
        let mut pub_active = false;
        if lp {
            let mut pd = core::mem::MaybeUninit::<PublicationDescC>::zeroed();
            pg_sys::RelationBuildPublicationDesc(rel, pd.as_mut_ptr().cast());
            let act = (*pd.as_mut_ptr()).pubactions;
            pub_active = act.pubinsert || act.pubupdate || act.pubdelete;
        }
        let xid = pg_sys::GetTopFullTransactionIdIfAny().value;
        (lp, pub_active, xid)
    }
}

#[inline]
pub(crate) unsafe fn slot_decodes() -> bool {
    unsafe {
        let mut found = false;
        let ctl = pg_sys::ReplicationSlotCtl;
        let slots = ctl.cast::<ReplicationSlotC>();
        let lock = &raw mut (*pg_sys::MainLWLockArray.add(37)).lock;
        pg_sys::LWLockAcquire(lock, pg_sys::LWLockMode::LW_SHARED);
        for i in 0..pg_sys::max_replication_slots as usize {
            if found {
                break;
            }
            let s = &mut *slots.add(i);
            let mut lock_ref = &raw mut s.mutex;
            let spin = lock_ref.cast::<core::sync::atomic::AtomicU8>();
            if (*spin).swap(1, core::sync::atomic::Ordering::Acquire) != 0 {
                pg_sys::s_lock(lock_ref, c"dml_leaves.rs".as_ptr(), line!() as c_int, c"slot_decodes".as_ptr());
            }
            let _ = &mut lock_ref;
            found = s.in_use
                && s.data.database != 0
                && s.data.database == pg_sys::MyDatabaseId
                && cstr_or_empty(s.data.plugin.data.as_ptr()) != "pgoutput";
            (*spin).store(0, core::sync::atomic::Ordering::Release);
        }
        pg_sys::LWLockRelease(lock);
        found
    }
}

#[inline]
pub(crate) unsafe fn log_change(
    in_relation: *mut HostRel,
    minimaltuple: *mut pg_sys::MinimalTupleData,
    in_tuple: *mut pg_sys::HeapTupleData,
    in_flags: u8,
) {
    unsafe {
        let nt =
            if !minimaltuple.is_null() { pg_sys::heap_tuple_from_minimal_tuple(minimaltuple) } else { ptr::null_mut() };
        let hdr = SiftTblChange {
            rlocator: (*in_relation.cast::<pg_sys::RelationData>()).rd_locator,
            newlen: if !nt.is_null() { (*nt).t_len } else { 0 },
            oldlen: if !in_tuple.is_null() { (*in_tuple).t_len } else { 0 },
        };
        pg_sys::XLogBeginInsert();
        pg_sys::XLogRegisterData((&raw const hdr).cast(), size_of::<SiftTblChange>() as u32);
        if !nt.is_null() {
            pg_sys::XLogRegisterData((*nt).t_data.cast(), (*nt).t_len);
        }
        if !in_tuple.is_null() {
            pg_sys::XLogRegisterData((*in_tuple).t_data.cast(), (*in_tuple).t_len);
        }
        pg_sys::XLogSetRecordFlags(pg_sys::XLOG_INCLUDE_ORIGIN as u8);
        let _ = pg_sys::XLogInsert(SIFT_TBL_RMGR_ID, in_flags);
        if !nt.is_null() {
            pg_sys::heap_freetuple(nt);
        }
    }
}

pub(crate) fn enqueue_change(
    ctx: *mut pg_sys::LogicalDecodingContext,
    buf: *mut pg_sys::XLogRecordBuffer,
    in_number: i32,
) -> Result<(), SiftError> {
    unsafe {
        let r = (*buf).record;
        let rec = (*r).record;
        let xid = (*rec).header.xl_xid;
        let datalen = (*rec).main_data_len;
        let raw = (*rec).main_data.cast::<u8>();
        if (datalen as usize) < size_of::<SiftTblChange>() {
            return Err(SiftError::invariant(format!("sift_table WAL change record too short: {datalen} bytes")));
        }
        let hdr = ptr::read_unaligned(raw.cast::<SiftTblChange>());
        let payload_avail = (datalen as usize) - size_of::<SiftTblChange>();
        if u64::from(hdr.newlen) + u64::from(hdr.oldlen) > payload_avail as u64 {
            return Err(SiftError::invariant(format!(
                "sift_table WAL change payload exceeds record length: {} + {} > {payload_avail}",
                hdr.newlen, hdr.oldlen
            )));
        }
        let rows = raw.add(size_of::<SiftTblChange>());
        let origin = (*rec).record_origin;
        sift_pg_base::pg::pg_try_call(|| {
            pg_sys::ReorderBufferProcessXid((*ctx).reorder, xid, (*buf).origptr);
            if pg_sys::SnapBuildCurrentState((*ctx).snapshot_builder).0
                >= pg_sys::SnapBuildState::SNAPBUILD_FULL_SNAPSHOT.0
                && pg_sys::SnapBuildProcessChange((*ctx).snapshot_builder, xid, (*buf).origptr)
                && !(*ctx).fast_forward
                && hdr.rlocator.dbOid == (*(*ctx).slot.cast::<ReplicationSlotC>()).data.database
                && !pg_sys::filter_by_origin_cb_wrapper(ctx, origin)
            {
                #[repr(C)]
                struct ReorderBufferChangeTpData {
                    rlocator: pg_sys::RelFileLocator,
                    clear_toast_afterwards: bool,
                    oldtuple: *mut pg_sys::HeapTupleData,
                    newtuple: *mut pg_sys::HeapTupleData,
                }
                #[repr(C)]
                struct ReorderBufferChangeTp {
                    lsn: u64,
                    action: u32,
                    txn: *mut c_void,
                    origin_id: u16,
                    tp: ReorderBufferChangeTpData,
                }
                let ch_raw = pg_sys::ReorderBufferAllocChange((*ctx).reorder);
                let ch = ch_raw.cast::<ReorderBufferChangeTp>();
                (*ch).action = match in_number {
                    0 => 0, // REORDER_BUFFER_CHANGE_INSERT
                    1 => 1, // REORDER_BUFFER_CHANGE_UPDATE
                    _ => 2, // REORDER_BUFFER_CHANGE_DELETE
                };
                (*ch).origin_id = origin;
                (*ch).tp.rlocator = hdr.rlocator;
                (*ch).tp.clear_toast_afterwards = true;
                for w in 0..2 {
                    let l = if w == 0 { hdr.newlen } else { hdr.oldlen };
                    if l > 0 {
                        let t = pg_sys::ReorderBufferAllocTupleBuf((*ctx).reorder, l as usize);
                        (*t).t_len = l;
                        (*t).t_tableOid = 0;
                        (*t).t_self.ip_blkid.bi_hi = 0;
                        (*t).t_self.ip_blkid.bi_lo = 0;
                        (*t).t_self.ip_posid = 0;
                        let src = if w == 0 { rows } else { rows.add(hdr.newlen as usize) };
                        copy_opt(src, (*t).t_data.cast::<u8>(), l as usize);
                        if w == 0 {
                            (*ch).tp.newtuple = t;
                        } else {
                            (*ch).tp.oldtuple = t;
                        }
                    }
                }
                pg_sys::ReorderBufferQueueChange((*ctx).reorder, xid, (*buf).origptr, ch_raw, false);
            }
        })
    }
}

pub(crate) fn damaged_change(buf: *mut pg_sys::XLogRecordBuffer, in_number: u32) -> Result<(), SiftError> {
    let lsn = unsafe { (*buf).origptr };
    Err(SiftError::corrupt_data(format!(
        "the sift_table change at {:X}/{:X} holds {in_number} bytes, fewer than the rows it names",
        (lsn >> 32) as u32,
        lsn as u32
    )))
}

#[inline]
pub(crate) unsafe fn validation_build() -> (*mut sift_abi::handles::BuildSnapshot, *mut HostMemCtx) {
    unsafe {
        let parent = if !pg_sys::ActivePortal.is_null() && !(*pg_sys::ActivePortal).portalContext.is_null() {
            (*pg_sys::ActivePortal).portalContext
        } else {
            pg_sys::TopTransactionContext
        };
        let cur_builds = *VAL_BUILDS_CX.as_ptr();
        if cur_builds.is_null() || pg_sys::MemoryContextGetParent(cur_builds) != parent {
            let cx = pg_sys::AllocSetContextCreateInternal(parent, c"sift validation builds".as_ptr(), 0, 1024, 8192);
            sift_pg_base::pg::owned::sift_on_reset(&*cx.cast::<HostMemCtx>(), Some(val_forget_cx), cx.cast());
            *VAL_BUILDS_CX.as_ptr() = cx;
        }
        let cx = pg_sys::AllocSetContextCreateInternal(
            *VAL_BUILDS_CX.as_ptr(),
            c"sift validation build".as_ptr(),
            0,
            1024,
            8192,
        );
        let b = pg_sys::MemoryContextAllocZero(cx, size_of::<BuildSnapshotC>()).cast::<BuildSnapshotC>();
        (*b).cx = cx;
        (*b).cleanup =
            pg_sys::MemoryContextCallback { func: Some(val_forget_tramp), arg: b.cast(), next: ptr::null_mut() };
        pg_sys::MemoryContextRegisterResetCallback(cx, &raw mut (*b).cleanup);
        (b.cast(), cx.cast())
    }
}

unsafe extern "C-unwind" fn val_forget_tramp(arg: *mut c_void) {
    crate::am::utility::sift_tbl_val_forget_cb(arg);
}

unsafe extern "C-unwind" fn val_validate_scan_tramp(
    heap: pg_sys::Relation,
    index: pg_sys::Relation,
    info: *mut pg_sys::IndexInfo,
    snapshot: pg_sys::Snapshot,
    state: *mut pg_sys::ValidateIndexState,
) {
    unsafe {
        use sift_pg_base::pg::borrow::PgRef;
        crate::am::utility::sift_tbl_val_validate_scan(
            heap.cast::<HostRel>().as_ref(),
            index.cast::<HostRel>().as_ref(),
            PgRef::from_raw(info.cast()),
            snapshot.cast::<HostSnap>().as_ref(),
            PgRef::from_raw(state.cast()),
        );
    }
}

#[inline]
pub(crate) unsafe fn validation_begin(in_relation: *mut HostRel) {
    unsafe {
        let heap = in_relation.cast::<pg_sys::RelationData>();
        (*heap).rd_refcnt += 1;
        pg_sys::ResourceOwnerEnlarge(pg_sys::CurrentResourceOwner);
        pg_sys::ResourceOwnerRemember(pg_sys::CurrentResourceOwner, heap as usize, &raw const VALIDATION_RESOURCE.0);
        let mut am = *(*heap).rd_tableam;
        am.index_validate_scan = Some(val_validate_scan_tramp);
        let slot = &mut *VALIDATION_AM.as_ptr();
        *slot = Some(am);
        (*heap).rd_tableam = slot.as_ref().map_or(ptr::null(), |r| ptr::from_ref(r));
    }
}

#[inline]
pub(crate) unsafe fn validation_end(
    in_relation: *mut HostRel,
    buildsnapshot: *mut sift_abi::handles::BuildSnapshot,
) -> *mut HostSnap {
    unsafe {
        let heap = in_relation.cast::<pg_sys::RelationData>();
        restore_heapam(heap as usize);
        pg_sys::ResourceOwnerForget(pg_sys::CurrentResourceOwner, heap as usize, &raw const VALIDATION_RESOURCE.0);
        (*heap).rd_refcnt -= 1;
        (*buildsnapshot.cast::<BuildSnapshotC>()).snapshot
    }
}

#[inline]
pub(crate) unsafe fn drop_session(
    in_relation: *mut HostRel,
    sess: *mut sift_abi::handles::DropIndexSession,
    in_list: *mut PgList,
    in_oid: u32,
) {
    unsafe {
        let sess = &mut *sess.cast::<DropIndexSessionC>();
        let old = pg_sys::CurrentMemoryContext;
        pg_sys::CurrentMemoryContext = pg_sys::MessageContext;
        sess.changed = pg_sys::copyObjectImpl(in_list.cast()).cast();
        pg_sys::CurrentMemoryContext = old;
        sess.heap = (*in_relation.cast::<pg_sys::RelationData>()).rd_lockInfo.lockRelId;
        sess.index = pg_sys::LockRelId { dbId: sess.heap.dbId, relId: in_oid };
    }
}

pub(crate) fn collect_addresses(in_str: *const c_char, cb: OidPushCb, in_arg: *mut c_void) -> Result<(), SiftError> {
    sift_pg_base::pg::pg_try_call(|| unsafe {
        let mut tp = sift_abi::pg::TEXTOID;
        let mut val = pg_sys::cstring_to_text(in_str) as usize;
        let _ = pg_sys::SPI_connect();
        let rc = pg_sys::SPI_execute_with_args(
            c"SELECT objid FROM pg_catalog.pg_event_trigger_ddl_commands() WHERE classid = 'pg_catalog.pg_class'::pg_catalog.regclass AND command_tag = $1".as_ptr(),
            1,
            &raw mut tp,
            &raw mut val,
            ptr::null(),
            true,
            0,
        );
        if rc != pg_sys::SPI_OK_SELECT as c_int {
            let _ = pg_sys::SPI_finish();
            sift_pg_base::pg::error::callback_result(Err::<(), _>(SiftError::invariant("collect index DDL addresses")));
            return;
        }
        let tuptab = pg_sys::SPI_tuptable;
        for i in 0..pg_sys::SPI_processed as usize {
            let mut nl = false;
            let tup = *(*tuptab).vals.add(i);
            let oid = pg_sys::SPI_getbinval(tup, (*tuptab).tupdesc, 1, &raw mut nl) as u32;
            cb(in_arg, oid);
        }
        let _ = pg_sys::SPI_finish();
    })
}
