use super::{
    AclMode, AclResult, ArrayType, AttrNumber, BackendState, Bitmapset, BlockNumber, BufFile, Buffer,
    BufferAccessStrategy, BufferUsage, BulkWriteBuffer, BulkWriteState, Datum, EState, ExplainState, File, FileSet,
    FmgrInfo, ForkNumber, FunctionCallInfo, HeapTuple, HeapTupleHeader, Index, JsonTypeCategory, JsonbContainer,
    JsonbValue, LOCKMODE, LOCKTAG, LWLockPadded, List, ListCell, LockData, MultiXactId, NameData, Node, NodeTag,
    Numeric, Oid, PGPROC, ParallelTableScanDesc, ParseState, PgBackendStatus, ProcNumber, RangeVar, ReadBufferMode,
    ReadStream, RelFileLocator, Relation, ResourceOwner, ResultRelInfo, SMgrRelation, ScanDirection, ScanKeyData,
    SharedInvalidationMessage, Sharedsort, Size, Snapshot, TableScanDesc, TransactionId, Trigger, TupleDesc,
    TupleTableSlot, TypeName, VirtualTransactionId, WalUsage, XLogRecPtr, XactCallback, dsm_handle, dsm_segment,
};
use core::cell::UnsafeCell;
use core::ffi::{c_char, c_int, c_void};

