use core::ffi::{c_char, c_int, c_void};
use sift_abi::handles::{
    CreateTrigStmt, HTAB, HeapTupleData, IndexStmt, ObjectAddress, ResourceOwnerData,
};
use sift_abi::{SiftErrBuf, SiftStatus};
sift_pg_base::pg_leaf!(EntryReloptions, sift_entry_pg_reloptions, call(err: *mut SiftErrBuf) -> SiftStatus, out p0: *mut c_void, in u64s_0: u64, in b0: bool, out p1: *mut sift_abi::PgList, out i32s_0: i32);
sift_pg_base::pg_leaf!(EntryOptionName, sift_entry_pg_option_name, call(err: *mut SiftErrBuf) -> SiftStatus, out p1: *mut core::ffi::c_char, in p0: *mut sift_abi::PgList, in i32s_0: i32);
sift_pg_base::pg_leaf!(EntryBuildInfo, sift_entry_pg_build_info, call(err: *mut SiftErrBuf) -> SiftStatus, out p0: *mut c_void, out p1: *mut c_void, out b0: bool);
sift_pg_base::pg_leaf!(EntryQuote, sift_entry_pg_quote, call(err: *mut SiftErrBuf) -> SiftStatus, out p0: *mut core::ffi::c_char, in b0: bool, in u32s_0: u32);
sift_pg_base::pg_leaf!(EntryReport, sift_entry_pg_report, call(err: *mut SiftErrBuf) -> SiftStatus, in i32s_0: i32, in i32s_1: i32, in p0: *mut core::ffi::c_char, in p1: *mut core::ffi::c_char, in p2: *mut core::ffi::c_char);
sift_pg_base::pg_leaf!(EntryCatalog, sift_entry_pg_catalog, call(err: *mut SiftErrBuf) -> SiftStatus, in i32s_0: i32, out u32s_0: u32, in p0: *mut core::ffi::c_char, out u32s_1: u32, in i32s_1: i32, in p1: *mut c_void);
sift_pg_base::pg_leaf!(EntryResultSet, sift_entry_pg_result_set, call(err: *mut SiftErrBuf) -> SiftStatus, in i32s_0: i32, in p0: *mut c_void, out p1: *mut c_void, in p2: *mut bool, out u64s_0: u64, out i32s_2: i32);
sift_pg_base::pg_leaf!(EntryStats, sift_entry_pg_stats, call(err: *mut SiftErrBuf) -> SiftStatus, in u64s_0: u64, in i32s_0: i32, in u64s_1: u64, in u32s_0: u32, in u32s_1: u32, out u64s_2: u64);
sift_pg_base::pg_leaf!(EntrySnapshot, sift_entry_pg_snapshot, call(err: *mut SiftErrBuf) -> SiftStatus, in p0: *mut sift_abi::HostSnap, out b0: bool, out b1: bool, out b2: bool, out u32s_0: u32, out u32s_1: u32, out u32s_2: u32, out i32s_0: i32, out p1: *mut u32, out p2: *mut u32);
sift_pg_base::pg_leaf!(EntryHash, sift_entry_pg_hash, call(err: *mut SiftErrBuf) -> SiftStatus, in i32s_0: i32, out p2: *mut HTAB, in p0: *mut c_void, in u64s_0: u64, in u64s_1: u64, in u64s_2: u64, out p1: *mut c_void, out i32s_1: i32, in p3: *mut bool, in b0: bool, out i64s_0: i64, out i64s_1: i64, out i64s_2: i64, out i64s_3: i64);
sift_pg_base::pg_leaf!(EntryCatalogUpdate, sift_entry_pg_catalog_update, call(err: *mut SiftErrBuf) -> SiftStatus, in p0: *mut sift_abi::HostRel, in p1: *mut HeapTupleData);
sift_pg_base::pg_leaf!(EntryCatalogInsert, sift_entry_pg_catalog_insert, call(err: *mut SiftErrBuf) -> SiftStatus, in p0: *mut sift_abi::HostRel, in p1: *mut HeapTupleData);
sift_pg_base::pg_leaf!(EntryCatalogDelete, sift_entry_pg_catalog_delete, call(err: *mut SiftErrBuf) -> SiftStatus, in p0: *mut sift_abi::HostRel, in p1: *mut sift_abi::ffi::CItemPointerData);
sift_pg_base::pg_leaf!(EntryRecordDependency, sift_entry_pg_record_dependency, call(err: *mut SiftErrBuf) -> SiftStatus, in p0: *mut ObjectAddress, in p1: *mut ObjectAddress, in i32s_0: i32);
sift_pg_base::pg_leaf!(EntryExpressionDependency, sift_entry_pg_expression_dependency, call(err: *mut SiftErrBuf) -> SiftStatus, in p0: *mut ObjectAddress, in p1: *mut sift_abi::PgNode, in p2: *mut sift_abi::PgList, in i32s_0: i32);
sift_pg_base::pg_leaf!(EntryDeleteDependency, sift_entry_pg_delete_dependency, call(err: *mut SiftErrBuf) -> SiftStatus, in u32s_0: u32, in u32s_1: u32, in i32s_0: i32, in u32s_2: u32, in u32s_3: u32);
sift_pg_base::pg_leaf!(EntryCreateTrigger, sift_entry_pg_create_trigger, call(err: *mut SiftErrBuf) -> SiftStatus, out p1: *mut ObjectAddress, in p0: *mut CreateTrigStmt, in u32s_0: u32, in u32s_1: u32);
sift_pg_base::pg_leaf!(EntryDeleteObject, sift_entry_pg_delete_object, call(err: *mut SiftErrBuf) -> SiftStatus, in p0: *mut ObjectAddress, in b0: bool);
sift_pg_base::pg_leaf!(EntryDefineIndex, sift_entry_pg_define_index, call(err: *mut SiftErrBuf) -> SiftStatus, out p1: *mut ObjectAddress, in u32s_0: u32, in p0: *mut IndexStmt);
sift_pg_base::pg_leaf!(EntryIndexState, sift_entry_pg_index_state, call(err: *mut SiftErrBuf) -> SiftStatus, in u32s_0: u32, in i32s_0: i32);
sift_pg_base::pg_leaf!(EntryCreateHeap, sift_entry_pg_create_heap, call(err: *mut SiftErrBuf) -> SiftStatus, out u32s_0: u32, in p0: *mut core::ffi::c_char, in u32s_1: u32, in u32s_2: u32, in p1: *mut sift_abi::PgTupleDesc, in i32s_0: i32);
sift_pg_base::pg_leaf!(EntryOwner, sift_entry_pg_owner, call(err: *mut SiftErrBuf) -> SiftStatus, in u32s_0: u32, in u32s_1: u32);
sift_pg_base::pg_leaf!(EntryVacuumError, sift_entry_pg_vacuum_error, call(err: *mut SiftErrBuf) -> SiftStatus, in p0: *mut core::ffi::c_char);
sift_pg_base::pg_leaf!(
    EntryVisibilityGate,
    sift_entry_pg_visibility_gate,
    call(err: *mut SiftErrBuf) -> SiftStatus,
);
sift_pg_base::pg_leaf!(EntryQuarantineSet, sift_entry_pg_quarantine_set, call(err: *mut SiftErrBuf) -> SiftStatus, out p0: *mut c_void, in b0: bool, in u64s_0: u64);
sift_pg_base::pg_leaf!(EntryQuarantineArea, sift_entry_pg_quarantine_area, call(err: *mut SiftErrBuf) -> SiftStatus, in p0: *mut sift_abi::HostMemCtx, out p1: *mut sift_abi::PgDsaArea, in b0: bool, in i32s_0: i32, in u32s_0: u32, in b1: bool, in b2: bool, out u32s_1: u32);
sift_pg_base::pg_leaf!(EntryLocator, sift_entry_pg_locator, call(err: *mut SiftErrBuf) -> SiftStatus, in p0: *mut sift_abi::HostRel, out u32s_0: u32, out u32s_1: u32, out u32s_2: u32, out u32s_3: u32, out u32s_4: u32, out u32s_5: u32, out i32s_0: i32, out b0: bool, out b1: bool, out b2: bool, out p1: *mut core::ffi::c_char, out p2: *mut sift_abi::HostMemCtx);
sift_pg_base::pg_leaf!(EntryRelationInfo, sift_entry_pg_relation_info, call(err: *mut SiftErrBuf) -> SiftStatus, in u32s_0: u32, out b0: bool, out u32s_1: u32, out u32s_2: u32);
sift_pg_base::pg_leaf!(EntryDatabase, sift_entry_pg_database, call(err: *mut SiftErrBuf) -> SiftStatus, out b0: bool, in u32s_0: u32);
sift_pg_base::pg_leaf!(EntryTablespace, sift_entry_pg_tablespace, call(err: *mut SiftErrBuf) -> SiftStatus, in u32s_1: u32, out b0: bool, in u32s_2: u32);
sift_pg_base::pg_leaf!(EntryMetaFormat, sift_entry_pg_meta_format, call(err: *mut SiftErrBuf) -> SiftStatus, in p0: *mut sift_abi::HostRel, out u32s_0: u32, out u32s_1: u32, out b0: bool, in b1: bool, out u32s_2: u32);
sift_pg_base::pg_leaf!(EntryQuarantineInfo, sift_entry_pg_quarantine_info, call(err: *mut SiftErrBuf) -> SiftStatus, out b0: bool, in p0: *mut sift_abi::HostRel, out i32s_0: i32, in p1: *mut core::ffi::c_char, in u64s_0: u64);
sift_pg_base::pg_leaf!(EntryQuarantineMark, sift_entry_pg_quarantine_mark, call(err: *mut SiftErrBuf) -> SiftStatus, in p0: *mut sift_abi::HostRel, in i32s_1: i32, in p2: *mut core::ffi::c_char);
sift_pg_base::pg_leaf!(EntryQuarantineWorker, sift_entry_pg_quarantine_worker, call(err: *mut SiftErrBuf) -> SiftStatus, in i32s_0: i32, out u32s_0: u32, out p0: *mut c_void, out p1: *mut c_void, out b0: bool, out i32s_1: i32, in u64s_0: u64);
sift_pg_base::pg_leaf!(EntrySharedStruct, sift_entry_pg_shared_struct, call(err: *mut SiftErrBuf) -> SiftStatus, out p2: *mut c_void, in p0: *mut core::ffi::c_char, in u64s_0: u64, out b2: bool);
sift_pg_base::pg_leaf!(EntryNamedSegment, sift_entry_pg_named_segment, call(err: *mut SiftErrBuf) -> SiftStatus, out p2: *mut u8, in p0: *mut core::ffi::c_char, in u64s_0: u64, in init: Option<unsafe extern "C" fn(*mut c_void, *mut c_void)>, out b0: bool);
sift_pg_base::pg_leaf!(EntryOwnerState, sift_entry_pg_owner_state, call(err: *mut SiftErrBuf) -> SiftStatus, in i32s_0: i32, out p2: *mut ResourceOwnerData, out p3: *mut ResourceOwnerData, in b0: bool);
sift_pg_base::pg_leaf!(EntrySegmentOpen, sift_entry_pg_segment_open, call(err: *mut SiftErrBuf) -> SiftStatus, in b0: bool, in i32s_0: i32, in u32s_0: u32, in p0: *mut core::ffi::c_char, in u64s_0: u64, out p4: *mut sift_abi::handles::DsmSegment);
sift_pg_base::pg_leaf!(EntrySegmentPin, sift_entry_pg_segment_pin, call(err: *mut SiftErrBuf) -> SiftStatus, in b0: bool, in p4: *mut sift_abi::handles::DsmSegment, in init: Option<unsafe extern "C" fn(*mut c_void, *mut c_void)>, in users: *mut core::sync::atomic::AtomicU32, in b1: bool);
sift_pg_base::pg_leaf!(EntryAreaAttach, sift_entry_pg_area_attach, call(err: *mut SiftErrBuf) -> SiftStatus, in u32s_0: u32, out p0: *mut sift_abi::PgDsaArea);
sift_pg_base::pg_leaf!(EntryAreaUnpin, sift_entry_pg_area_unpin, call(err: *mut SiftErrBuf) -> SiftStatus, in p0: *mut sift_abi::PgDsaArea);
sift_pg_base::pg_leaf!(EntrySubtransaction, sift_entry_pg_subtransaction, call(err: *mut SiftErrBuf) -> SiftStatus, in p6: *mut c_void, in p7: *mut c_void, out b2: bool, in p3: *mut core::ffi::c_char, in u64s_1: u64, in p4: *mut core::ffi::c_char, in u64s_2: u64);
sift_pg_base::pg_leaf!(EntryInitLock, sift_entry_pg_init_lock, call(err: *mut SiftErrBuf) -> SiftStatus, in i32s_0: i32, in b0: bool, out i32s_1: i32, in p0: *mut core::ffi::c_char, in p1: *mut core::ffi::c_char);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct PgConfigEnumEntry {
    pub name: *const c_char,
    pub val: c_int,
    pub hidden: bool,
}
unsafe impl Sync for PgConfigEnumEntry {}
pub const ERRCODE_OUT_OF_MEM: i32 = 8389;
pub const ERRCODE_FEATURE_NOT_SUPP: i32 = 1088;
pub const ERRCODE_SERIALIZATION_FAIL: i32 = 16777220;
