use super::{SiftErrBuf, SiftError, SiftStatus};
use crate::types::CSiftF2Store;
use core::ffi::c_void;
use sift_pg_base::sys::pg::{ExprState, TableScanDescData};

pub type IndexBuildCallback = unsafe extern "C" fn(
    *mut sift_abi::HostRel,
    *mut sift_abi::ffi::CItemPointerData,
    *mut usize,
    *mut bool,
    bool,
    *mut u8,
);
pub type LeaseGrow = unsafe extern "C" fn(*mut u8, u64, *mut u64) -> u64;
pub type TablePathVisit = unsafe extern "C" fn(*mut u8, *const core::ffi::c_char, *const core::ffi::c_char);
pub type OptionVisit = unsafe extern "C" fn(*const core::ffi::c_char, *const core::ffi::c_char, *mut u8);

#[repr(C)]
#[derive(Debug)]
pub struct F2CdFbCtx {
    _opaque: core::cell::UnsafeCell<[u8; 0]>,
}

#[derive(Debug, Default)]
pub struct SlotDesc {
    pub differs: bool,
    pub natts: u32,
}
pg_try! {
    create_slot(in_relation: *mut sift_abi::HostRel) -> *mut sift_abi::HostSlot => sift_pg_sys::pg::table_slot_create(in_relation.cast(), core::ptr::null_mut()).cast();
    scan_next(in_scan: *mut TableScanDescData, in_slot: *mut sift_abi::HostSlot) -> bool => sift_pg_sys::pg::table_scan_getnextslot(in_scan, sift_pg_sys::pg::ScanDirection::ForwardScanDirection, in_slot.cast());
    end_table_scan(in_scan: *mut TableScanDescData) => sift_pg_sys::pg::table_endscan(in_scan);
    index_progress(in_delta: i64) => sift_pg_sys::pg::pgstat_progress_parallel_incr_param(sift_pg_sys::pg::PROGRESS_CREATEIDX_TUPLES_DONE, in_delta);
    apply_key_order(in_relation: *mut sift_abi::HostRel, in_store: *mut CSiftF2Store) => crate::am::opts::sift_tbl_f2_apply_key_order(in_relation.as_ref(), in_store.as_mut());
    slot_all(in_slot: *mut sift_abi::HostSlot) => {
        let s = in_slot.cast::<sift_pg_sys::pg::TupleTableSlot>();
        let natts = (*(*s).tts_tupleDescriptor).natts;
        if i32::from((*s).tts_nvalid) < natts { sift_pg_sys::pg::slot_getsomeattrs_int(s, natts); }
    };
    slot_desc(in_relation: *mut sift_abi::HostRel, in_slot: *mut sift_abi::HostSlot) -> SlotDesc => {
        let desc = (*in_slot.cast::<sift_pg_sys::pg::TupleTableSlot>()).tts_tupleDescriptor;
        SlotDesc { differs: desc != (*in_relation.cast::<sift_pg_sys::pg::RelationData>()).rd_att, natts: (*desc).natts as u32 }
    };
    has_missing(in_slot: *mut sift_abi::HostSlot, in_number: i32) -> bool => (*sift_pg_sys::pg::TupleDescAttr((*in_slot.cast::<sift_pg_sys::pg::TupleTableSlot>()).tts_tupleDescriptor, (in_number - 1) as usize)).atthasmissing;
    fill_missing(in_slot: *mut sift_abi::HostSlot, in_number: i32) => {
        let s = in_slot.cast::<sift_pg_sys::pg::TupleTableSlot>();
        let idx = (in_number - 1) as usize;
        let vals = sift_pg_base::guard::opt_slice_mut((*s).tts_values, idx + 1);
        let nulls = sift_pg_base::guard::opt_slice_mut((*s).tts_isnull, idx + 1);
        vals[idx] = sift_pg_sys::pg::getmissingattr((*s).tts_tupleDescriptor, in_number, &mut nulls[idx]);
    };
    attr_bitmap(in_attrs: *const i16, in_count: u32) -> *mut sift_abi::PgBitmapset => {
        let mut s: *mut sift_abi::PgBitmapset = core::ptr::null_mut();
        for &a in sift_pg_base::guard::opt_slice(in_attrs, in_count as usize) {
            s = sift_pg_base::pg::server::bms_add_member(s, i32::from(a) + 7);
        }
        s
    };
    serial_out(in_relation: *mut sift_abi::HostRel, in_xid: u32, in_snapshot: *mut sift_abi::HostSnap) => sift_pg_sys::pg::CheckForSerializableConflictOut(in_relation.cast(), in_xid, in_snapshot.cast());
    serial_rel(in_relation: *mut sift_abi::HostRel, in_snapshot: *mut sift_abi::HostSnap) => if sift_pg_sys::pg::XactIsoLevel == sift_pg_sys::pg::XACT_SERIALIZABLE { sift_pg_base::pg::server::PredicateLockRelation(in_relation, in_snapshot); };
    rel_gone(in_oid: u32, in_number: u32) -> bool => {
        let tup = sift_pg_sys::pg::SearchSysCache1(sift_pg_sys::pg::SysCacheIdentifier::RELOID, in_oid as usize);
        if tup.is_null() { true } else { let g = (*sift_pg_sys::pg::GETSTRUCT::<sift_pg_sys::pg::FormData_pg_class>(tup)).relfilenode != in_number; sift_pg_sys::pg::ReleaseSysCache(tup); g }
    };
    rel_natts_host(in_relation: *mut sift_abi::HostRel) -> u64 => (*(*in_relation.cast::<sift_pg_sys::pg::RelationData>()).rd_att).natts as u64;
    top_xact_cx() -> *mut sift_abi::HostMemCtx => sift_pg_sys::pg::TopTransactionContext.cast();
    top_fxid() -> u64 => sift_pg_sys::pg::GetTopFullTransactionId().value;
    top_fxid_if_assigned() -> u64 => sift_pg_sys::pg::GetTopFullTransactionIdIfAny().value;
    xact_xmin() -> u32 => sift_pg_sys::pg::TransactionXmin;
    isolation_xact_snap() -> bool => sift_pg_sys::pg::XactIsoLevel >= sift_pg_sys::pg::XACT_REPEATABLE_READ;
    latest_snap() -> *mut sift_abi::HostSnap => sift_pg_sys::pg::GetLatestSnapshot().cast();
    lock_page_acquire(in_dbid: u32, in_relid: u32, in_blk: u32, in_mode: i32, in_dontwait: bool, in_top: bool) -> bool => {
        let tag = sift_pg_sys::pg::LOCKTAG { locktag_field1: in_dbid, locktag_field2: in_relid, locktag_field3: in_blk, locktag_field4: 0, locktag_type: sift_pg_sys::pg::LOCKTAG_PAGE as u8, locktag_lockmethodid: 1 };
        let cur = sift_pg_sys::pg::CurrentResourceOwner;
        if in_top { sift_pg_sys::pg::CurrentResourceOwner = sift_pg_sys::pg::TopTransactionResourceOwner; }
        let res = sift_pg_sys::pg::LockAcquire(&raw const tag, in_mode, false, in_dontwait);
        sift_pg_sys::pg::CurrentResourceOwner = cur;
        res != sift_pg_sys::pg::LockAcquireResult::LOCKACQUIRE_NOT_AVAIL
    };
    lock_page_release(in_dbid: u32, in_relid: u32, in_blk: u32, in_mode: i32) => {
        let tag = sift_pg_sys::pg::LOCKTAG { locktag_field1: in_dbid, locktag_field2: in_relid, locktag_field3: in_blk, locktag_field4: 0, locktag_type: sift_pg_sys::pg::LOCKTAG_PAGE as u8, locktag_lockmethodid: 1 };
        let _ = sift_pg_sys::pg::LockRelease(&raw const tag, in_mode, false);
    };
    xact_wait(in_xid: u32) => sift_pg_sys::pg::XactLockTableWait(in_xid, core::ptr::null_mut(), core::ptr::null_mut(), sift_pg_sys::pg::XLTW_Oper(0));
    xact_wait_tuple(in_rel: *mut sift_abi::HostRel, in_xmax: u32, in_tid: u64) => {
        let mut wf = sift_pg_sys::pg::ItemPointerData { ip_blkid: sift_pg_sys::pg::BlockIdData { bi_hi: ((in_tid >> 32) & 0xFFFF) as u16, bi_lo: ((in_tid >> 16) & 0xFFFF) as u16 }, ip_posid: (in_tid & 0xFFFF) as u16 };
        sift_pg_sys::pg::XactLockTableWait(in_xmax, in_rel.cast(), &raw mut wf, sift_pg_sys::pg::XLTW_Oper(3));
    };
}
#[derive(Debug, Default)]
pub struct CreateRel {
    pub xmin: u32,
    pub oldest: u32,
}
#[derive(Debug, Default)]
pub struct RelBlocks {
    pub blocks: u32,
    pub tuples: i64,
}
#[derive(Debug, Default)]
pub struct RewriteInfo {
    pub xid: u32,
    pub oldest: u32,
    pub major: u32,
}
#[derive(Debug)]
pub struct BeginTableScan {
    pub scan: *mut TableScanDescData,
    pub owned: *mut sift_abi::HostSnap,
}
impl Default for BeginTableScan {
    fn default() -> Self {
        Self { scan: core::ptr::null_mut(), owned: core::ptr::null_mut() }
    }
}
#[derive(Debug, Default)]
pub struct SelfVisible {
    pub xmin: u32,
    pub cmin: u32,
    pub dead: bool,
    pub xmax: u32,
    pub cmax: u32,
}
#[derive(Debug)]
pub struct IndexSetup {
    pub estate: *mut sift_abi::PgExecutorState,
    pub pred: *mut ExprState,
    pub concurrent: bool,
    pub unique: bool,
    pub other: bool,
    pub derived: u32,
}
impl Default for IndexSetup {
    fn default() -> Self {
        Self {
            estate: core::ptr::null_mut(),
            pred: core::ptr::null_mut(),
            concurrent: false,
            unique: false,
            other: false,
            derived: 0,
        }
    }
}
#[derive(Debug, Default)]
pub struct ValidateNext {
    pub ok: bool,
    pub key: u64,
}
#[derive(Debug, Default)]
pub struct SampleNextBlock {
    pub ok: bool,
    pub block: u32,
}
#[derive(Debug, Default)]
pub struct BitmapPage {
    pub ok: bool,
    pub block: u32,
    pub lossy: bool,
    pub recheck: bool,
    pub count: u32,
}
#[derive(Debug, Default)]
pub struct AttrLayout {
    pub flags: u64,
    pub kind: u32,
    pub typid: u32,
    pub scale: u8,
}
#[derive(Debug)]
pub struct AlterCmd {
    pub ok: bool,
    pub kind: u32,
    pub name: *const core::ffi::c_char,
    pub def: *mut sift_abi::PgNode,
    pub default_am: *const core::ffi::c_char,
}
impl Default for AlterCmd {
    fn default() -> Self {
        Self { ok: false, kind: 0, name: core::ptr::null(), def: core::ptr::null_mut(), default_am: core::ptr::null() }
    }
}
#[derive(Debug)]
pub struct AlterType {
    pub base: u32,
    pub attnum: i16,
    pub flags: u32,
    pub rewrites: bool,
    pub kind: *const core::ffi::c_char,
    pub quoted: *const core::ffi::c_char,
}
impl Default for AlterType {
    fn default() -> Self {
        Self { base: 0, attnum: 0, flags: 0, rewrites: false, kind: core::ptr::null(), quoted: core::ptr::null() }
    }
}
#[derive(Debug, Default)]
pub struct AfterDdl {
    pub table: bool,
    pub schema: bool,
    pub alter: bool,
}
#[derive(Debug, Default)]
pub struct LeaseVblock {
    pub first: u64,
    pub got: u64,
}
#[derive(Debug, Default)]
pub struct MetaShm {
    pub total: u64,
    pub visible: u32,
    pub frozen: u32,
}
#[derive(Debug)]
pub struct DefAttr {
    pub flags: u64,
    pub name: *const core::ffi::c_char,
}
impl Default for DefAttr {
    fn default() -> Self {
        Self { flags: 0, name: core::ptr::null() }
    }
}
#[derive(Debug, Default)]
pub struct MissingCell {
    pub is_null: bool,
    pub datum: usize,
}
#[derive(Debug)]
pub struct VmPage {
    pub buffer: i32,
    pub page: *mut u8,
    pub ok: bool,
}
impl Default for VmPage {
    fn default() -> Self {
        Self { buffer: 0, page: core::ptr::null_mut(), ok: false }
    }
}
#[derive(Debug, Default)]
pub struct CdEnv {
    pub compl: u64,
    pub pages: u64,
    pub nest: u32,
    pub holdoff: u32,
    pub serial: bool,
    pub xmin: i64,
}
#[derive(Debug)]
pub struct FlushIndexes {
    pub indexes: *mut *mut sift_abi::HostRel,
    pub count: u32,
}
impl Default for FlushIndexes {
    fn default() -> Self {
        Self { indexes: core::ptr::null_mut(), count: 0 }
    }
}
pub use super::host_ddl::*;
pub use super::host_exec::*;
pub use super::host_vm::*;
pg_call!(spill_create(in_rows: *const u8, in_bytes: u64) -> *mut sift_abi::HostBufFile => sift_table_pg_spill_create);
pg_call!(spill_append(in_slot: *mut *mut sift_abi::HostBufFile, in_rows: *const u8, in_bytes: u64) => sift_table_pg_spill_append);
pg_call!(spill_rewind(in_file: *mut sift_abi::HostBufFile, in_aborting: bool) -> bool => sift_table_pg_spill_rewind);
pg_call!(spill_read(in_file: *mut sift_abi::HostBufFile, in_dst: *mut u8, in_bytes: u64, in_aborting: bool) -> u64 => sift_table_pg_spill_read);
pg_call!(spill_close(in_file: *mut sift_abi::HostBufFile) => sift_table_pg_spill_close);
pg_call!(spill_reset() => sift_table_pg_spill_reset);
pg_call!(cur_fxid() -> u64 => sift_table_pg_cur_fxid);
pg_call!(lock_2pc_acquire(in_dbid: u32, in_relid: u32, in_tid: u64, in_mode: i32, in_first: bool) => sift_table_pg_lock_2pc_acquire);
pg_call!(lock_2pc_present(in_dbid: u32, in_relid: u32) -> bool => sift_table_pg_lock_2pc_present);
pg_call!(lock_2pc_probe(in_dbid: u32, in_relid: u32, in_tid: u64, in_mode: i32, in_tmfd: *mut crate::leaf::lock::TM_FailureData) -> bool => sift_table_pg_lock_2pc_probe);
pg_call!(mx_read(in_mx: u32, in_members: *mut *mut crate::common::CMultiXactMember) -> i32 => sift_table_pg_mx_read);
pg_call!(mx_grow(in_base: u32, in_first: u32, in_first_st: u32, in_st: u32) -> u32 => sift_table_pg_mx_grow);
pg_call!(rowlock_gucs() -> RowlockGucs { buckets: u64, backends: u64, proc: u32, prepared: u64, cache: i64 } => sift_table_pg_rowlock_gucs);
pg_call!(ovf_dsa_area(in_handle: *mut core::sync::atomic::AtomicU32, in_tranche: i32, in_init: bool, in_create: bool) -> *mut sift_abi::PgDsaArea => sift_table_pg_ovf_dsa_area);
pg_call!(cd_read_page(in_read: unsafe extern "C" fn(*mut c_void, u32, *mut core::ffi::c_char) -> *const core::ffi::c_char, in_ctx: *mut c_void, in_blk: u32, in_dst: *mut core::ffi::c_char) -> *const core::ffi::c_char => sift_table_pg_cd_read_page);
pg_call!(cd_visible(in_visible: unsafe extern "C" fn(*mut c_void, u32, u32) -> bool, in_ctx: *mut c_void, in_xmin: u32, in_cid: u32) -> bool => sift_table_pg_cd_visible);
pg_call!(cd_watch(in_call: unsafe extern "C" fn(*mut c_void, u32, *const core::ffi::c_char, u32) -> bool, in_state: *mut c_void, in_blk: u32, in_page: *const core::ffi::c_char, in_from: u32) -> bool => sift_table_pg_cd_watch);
pg_call!(cd_reverse(in_call: unsafe extern "C" fn(*mut c_void, *const core::ffi::c_char, i32), in_state: *mut c_void, in_page: *const core::ffi::c_char, in_depth: i32) => sift_table_pg_cd_reverse);
pg_call!(cd_trail_page(in_call: unsafe extern "C" fn(*mut c_void, i32, *mut u32, *mut u32) -> *const core::ffi::c_char, in_trail: *mut c_void, in_i: i32) -> CdTrailPage { first: u32, nrec: u32, page: *const core::ffi::c_char } => sift_table_pg_cd_trail_page);
pg_call!(cd_page_src(in_page: unsafe extern "C" fn(*mut c_void, i32, *mut u32) -> *const core::ffi::c_char, in_ctx: *mut c_void, in_idx: i32) -> CdPageSrc { nrec: u32, page: *const core::ffi::c_char } => sift_table_pg_cd_page_src);
pg_call!(cd_chain_out(in_call: unsafe extern "C" fn(*mut c_void, *mut crate::cd::compact::CSiftColDeltaBatch), in_state: *mut c_void, in_batch: *mut crate::cd::compact::CSiftColDeltaBatch) => sift_table_pg_cd_chain_out);