pub const PROC_ARRAY_LOCK_IDX: usize = 4;
pub const HEAP_XMIN_COMMITTED: u16 = 0x0100;
pub const HEAP_HOT_UPDATED: u16 = 0x4000;
pub const LP_REDIRECT: u16 = 2;
pub const HEAPTUPLE_DEAD: c_int = 0;
pub const HEAPTUPLE_RECENTLY_DEAD: c_int = 2;
pub const PROC_IS_AUTOVACUUM: c_int = 1;
pub const PROC_IN_VACUUM: c_int = 2;
pub const PROC_IN_SAFE_IC: c_int = 4;
pub const REPLICATION_SLOT_CONTROL_LOCK_IDX: usize = 37;
pub const SECURITY_LOCAL_USERID_CHANGE: c_int = 0x0001;
pub const SECURITY_RESTRICTED_OPERATION: c_int = 0x0002;
pub const IndexRelationId: Oid = 2610;
pub const Anum_pg_index_indrelid: AttrNumber = 2;
pub const IndexIndrelidIndexId: Oid = 2678;
pub const ERRCODE_WARNING: c_int = 64;
pub const ERRCODE_OUT_OF_MEMORY: c_int = 8389;
pub const ERRCODE_NULL_VALUE_NOT_ALLOWED: c_int = 0x0400_0082;
pub const SPI_OK_INSERT: c_int = 7;
pub const SPI_OK_DELETE: c_int = 8;
pub const SPI_OK_UPDATE: c_int = 9;
pub const LOCKTAG_RELATION: i32 = 0;
pub const ROLE_PG_MONITOR: Oid = 3373;
pub const PANIC: c_int = if cfg!(feature = "pg19") { 24 } else { 23 };
pub const RBM_NORMAL_NO_LOG: ReadBufferMode = ReadBufferMode(4);
pub const STATE_RUNNING: BackendState = BackendState(if cfg!(feature = "pg17") { 2 } else { 3 });
pub const Anum_pg_class_reloptions: AttrNumber = if cfg!(feature = "pg17") { 32 } else { 33 };
pub const PG_LOG_SERVER_ONLY: c_int = 16;
pub const BooleanEqualOperator: Oid = 91;
pub const DependRelationId: Oid = 2608;
pub const DependReferenceIndexId: Oid = 2674;
pub const DependDependerIndexId: Oid = 2673;
pub const Anum_pg_depend_classid: AttrNumber = 1;
pub const Anum_pg_depend_objid: AttrNumber = 2;
pub const Anum_pg_depend_refclassid: AttrNumber = 4;
pub const Anum_pg_depend_refobjid: AttrNumber = 5;
pub const WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN: u32 = 134_217_767;
pub const TRIGGER_EVENT_UPDATE: u32 = 0x2;
pub const TRIGGER_EVENT_OPMASK: u32 = 0x3;
pub const TRIGGER_EVENT_ROW: u32 = 0x4;
pub const TRIGGER_TYPE_ROW: i16 = 1 << 0;
pub const TRIGGER_TYPE_BEFORE: i16 = 1 << 1;
pub const TRIGGER_TYPE_INSERT: i16 = 1 << 2;
pub const HEAP_ONLY_TUPLE: u16 = 0x8000;
pub const TYPEFUNC_COMPOSITE: c_int = 1;
pub const VISIBILITYMAP_FORKNUM: ForkNumber = ForkNumber(2);
pub const TriggerRelationId: Oid = 2620;
pub const TriggerRelidNameIndexId: Oid = 2701;
pub const Anum_pg_trigger_tgrelid: AttrNumber = 2;
pub const PROPARALLEL_UNSAFE: c_char = b'u' as c_char;
pub const Int4LessOperator: Oid = 97;
pub const MAX_FORKNUM: ForkNumber = super::ForkNumber::INIT_FORKNUM;
pub const RELPERSISTENCE_UNLOGGED: c_char = b'u' as c_char;
pub const DEPENDENCY_AUTO: c_char = b'a' as c_char;
pub const T_CopyStmt: NodeTag = NodeTag(if cfg!(feature = "pg17") { 154 } else { 157 });
pub const T_AlterObjectSchemaStmt: NodeTag = NodeTag(if cfg!(feature = "pg17") { 214 } else { 217 });
pub const AT_AddColumn: c_int = 0;
pub const AT_DropNotNull: c_int = 4;
pub const AT_DropColumn: c_int = 13;
pub const AT_DropConstraint: c_int = 22;
pub const AT_AlterColumnType: c_int = 24;
pub const AT_SetLogged: c_int = 29;
pub const AT_SetUnLogged: c_int = 30;
pub const AT_SetAccessMethod: c_int = 32;
pub const AT_SetTableSpace: c_int = 33;
pub const EXPR_KIND_ALTER_COL_TRANSFORM: c_int = 35;
pub const COERCION_ASSIGNMENT: c_int = 1;
pub const COERCE_IMPLICIT_CAST: c_int = 2;
pub const RESOURCE_RELEASE_BEFORE_LOCKS: c_int = 1;
pub const INDEX_ATTR_BITMAP_KEY: c_int = 0;
pub const INDEX_ATTR_BITMAP_SUMMARIZED: c_int = 4;
pub const MinTransactionIdAttributeNumber: AttrNumber = -2;
pub const MinCommandIdAttributeNumber: AttrNumber = -3;
pub const MaxTransactionIdAttributeNumber: AttrNumber = -4;
pub const MaxCommandIdAttributeNumber: AttrNumber = -5;
pub const ERRCODE_T_R_SERIALIZATION_FAILURE: c_int = 16_777_220;
pub const SIFT_F1_TBL_SLOT_SIZE: usize = 72 + 24;

#[repr(C)]
pub struct CopyStmt {
    pub type_: NodeTag,
    pub relation: *mut RangeVar,
    pub query: *mut Node,
    pub attlist: *mut List,
    pub is_from: bool,
}

#[repr(C)]
pub struct FormData_pg_trigger {
    pub oid: Oid,
    pub tgrelid: Oid,
    pub tgparentid: Oid,
    pub tgname: NameData,
    pub tgfoid: Oid,
    pub tgtype: i16,
}
pub const AttributeRelationId: Oid = 1249;
pub const SubscriptionRelRelationId: Oid = 6102;
pub const Anum_pg_subscription_rel_srrelid: AttrNumber = 2;
pub const RVR_MISSING_OK: c_int = 1 << 0;

