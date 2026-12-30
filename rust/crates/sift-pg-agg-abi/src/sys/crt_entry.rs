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
sift_pg_base::pg_status! {
    fn sift_entry_pg_quarantine_set(p0: *mut *mut sift_abi::PgNode, b0: bool, u64s_0: u64);
    fn sift_entry_pg_quarantine_area(p0: *mut sift_abi::HostMemCtx, p1: *mut *mut sift_abi::PgDsaArea, b0: bool, i32s_0: i32, u32s_0: u32, b1: bool, b2: bool, u32s_1: *mut u32);
    fn sift_entry_pg_locator(p0: *mut sift_abi::HostRel, u32s_0: *mut u32, u32s_1: *mut u32, u32s_2: *mut u32, u32s_3: *mut u32, u32s_4: *mut u32, u32s_5: *mut u32, i32s_0: *mut i32, b0: *mut bool, b1: *mut bool, b2: *mut bool, p1: *mut *mut c_char, p2: *mut *mut sift_abi::HostMemCtx);
    fn sift_entry_pg_relation_info(u32s_0: u32, b0: *mut bool, u32s_1: *mut u32, u32s_2: *mut u32);
    fn sift_entry_pg_database(b0: *mut bool, u32s_0: u32);
    fn sift_entry_pg_tablespace(u32s_1: u32, b0: *mut bool, u32s_2: u32);
    fn sift_entry_pg_meta_format(p0: *mut sift_abi::HostRel, u32s_0: *mut u32, u32s_1: *mut u32, b0: *mut bool, b1: bool, u32s_2: *mut u32);
    fn sift_entry_pg_quarantine_info(b0: *mut bool, p0: *mut sift_abi::HostRel, i32s_0: *mut i32, p1: *mut c_char, u64s_0: u64);
    fn sift_entry_pg_quarantine_mark(p0: *mut sift_abi::HostRel, i32s_1: i32, p2: *mut c_char);
    fn sift_entry_pg_quarantine_worker(i32s_0: i32, u32s_0: *mut u32, p0: *mut *mut sift_abi::PgNode, p1: *mut *mut sift_abi::PgNode, b0: *mut bool, i32s_1: *mut i32, u64s_0: u64);
}

#[derive(Debug, Default, Copy, Clone)]
pub struct RelLocatorInfo {
    pub db: u32,
    pub spc: u32,
    pub rel: u32,
    pub oid: u32,
    pub am: u32,
    pub heap_oid: u32,
    pub kind: i32,
    pub is_temp: bool,
    pub is_ready: bool,
    pub is_unique: bool,
    pub name: *mut c_char,
    pub index_cxt: *mut sift_abi::HostMemCtx,
}

#[derive(Debug, Default, Copy, Clone)]
pub struct QuarantineWorkerRes {
    pub u32_val: u32,
    pub p0: *mut sift_abi::PgNode,
    pub p1: *mut sift_abi::PgNode,
    pub b0: bool,
    pub i32_val: i32,
}

pub unsafe fn entry_pg_quarantine_set(
    create: bool,
    size: u64,
) -> Result<*mut sift_abi::PgNode, sift_host::SiftError> {
    let mut out = core::ptr::null_mut();
    unsafe { sift_pg_base::host_result!(sift_entry_pg_quarantine_set(&mut out, create, size)) }?;
    Ok(out)
}

pub unsafe fn entry_pg_quarantine_area(
    cx: *mut sift_abi::HostMemCtx,
    mut dsa: *mut sift_abi::PgDsaArea,
    create: bool,
    tranche: i32,
    handle: u32,
    pin: bool,
    attach: bool,
) -> Result<(*mut sift_abi::PgDsaArea, u32), sift_host::SiftError> {
    let mut out_handle = 0u32;
    unsafe {
        sift_pg_base::host_result!(sift_entry_pg_quarantine_area(
            cx,
            &mut dsa,
            create,
            tranche,
            handle,
            pin,
            attach,
            &mut out_handle
        ))
    }?;
    Ok((dsa, out_handle))
}

pub unsafe fn entry_pg_locator(rel: *mut sift_abi::HostRel) -> RelLocatorInfo {
    let (mut info, mut eb) = (RelLocatorInfo::default(), SiftErrBuf::default());
    let _ = unsafe {
        sift_entry_pg_locator(
            rel,
            &mut info.db,
            &mut info.spc,
            &mut info.rel,
            &mut info.oid,
            &mut info.am,
            &mut info.heap_oid,
            &mut info.kind,
            &mut info.is_temp,
            &mut info.is_ready,
            &mut info.is_unique,
            &mut info.name,
            &mut info.index_cxt,
            &mut eb,
        )
    };
    info
}

pub unsafe fn entry_pg_relation_info(
    index_oid: u32,
) -> Result<(bool, u32, u32), sift_host::SiftError> {
    let (mut found, mut rel, mut spc) = (false, 0u32, 0u32);
    unsafe {
        sift_pg_base::host_result!(sift_entry_pg_relation_info(
            index_oid, &mut found, &mut rel, &mut spc
        ))
    }?;
    Ok((found, rel, spc))
}

pub unsafe fn entry_pg_database(db: u32) -> Result<bool, sift_host::SiftError> {
    let mut exists = false;
    unsafe { sift_pg_base::host_result!(sift_entry_pg_database(&mut exists, db)) }?;
    Ok(exists)
}

pub unsafe fn entry_pg_tablespace(spc: u32, rel: u32) -> Result<bool, sift_host::SiftError> {
    let mut live = false;
    unsafe { sift_pg_base::host_result!(sift_entry_pg_tablespace(spc, &mut live, rel)) }?;
    Ok(live)
}

pub unsafe fn entry_pg_meta_format(
    rel: *mut sift_abi::HostRel,
    live: bool,
) -> Result<(u32, u32, bool, u32), sift_host::SiftError> {
    let (mut u0, mut u1, mut b0, mut u2) = (0u32, 0u32, false, 0u32);
    unsafe {
        sift_pg_base::host_result!(sift_entry_pg_meta_format(
            rel, &mut u0, &mut u1, &mut b0, live, &mut u2
        ))
    }?;
    Ok((u0, u1, b0, u2))
}

pub unsafe fn entry_pg_quarantine_info(
    rel: *mut sift_abi::HostRel,
    reason_out: *mut c_char,
    cap: u64,
) -> Result<(bool, i32), sift_host::SiftError> {
    let (mut found, mut code) = (false, 0i32);
    unsafe {
        sift_pg_base::host_result!(sift_entry_pg_quarantine_info(
            &mut found, rel, &mut code, reason_out, cap
        ))
    }?;
    Ok((found, code))
}

pub unsafe fn entry_pg_quarantine_mark(
    rel: *mut sift_abi::HostRel,
    code: i32,
    reason: *mut c_char,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_pg_base::host_result!(sift_entry_pg_quarantine_mark(rel, code, reason)) }
}

pub unsafe fn entry_pg_quarantine_worker(
    op: i32,
    u32_val: u32,
    p0: *mut sift_abi::PgNode,
    p1: *mut sift_abi::PgNode,
    u64_val: u64,
) -> Result<QuarantineWorkerRes, sift_host::SiftError> {
    let mut res = QuarantineWorkerRes {
        u32_val,
        p0,
        p1,
        b0: false,
        i32_val: 0,
    };
    unsafe {
        sift_pg_base::host_result!(sift_entry_pg_quarantine_worker(
            op,
            &mut res.u32_val,
            &mut res.p0,
            &mut res.p1,
            &mut res.b0,
            &mut res.i32_val,
            u64_val
        ))
    }?;
    Ok(res)
}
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
