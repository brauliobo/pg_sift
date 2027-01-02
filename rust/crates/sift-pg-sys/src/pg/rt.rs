use super::{
    AttrNumber, BlockNumber, BufferUsage, BulkWriteBuffer, BulkWriteState, Datum, HeapTuple, HeapTupleHeader, LOCKMODE,
    LOCKTAG, LWLockPadded, LockData, Oid, PGPROC, Relation, ScanDirection, ScanKeyData, SharedInvalidationMessage,
    TableScanDesc, WalUsage,
};
use core::cell::UnsafeCell;
use core::ffi::c_int;

pub const PROC_ARRAY_LOCK_IDX: usize = 4;
pub const REPLICATION_SLOT_CONTROL_LOCK_IDX: usize = 37;
pub const SECURITY_LOCAL_USERID_CHANGE: c_int = 0x0001;
pub const SECURITY_RESTRICTED_OPERATION: c_int = 0x0002;
pub const IndexRelationId: Oid = 2610;
pub const Anum_pg_index_indrelid: AttrNumber = 2;
pub const F_OIDEQ: Oid = 184;
pub const IndexIndrelidIndexId: Oid = 2678;
pub const RelationRelationId: Oid = 1259;
pub const ERRCODE_WARNING: c_int = 64;
pub const ERRCODE_OUT_OF_MEMORY: c_int = 8389;
pub const LOCKTAG_RELATION: i32 = 0;

#[repr(C)]
pub struct ReplicationSlotCtlData {
    _opaque: UnsafeCell<[u8; 0]>,
}

#[repr(C)]
pub struct WalSndCtlData {
    _opaque: UnsafeCell<[u8; 0]>,
}

#[repr(C)]
pub struct PgAioBackend {
    _opaque: UnsafeCell<[u8; 0]>,
}

#[cfg(feature = "pg17")]
pub const pgaio_my_backend: *mut PgAioBackend = core::ptr::null_mut();

unsafe extern "C-unwind" {
    pub static ReplicationSlotCtl: *mut ReplicationSlotCtlData;
    pub static max_replication_slots: c_int;
    pub static MainLWLockArray: *mut LWLockPadded;
    pub static WalSndCtl: *mut WalSndCtlData;
    pub static CritSectionCount: u32;
    #[cfg(not(feature = "pg17"))]
    pub static pgaio_my_backend: *mut PgAioBackend;

    pub fn BackendPidGetProcWithLock(pid: c_int) -> *mut PGPROC;
    pub fn GetUserIdAndSecContext(userid: *mut Oid, sec_context: *mut c_int);
    pub fn SetUserIdAndSecContext(userid: Oid, sec_context: c_int);
    pub fn NewGUCNestLevel() -> c_int;
    pub fn RestrictSearchPath();
    pub fn AtEOXact_GUC(is_commit: bool, nest_level: c_int);
    pub fn GetAttributeByNum(tuple: HeapTupleHeader, attrno: AttrNumber, is_null: *mut bool) -> Datum;
    pub fn xactGetCommittedInvalidationMessages(
        msgs: *mut *mut SharedInvalidationMessage,
        relcache_init_file_inval: *mut bool,
    ) -> c_int;
    pub fn superuser_arg(roleid: Oid) -> bool;
    pub fn GetLockConflicts(locktag: *const LOCKTAG, lockmode: LOCKMODE, countp: *mut c_int) -> *mut core::ffi::c_void;
    pub fn GetLockStatusData() -> *mut LockData;
    pub fn pgstat_fetch_stat_numbackends() -> c_int;
    pub fn smgr_bulk_write(bulkstate: *mut BulkWriteState, blocknum: BlockNumber, buf: BulkWriteBuffer, page_std: bool);
    pub fn InstrAccumParallelQuery(bufusage: *mut BufferUsage, walusage: *mut WalUsage);
    pub fn InstrEndParallelQuery(bufusage: *mut BufferUsage, walusage: *mut WalUsage);
    pub fn table_beginscan_catalog(relation: Relation, nkeys: c_int, key: *mut ScanKeyData) -> TableScanDesc;
    pub fn heap_getnext(sscan: TableScanDesc, direction: ScanDirection) -> HeapTuple;
}