#[repr(C)]
pub struct AlterObjectSchemaStmt {
    pub type_: NodeTag,
    pub objectType: super::ObjectType,
    pub relation: *mut RangeVar,
    pub object: *mut Node,
    pub newschema: *mut c_char,
    pub missing_ok: bool,
}

#[repr(C)]
pub struct RenameStmt {
    pub type_: NodeTag,
    pub renameType: super::ObjectType,
    pub relationType: super::ObjectType,
    pub relation: *mut RangeVar,
    pub object: *mut Node,
    pub subname: *mut c_char,
    pub newname: *mut c_char,
    pub behavior: super::DropBehavior,
    pub missing_ok: bool,
}

#[repr(C)]
pub struct FormData_pg_am {
    pub oid: Oid,
    pub amname: NameData,
    pub amhandler: super::regproc,
    pub amtype: c_char,
}

#[repr(C)]
pub struct PgStatTabEntryFields {
    pub numscans: i64,
    pub lastscan: i64,
    pub tuples_returned: i64,
    pub tuples_fetched: i64,
    pub tuples_inserted: i64,
    pub tuples_updated: i64,
    pub tuples_deleted: i64,
    pub tuples_hot_updated: i64,
    pub tuples_newpage_updated: i64,
    pub live_tuples: i64,
    pub dead_tuples: i64,
    pub mod_since_analyze: i64,
    pub ins_since_vacuum: i64,
    pub blocks_fetched: i64,
    pub blocks_hit: i64,
    pub last_vacuum_time: i64,
    pub vacuum_count: i64,
    pub last_autovacuum_time: i64,
    pub autovacuum_count: i64,
    pub last_analyze_time: i64,
    pub analyze_count: i64,
    pub last_autoanalyze_time: i64,
    pub autoanalyze_count: i64,
}

#[inline]
pub const fn pgstat_tab_entry_fields(tab: *const super::PgStat_StatTabEntry) -> *const PgStatTabEntryFields {
    tab.cast()
}

#[repr(C)]
pub struct TriggerData {
    pub type_: NodeTag,
    pub tg_event: u32,
    pub tg_relation: Relation,
    pub tg_trigtuple: HeapTuple,
    pub tg_newtuple: HeapTuple,
    pub tg_trigger: *mut Trigger,
    _tail: [usize; 5],
}

#[repr(C)]
pub struct FormData_pg_depend {
    pub classid: Oid,
    pub objid: Oid,
    pub objsubid: i32,
    pub refclassid: Oid,
    pub refobjid: Oid,
    pub refobjsubid: i32,
    pub deptype: c_char,
}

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
    pub static mut CritSectionCount: u32;
    #[cfg(not(feature = "pg17"))]
    pub static pgaio_my_backend: *mut PgAioBackend;
    pub static mut debug_query_string: *const c_char;
    pub fn HeapTupleSatisfiesVacuum(htup: HeapTuple, oldest_xmin: TransactionId, buffer: Buffer) -> c_int;
    pub fn GetCurrentVirtualXIDs(
        limit_xmin: TransactionId,
        exclude_xip: bool,
        all_dxid_only: bool,
        exclude_vacuum_flags: c_int,
        nvxids: *mut c_int,
    ) -> *mut VirtualTransactionId;
    pub fn pgstat_get_beentry_by_proc_number(proc_number: ProcNumber) -> *const PgBackendStatus;
    pub fn FileSetCreate(fileset: *mut FileSet, name: *const c_char) -> File;
    pub fn FileSetOpen(fileset: *mut FileSet, name: *const c_char, mode: c_int) -> File;
    pub static mut GUC_check_errdetail_string: *mut c_char;
    pub static mut extra_float_digits: c_int;

    pub fn pre_format_elog_string(errnumber: c_int, domain: *const c_char);
    pub fn format_elog_string(fmt: *const c_char, ...) -> *mut c_char;
    pub fn errmsg(fmt: *const c_char, ...) -> c_int;
    pub fn XLogGetReplicationSlotMinimumLSN() -> XLogRecPtr;
    pub fn MakePGDirectory(directoryName: *const c_char) -> c_int;
    pub fn PreventInTransactionBlock(isTopLevel: bool, stmtType: *const c_char);
    pub fn SearchSysCacheExists(cacheId: c_int, key1: Datum, key2: Datum, key3: Datum, key4: Datum) -> bool;
    pub static mut RecentXmin: TransactionId;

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
    pub fn WaitForLockers(heaplocktag: LOCKTAG, lockmode: LOCKMODE, progress: bool);
    pub fn EnableDisableTrigger(
        rel: Relation,
        tgname: *const c_char,
        tgparent: Oid,
        fires_when: c_char,
        skip_system: bool,
        recurse: bool,
        lockmode: LOCKMODE,
    );
    pub fn CreateTupleDescCopyConstr(tupdesc: TupleDesc) -> TupleDesc;
    pub fn table_slot_callbacks(relation: Relation) -> *const super::TupleTableSlotOps;
    pub fn errtableconstraint(rel: Relation, conname: *const c_char) -> c_int;
    pub fn heap_getnext(sscan: TableScanDesc, direction: ScanDirection) -> HeapTuple;
    pub fn pg_class_aclcheck_ext(table_oid: Oid, roleid: Oid, mode: AclMode, is_missing: *mut bool) -> AclResult;
    pub fn XLogReadBufferExtended(
        rlocator: RelFileLocator,
        forknum: ForkNumber,
        blkno: BlockNumber,
        mode: ReadBufferMode,
        recent_buffer: Buffer,
    ) -> Buffer;
    pub fn LockBufferForCleanup(buffer: Buffer);
    pub fn str_tolower(buff: *const c_char, nbytes: usize, collid: Oid) -> *mut c_char;
    pub fn errhidestmt(hide_stmt: bool) -> c_int;
    pub fn errhidecontext(hide_ctx: bool) -> c_int;
    pub fn list_make2_impl(t: NodeTag, datum1: ListCell, datum2: ListCell) -> *mut List;
    pub fn pgstat_get_local_beentry_by_index(idx: c_int) -> *mut core::ffi::c_void;
    pub fn pgstat_assoc_relation(rel: Relation);
    pub fn tuplesort_estimate_shared(nWorkers: c_int) -> Size;
    pub fn tuplesort_initialize_shared(sc: *mut Sharedsort, nWorkers: c_int, seg: *mut dsm_segment);
    pub fn tuplesort_attach_shared(sc: *mut Sharedsort, seg: *mut dsm_segment);
    pub fn table_parallelscan_estimate(rel: Relation, snapshot: Snapshot) -> Size;
    pub fn table_parallelscan_initialize(rel: Relation, pscan: ParallelTableScanDesc, snapshot: Snapshot);
    #[cfg(not(feature = "pg19"))]
    pub fn table_beginscan_parallel(relation: Relation, pscan: ParallelTableScanDesc) -> TableScanDesc;
    #[cfg(feature = "pg19")]
    pub fn table_beginscan_parallel(relation: Relation, pscan: ParallelTableScanDesc, flags: u32) -> TableScanDesc;
    pub fn CacheRegisterRelcacheCallback(func: Option<unsafe extern "C-unwind" fn(Datum, Oid)>, arg: Datum);
    pub fn int64_div_fast_to_numeric(val1: i64, log10val2: c_int) -> Numeric;
    pub fn NewExplainState() -> *mut ExplainState;
    pub fn ExplainBeginOutput(es: *mut ExplainState);
    pub fn ExplainEndOutput(es: *mut ExplainState);
    pub fn construct_md_array(
        elems: *mut Datum,
        nulls: *mut bool,
        ndims: c_int,
        dims: *mut c_int,
        lbs: *mut c_int,
        elmtype: Oid,
        elmlen: c_int,
        elmbyval: bool,
        elmalign: c_char,
    ) -> *mut ArrayType;
    pub fn findJsonbValueFromContainer(
        container: *mut JsonbContainer,
        flags: u32,
        key: *mut JsonbValue,
    ) -> *mut JsonbValue;
    pub fn smgropen(rlocator: RelFileLocator, backend: ProcNumber) -> SMgrRelation;
    pub fn smgrpin(reln: SMgrRelation);
    pub fn smgrexists(reln: SMgrRelation, forknum: ForkNumber) -> bool;
    pub fn smgrnblocks(reln: SMgrRelation, forknum: ForkNumber) -> BlockNumber;
    pub static mut CurTransactionContext: super::MemoryContext;
    pub fn InvalidateCatalogSnapshot();
    pub fn ShmemAllocNoError(size: Size) -> *mut core::ffi::c_void;
    pub fn dsm_attach(h: dsm_handle) -> *mut dsm_segment;
    pub fn UnregisterXactCallback(callback: XactCallback, arg: *mut core::ffi::c_void);
    pub fn log_newpage_buffer(buffer: Buffer, page_std: bool) -> XLogRecPtr;
    pub fn smgr_bulk_start_smgr(smgr: SMgrRelation, forknum: ForkNumber, use_wal: bool) -> *mut BulkWriteState;
    pub fn get_func_leakproof(funcid: Oid) -> bool;
    pub fn BufFileSize(file: *mut BufFile) -> i64;
    pub static autovacuum_vac_thresh: c_int;
    pub static autovacuum_vac_scale: f64;
    pub fn get_call_result_type(
        fcinfo: FunctionCallInfo,
        resultTypeId: *mut Oid,
        resultTupleDesc: *mut TupleDesc,
    ) -> c_int;
    pub fn pg_advisory_xact_lock_int8(fcinfo: super::FunctionCallInfo) -> Datum;
    pub fn FlushRelationBuffers(rel: Relation);
    pub fn RelationCreateStorage(
        rlocator: RelFileLocator,
        relpersistence: c_char,
        register_delete: bool,
    ) -> SMgrRelation;
    pub fn RelationDropStorage(rel: Relation);
    pub fn RelationCopyStorage(src: SMgrRelation, dst: SMgrRelation, forkNum: ForkNumber, relpersistence: c_char);
    pub fn smgrcreate(reln: SMgrRelation, forknum: ForkNumber, isRedo: bool);
    pub fn smgrclose(reln: SMgrRelation);
    pub fn log_smgrcreate(rlocator: *const RelFileLocator, forkNum: ForkNumber);
    pub fn table_block_parallelscan_estimate(rel: Relation) -> Size;
    pub fn table_block_parallelscan_initialize(rel: Relation, pscan: ParallelTableScanDesc) -> Size;
    pub fn table_block_parallelscan_reinitialize(rel: Relation, pscan: ParallelTableScanDesc);
    pub fn table_block_relation_estimate_size(
        rel: Relation,
        attr_widths: *mut i32,
        pages: *mut BlockNumber,
        tuples: *mut f64,
        allvisfrac: *mut f64,
        overhead_bytes_per_tuple: Size,
        usable_bytes_per_page: Size,
    );
    pub fn json_categorize_type(typoid: Oid, is_jsonb: bool, tcategory: *mut JsonTypeCategory, outfuncoid: *mut Oid);
    pub fn get_fn_expr_variadic(flinfo: *mut FmgrInfo) -> bool;
    pub fn extract_variadic_args(
        fcinfo: FunctionCallInfo,
        variadic_start: c_int,
        convert_unknown: bool,
        args: *mut *mut Datum,
        types: *mut *mut Oid,
        nulls: *mut *mut bool,
    ) -> c_int;
    pub fn HeapTupleHeaderGetDatum(tuple: HeapTupleHeader) -> Datum;
    pub fn MarkGUCPrefixReserved(className: *const c_char);
    pub fn ShmemInitStruct(name: *const c_char, size: Size, foundPtr: *mut bool) -> *mut core::ffi::c_void;
    pub fn ResourceOwnerCreate(parent: ResourceOwner, name: *const c_char) -> ResourceOwner;
    pub fn dsm_pin_mapping(seg: *mut dsm_segment);
    pub fn dsm_pin_segment(seg: *mut dsm_segment);
    pub fn on_dsm_detach(
        seg: *mut dsm_segment,
        function: Option<unsafe extern "C-unwind" fn(*mut dsm_segment, Datum)>,
        arg: Datum,
    );
    pub fn dsa_attach(handle: u32) -> *mut core::ffi::c_void;
    pub fn dsa_unpin(area: *mut core::ffi::c_void);
    pub fn IncrTupleDescRefCount(tupdesc: TupleDesc);
    pub fn dsm_create(size: Size, flags: c_int) -> *mut dsm_segment;
    pub fn tbm_create(maxbytes: i64, dsa: *mut core::ffi::c_void) -> *mut super::TIDBitmap;
    pub fn SearchSysCacheCopy(cacheId: c_int, key1: Datum, key2: Datum, key3: Datum, key4: Datum) -> HeapTuple;
    pub fn CatalogCacheFlushCatalog(catId: Oid);
    pub fn HeapTupleSatisfiesVisibility(tup: HeapTuple, snapshot: Snapshot, buffer: Buffer) -> bool;
    pub fn CreateFakeRelcacheEntry(rlocator: RelFileLocator) -> Relation;
    pub fn FreeFakeRelcacheEntry(fakerel: Relation);
    pub fn get_rel_data_width(rel: Relation, attr_widths: *mut i32) -> i32;
    pub fn bms_join(a: *mut Bitmapset, b: *mut Bitmapset) -> *mut Bitmapset;
    #[cfg(not(feature = "pg17"))]
    pub fn findNotNullConstraint(relid: Oid, colname: *const c_char) -> HeapTuple;
    pub fn typenameTypeId(pstate: *mut ParseState, typeName: *const TypeName) -> Oid;
    pub fn typenameTypeIdAndMod(
        pstate: *mut ParseState,
        typeName: *const TypeName,
        typeid_p: *mut Oid,
        typmod_p: *mut i32,
    );
    pub fn RelationIncrementReferenceCount(rel: Relation);
    pub fn RelationDecrementReferenceCount(rel: Relation);
    pub fn CheckForSerializableConflictOutNeeded(relation: Relation, snapshot: Snapshot) -> bool;
    pub fn PredicateLockPage(relation: Relation, blkno: BlockNumber, snapshot: Snapshot);
    pub fn RegisterResourceReleaseCallback(
        callback: Option<unsafe extern "C-unwind" fn(c_int, bool, bool, *mut c_void)>,
        arg: *mut c_void,
    );
    pub fn visibilitymap_pin(rel: Relation, heapBlk: BlockNumber, vmbuf: *mut Buffer);
    pub fn InitResultRelInfo(
        resultRelInfo: *mut ResultRelInfo,
        resultRelationDesc: Relation,
        resultRelationIndex: Index,
        partition_root_rri: *mut ResultRelInfo,
        instrument_options: c_int,
    );
    pub fn ExecOpenIndices(resultRelInfo: *mut ResultRelInfo, speculative: bool);
    pub fn ExecCloseIndices(resultRelInfo: *mut ResultRelInfo);
    #[cfg(not(feature = "pg17"))]
    pub fn read_stream_next_block(stream: *mut ReadStream, strategy: *mut BufferAccessStrategy) -> BlockNumber;
    #[cfg(feature = "pg19")]
    pub fn DomainHasConstraints(type_id: Oid, ctx: *mut c_void) -> bool;
    #[cfg(not(feature = "pg19"))]
    pub fn DomainHasConstraints(type_id: Oid) -> bool;
    #[cfg(feature = "pg19")]
    pub fn finish_heap_swap(
        OIDOldHeap: Oid,
        OIDNewHeap: Oid,
        is_system_catalog: bool,
        swap_toast_by_content: bool,
        check_constraints: bool,
        is_internal: bool,
        reindex: bool,
        frozenXid: TransactionId,
        cutoffMulti: MultiXactId,
        newrelpersistence: c_char,
    );
    #[cfg(not(feature = "pg19"))]
    pub fn finish_heap_swap(
        OIDOldHeap: Oid,
        OIDNewHeap: Oid,
        is_system_catalog: bool,
        swap_toast_by_content: bool,
        check_constraints: bool,
        is_internal: bool,
        frozenXid: TransactionId,
        cutoffMulti: MultiXactId,
        newrelpersistence: c_char,
    );
    #[cfg(feature = "pg19")]
    pub fn ExecInsertIndexTuples(
        resultRelInfo: *mut ResultRelInfo,
        estate: *mut EState,
        flags: u32,
        slot: *mut TupleTableSlot,
        arbiterIndexes: *mut List,
        specConflict: *mut bool,
    ) -> *mut List;
    #[cfg(not(feature = "pg19"))]
    pub fn ExecInsertIndexTuples(
        resultRelInfo: *mut ResultRelInfo,
        slot: *mut TupleTableSlot,
        estate: *mut EState,
        update: bool,
        noDupErr: bool,
        specConflict: *mut bool,
        arbiterIndexes: *mut List,
        onlySummarizing: bool,
    ) -> *mut List;
    pub fn eqsel(fcinfo: FunctionCallInfo) -> Datum;
    pub fn DirectFunctionCall4Coll(
        func: super::PGFunction,
        collation: Oid,
        arg1: Datum,
        arg2: Datum,
        arg3: Datum,
        arg4: Datum,
    ) -> Datum;
    pub fn interval_in(fcinfo: FunctionCallInfo) -> Datum;
    pub fn interval_out(fcinfo: FunctionCallInfo) -> Datum;
    pub fn uuid_in(fcinfo: FunctionCallInfo) -> Datum;
    pub fn MemoryContextMemConsumed(context: super::MemoryContext, totals: *mut core::ffi::c_void);
}

/// # Safety
/// `init` must be a valid PostgreSQL DSM init callback and `addr` the mapped segment address.
#[inline]
pub unsafe fn dsm_init_call(init: *mut c_void, addr: *mut c_void) {
    #[cfg(feature = "pg19")]
    // SAFETY: PG 19 `GetNamedDSMSegment` init callbacks take `(void *ptr, void *arg)`.
    unsafe {
        let f: unsafe extern "C-unwind" fn(*mut c_void, *mut c_void) = core::mem::transmute(init);
        f(addr, core::ptr::null_mut());
    }
    #[cfg(not(feature = "pg19"))]
    // SAFETY: PG 17/18 `GetNamedDSMSegment` init callbacks take `(void *ptr)`.
    unsafe {
        let f: unsafe extern "C-unwind" fn(*mut c_void) = core::mem::transmute(init);
        f(addr);
    }
}

/// # Safety
/// `rel` must be a live PostgreSQL `Relation`.
#[inline]
pub unsafe fn RelationGetSmgr(rel: Relation) -> SMgrRelation {
    unsafe {
        if (*rel).rd_smgr.is_null() {
            let smgr = smgropen((*rel).rd_locator, (*rel).rd_backend);
            smgrpin(smgr);
            (*rel).rd_smgr = smgr;
        }
        (*rel).rd_smgr
    }
}

/// Mirror of PostgreSQL's `static inline RelationOpenSmgr`.
///
/// # Safety
/// `relation` must be a valid open `Relation`.
#[inline]
pub unsafe fn RelationOpenSmgr(relation: Relation) {
    // SAFETY: caller guarantees `relation` is a valid open `Relation`.
    let _ = unsafe { RelationGetSmgr(relation) };
}
