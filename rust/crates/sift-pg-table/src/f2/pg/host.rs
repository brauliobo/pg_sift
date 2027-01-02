use super::{SiftErrBuf, SiftError, SiftStatus};
use crate::leaf::scan_prune::CSiftTblF2Parallel;
use crate::types::{CSiftDictPredCache, CSiftF2GranuleBuf, CSiftF2PartPin, CSiftF2Store, CSiftPart};
use core::ffi::c_void;
use sift_abi::handles::{SiftColPred, SiftColShredAdapter, SiftPartDict};
use sift_f2_manifest::wire::SiftColMetaPageData;
use sift_pg_base::abi::sift_types::{CSiftCell, SiftGranuleDict};
use sift_pg_base::sys::pg::{AlterTableStmt, ExprState, SampleScanState, TableScanDescData, ValidateIndexState};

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
        *(*s).tts_values.add(idx) = sift_pg_sys::pg::getmissingattr((*s).tts_tupleDescriptor, in_number, (*s).tts_isnull.add(idx));
    };
    attr_bitmap(in_attrs: *const i16, in_count: u32) -> *mut sift_abi::PgBitmapset => {
        let mut s: *mut sift_abi::PgBitmapset = core::ptr::null_mut();
        for i in 0..in_count as usize { s = sift_pg_base::pg::server::bms_add_member(s, i32::from(*in_attrs.add(i)) + 7); }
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
pg_call!(create_rel(
    in_locator: *const sift_abi::ffi::CRelFileLocator,
    in_persistence: core::ffi::c_char,
    in_compat: u64
) -> CreateRel { xmin: u32, oldest: u32 } => sift_table_pg_create_rel);
pg_call!(init_table_meta(
    in_relation: *mut sift_abi::HostRel,
    in_locator: *const sift_abi::ffi::CRelFileLocator,
    in_persistence: core::ffi::c_char,
    in_compat: u64
) => sift_table_pg_init_table_meta);
pg_call!(rel_blocks(
    in_relation: *mut sift_abi::HostRel,
    in_widths: *mut i32
) -> RelBlocks { blocks: u32, tuples: i64 } => sift_table_pg_rel_blocks);
pg_call!(top_xid(in_xid: u32) -> u32 => sift_table_pg_top_xid);
pg_call!(rewrite_info(in_relation: *mut sift_abi::HostRel) -> RewriteInfo { xid: u32, oldest: u32, major: u32 } => sift_table_pg_rewrite_info);
pg_call!(begin_table_scan(
    in_relation: *mut sift_abi::HostRel,
    in_snapshot: *mut sift_abi::HostSnap,
    in_kind: u32,
    in_strategy: bool,
    in_sync: bool
) -> BeginTableScan { scan: *mut TableScanDescData, owned: *mut sift_abi::HostSnap } => sift_table_pg_begin_table_scan);
pg_call!(fetch_version(
    in_relation: *mut sift_abi::HostRel,
    in_tid: u64,
    in_snapshot: *mut sift_abi::HostSnap,
    in_slot: *mut sift_abi::HostSlot
) -> bool => sift_table_pg_fetch_version);
pg_call!(self_visible(
    in_relation: *mut sift_abi::HostRel,
    in_slot: *mut sift_abi::HostSlot
) -> SelfVisible { xmin: u32, cmin: u32, dead: bool, xmax: u32, cmax: u32 } => sift_table_pg_self_visible);
pg_call!(index_setup(
    in_relation: *mut sift_abi::HostRel,
    in_info: *mut sift_abi::PgIndexInfo,
    in_index: *mut sift_abi::HostRel,
    in_slot: *mut sift_abi::HostSlot
) -> IndexSetup {
    estate: *mut sift_abi::PgExecutorState,
    pred: *mut ExprState,
    concurrent: bool,
    unique: bool,
    other: bool,
    derived: u32
} => sift_table_pg_index_setup);
pg_call!(index_teardown(in_info: *mut sift_abi::PgIndexInfo, in_estate: *mut sift_abi::PgExecutorState, in_broken: bool) => sift_table_pg_index_teardown);
pg_call!(index_row(
    in_relation: *mut sift_abi::HostRel,
    in_estate: *mut sift_abi::PgExecutorState,
    in_pred: *mut ExprState,
    in_info: *mut sift_abi::PgIndexInfo,
    in_slot: *mut sift_abi::HostSlot,
    in_callback: Option<IndexBuildCallback>,
    in_index: *mut sift_abi::HostRel,
    in_state: *mut u8,
    in_validate: u32,
    in_alive: bool
) -> bool => sift_table_pg_index_row);
pg_call!(validate_next(in_state: *mut ValidateIndexState) -> ValidateNext { ok: bool, key: u64 } => sift_table_pg_validate_next);
pg_call!(validate_count(in_state: *mut ValidateIndexState, in_htups: u64, in_inserted: u64) => sift_table_pg_validate_count);
pg_call!(sample_next_block(
    in_state: *mut SampleScanState,
    in_block: u32
) -> SampleNextBlock { ok: bool, block: u32 } => sift_table_pg_sample_next_block);
pg_call!(sample_next_tuple(in_state: *mut SampleScanState, in_block: u32, in_max: u16) -> u16 => sift_table_pg_sample_next_tuple);
pg_call!(bitmap_page(
    in_scan: *mut TableScanDescData,
    in_offsets: *mut u16
) -> BitmapPage { ok: bool, block: u32, lossy: bool, recheck: bool, count: u32 } => sift_table_pg_bitmap_page);
pg_call!(attr_layout(
    in_relation: *mut sift_abi::HostRel,
    in_number: i32
) -> AttrLayout { flags: u64, kind: u32, typid: u32, scale: u8 } => sift_table_pg_attr_layout);
pg_call!(index_oids(
    in_relation: *mut sift_abi::HostRel,
    out_oids: *mut u32,
    in_capacity: u32
) -> u32 => sift_table_pg_index_oids);
pg_call!(hot_index(
    in_store: *mut CSiftF2Store,
    in_index: u32,
    in_attrs: *mut sift_abi::PgBitmapset
) -> *mut sift_abi::PgBitmapset => sift_table_pg_hot_index);
pg_call!(store_index_attrs(in_relation: *mut sift_abi::HostRel, in_store: *mut CSiftF2Store) => sift_table_pg_store_index_attrs);
pg_call!(drop_derived(in_index: u32) -> bool => sift_table_pg_drop_derived);
pg_call!(scope_attrs(
    in_relation: *mut sift_abi::HostRel,
    in_store: *const CSiftF2Store,
    in_index: u32,
    in_attrs: *mut sift_abi::PgBitmapset
) -> *mut sift_abi::PgBitmapset => sift_table_pg_scope_attrs);
pg_call!(test_open(in_oid: u32, in_mode: i32, in_require: bool) -> *mut sift_abi::HostRel => sift_table_pg_test_open);
pg_call!(alter_cmd(
    in_stmt: *mut AlterTableStmt,
    in_index: i32
) -> AlterCmd {
    ok: bool,
    kind: u32,
    name: *const core::ffi::c_char,
    def: *mut sift_abi::PgNode,
    default_am: *const core::ffi::c_char
} => sift_table_pg_alter_cmd);
pg_call!(not_null_name(in_relation: *mut sift_abi::HostRel, in_column: *const core::ffi::c_char) -> *const core::ffi::c_char => sift_table_pg_not_null_name);
pg_call!(alter_type(
    in_relation: *mut sift_abi::HostRel,
    in_def: *mut sift_abi::PgNode,
    in_column: *const core::ffi::c_char
) -> AlterType {
    base: u32,
    attnum: i16,
    flags: u32,
    rewrites: bool,
    kind: *const core::ffi::c_char,
    quoted: *const core::ffi::c_char
} => sift_table_pg_alter_type);
pg_call!(after_ddl(
    in_relation: *mut sift_abi::HostRel,
    in_stmt: *mut sift_abi::PgNode
) -> AfterDdl { table: bool, schema: bool, alter: bool } => sift_table_pg_after_ddl);
pg_call!(insert_triggers(in_relation: *mut sift_abi::HostRel) -> bool => sift_table_pg_insert_triggers);
pg_call!(lease_vblock(
    in_relation: *mut sift_abi::HostRel,
    in_want: u64,
    in_min: u64,
    in_grow: LeaseGrow,
    in_arg: *mut u8
) -> LeaseVblock { first: u64, got: u64 } => sift_table_pg_lease_vblock);
pg_call!(log_key(
    in_relation: *mut sift_abi::HostRel,
    in_new: *mut sift_abi::HostSlot,
    in_old: *mut sift_abi::HostSlot,
    in_action: u32
) => sift_table_pg_log_key);
pg_call!(single_slot(in_relation: *mut sift_abi::HostRel, in_f2: bool) -> *mut sift_abi::HostSlot => sift_table_pg_single_slot);
pg_call!(datum_equal(
    in_relation: *mut sift_abi::HostRel,
    in_number: i32,
    in_left: usize,
    in_left_null: bool,
    in_right: usize,
    in_right_null: bool
) -> bool => sift_table_pg_datum_equal);
pg_call!(cell_of(
    in_relation: *mut sift_abi::HostRel,
    in_store: *const CSiftF2Store,
    in_slot: *mut sift_abi::HostSlot,
    in_number: i32,
    in_datum: usize,
    out_cell: *mut CSiftCell
) => sift_table_pg_cell_of);
pg_call!(scan_begin_rel(
    in_relation: *mut sift_abi::HostRel,
    in_snapshot: *mut sift_abi::HostSnap,
    in_flags: u32
) -> *mut sift_abi::HostSnap => sift_table_pg_scan_begin_rel);
pg_call!(scan_end_shell(in_scan: *mut TableScanDescData, in_release: bool) => sift_table_pg_scan_end_shell);
pg_call!(parallel_scan(in_relation: *mut sift_abi::HostRel, in_parallel: *mut CSiftTblF2Parallel) => sift_table_pg_parallel_scan);
pg_call!(stream_block(in_stream: *mut sift_abi::HostReadStream) -> u32 => sift_table_pg_stream_block);
pg_call!(gbuf_load(
    in_relation: *mut sift_abi::HostRel,
    in_store: *mut CSiftF2Store,
    in_pin: *mut CSiftF2PartPin,
    in_granule: u32,
    in_sliced: bool,
    in_context: *mut sift_abi::HostMemCtx
) -> *mut CSiftF2GranuleBuf => sift_table_pg_gbuf_load);
pg_call!(str_codes(
    in_granule: *const CSiftF2GranuleBuf,
    in_column: i32,
    out_codes: *mut u32,
    out_nulls: *mut bool,
    out_dict: *mut SiftGranuleDict
) -> bool => sift_table_pg_str_codes);
pg_call!(part_dict(
    in_relation: *mut sift_abi::HostRel,
    in_part: *const CSiftPart,
    in_column: i32
) -> *const SiftPartDict => sift_table_pg_part_dict);
pg_call!(dict_pred(in_pred: *const SiftColPred, in_dict: *const SiftPartDict) -> *mut CSiftDictPredCache => sift_table_pg_dict_pred);
pg_call!(serial_needed(in_relation: *mut sift_abi::HostRel, in_snapshot: *mut sift_abi::HostSnap) -> bool => sift_table_pg_serial_needed);
pg_call!(serial_page(in_relation: *mut sift_abi::HostRel, in_block: u32, in_snapshot: *mut sift_abi::HostSnap) => sift_table_pg_serial_page);
pg_call!(gbuf_hold(in_granule: *mut CSiftF2GranuleBuf) -> *mut CSiftF2GranuleBuf => sift_table_pg_gbuf_hold);
pg_call!(pin_hold(in_pin: *mut CSiftF2PartPin) -> *mut CSiftF2PartPin => sift_table_pg_pin_hold);
pg_call!(gbuf_hold_ref(in_granule: *mut CSiftF2GranuleBuf) -> *mut CSiftF2GranuleBuf => sift_table_pg_gbuf_hold_ref);
pg_call!(meta_shm(
    in_relation: *mut sift_abi::HostRel,
    in_page: *const SiftColMetaPageData
) -> MetaShm { total: u64, visible: u32, frozen: u32 } => sift_table_pg_meta_shm);
pg_call!(pd_lock(in_relation: *mut sift_abi::HostRel, in_block: u32, in_part: u32) -> i32 => sift_table_pg_pd_lock);
pg_call!(gbuf_lazy(
    in_relation: *mut sift_abi::HostRel,
    in_store: *mut CSiftF2Store,
    in_pin: *mut CSiftF2PartPin,
    in_granule: u32
) -> *mut CSiftF2GranuleBuf => sift_table_pg_gbuf_lazy);
pg_call!(allocset(in_parent: *mut sift_abi::HostMemCtx, in_name: *const core::ffi::c_char) -> *mut sift_abi::HostMemCtx => sift_table_pg_allocset);
pg_call!(upgrade_open(in_oid: u32) -> *mut sift_abi::HostRel => sift_table_pg_upgrade_open);
pg_call!(upgrade_peek(in_relation: *mut sift_abi::HostRel) -> u64 => sift_table_pg_upgrade_peek);
pg_call!(upgrade_major(in_relation: *mut sift_abi::HostRel) -> u64 => sift_table_pg_upgrade_major);
pg_call!(upgrade_rewrite(in_relation: *mut sift_abi::HostRel, in_oid: u32, in_oldest: u32) -> f64 => sift_table_pg_upgrade_rewrite);
pg_call!(def_attr(
    in_relation: *mut sift_abi::HostRel,
    in_number: i32
) -> DefAttr { flags: u64, name: *const core::ffi::c_char } => sift_table_pg_def_attr);
pg_call!(missing_cell(
    in_relation: *mut sift_abi::HostRel,
    in_store: *const CSiftF2Store,
    in_context: *mut sift_abi::HostMemCtx,
    in_number: i32,
    in_copy: bool,
    out_cell: *mut CSiftCell
) -> MissingCell { is_null: bool, datum: usize } => sift_table_pg_missing_cell);
pg_call!(table_paths(in_oid: u32, in_visit: TablePathVisit, in_arg: *mut u8) => sift_table_pg_table_paths);
pg_call!(read_options(in_oid: u32, in_visit: OptionVisit, in_arg: *mut u8) => sift_table_pg_read_options);
pg_call!(shred_create_host(
    in_relation: *mut sift_abi::HostRel,
    in_context: *mut sift_abi::HostMemCtx,
    in_paths: *const core::ffi::c_char,
    in_keep: bool
) -> *mut SiftColShredAdapter => sift_table_pg_shred_for_paths);
pg_call!(vm_lock_share(in_relation: *mut sift_abi::HostRel, in_stripe: u32) -> bool => sift_table_pg_vm_lock_share);
pg_call!(vm_clear_one(in_relation: *mut sift_abi::HostRel, in_block: u32) => sift_table_pg_vm_clear_one);
pg_call!(vm_forget(in_relation: *mut sift_abi::HostRel) => sift_table_pg_vm_forget);
pg_call!(vm_clear_words(
    in_relation: *mut sift_abi::HostRel,
    in_block: u32,
    in_buffer: *mut i32,
    in_words: *const u64
) -> bool => sift_table_pg_vm_clear_words);
pg_call!(vm_release(in_buffer: *mut i32) => sift_table_pg_vm_release);
pg_call!(vm_page(
    in_relation: *mut sift_abi::HostRel,
    in_block: u32
) -> VmPage { buffer: i32, page: *mut u8, ok: bool } => sift_table_pg_vm_page);
pg_call!(vm_try_lock(in_relation: *mut sift_abi::HostRel, in_stripe: u32) -> bool => sift_table_pg_vm_try_lock);
pg_call!(vm_unlock(in_relation: *mut sift_abi::HostRel, in_stripe: u32) => sift_table_pg_vm_unlock);
pg_call!(vm_set(
    in_relation: *mut sift_abi::HostRel,
    in_block: u32,
    in_flags: u8,
    in_horizon: u32,
    in_idx: *const u16,
    in_bits: *const u64,
    in_count: i32
) => sift_table_pg_vm_set);
pg_call!(vm_count(in_relation: *mut sift_abi::HostRel) -> u64 => sift_table_pg_vm_count);
pg_call!(vm_warn(in_relation: *mut sift_abi::HostRel) => sift_table_pg_vm_warn);
pg_call!(cd_env() -> CdEnv {
    compl: u64,
    pages: u64,
    nest: u32,
    holdoff: u32,
    serial: bool,
    xmin: i64
} => sift_table_pg_cd_env);
pg_call!(cd_flag(in_name: *const core::ffi::c_char) -> bool => sift_table_pg_cd_flag);
pg_call!(cd_fault() => sift_table_pg_cd_fault);
pg_call!(cd_visit(in_id: u32) => sift_table_pg_cd_visit);
pg_call!(cd_crash(in_kind: u32) => sift_table_pg_cd_crash);
pg_call!(cd_error(in_relation: *mut sift_abi::HostRel, in_kind: u32, in_msg: *const core::ffi::c_char) => sift_table_pg_cd_error);
pg_call!(cd_pack(
    in_relation: *mut sift_abi::HostRel,
    in_slot: *mut sift_abi::HostSlot,
    in_number: i32,
    in_store: *const CSiftF2Store,
    in_fits: bool,
    out_cell: *mut CSiftCell
) -> bool => sift_table_pg_cd_pack);
pg_call!(update_triggers(in_relation: *mut sift_abi::HostRel) -> bool => sift_table_pg_update_triggers);
pg_call!(flush_open(
    in_relation: *mut sift_abi::HostRel,
    in_fetched: *mut sift_abi::HostSlot,
    in_virtual: *mut sift_abi::HostSlot
) -> *mut F2CdFbCtx => sift_table_pg_flush_open);
pg_call!(flush_insert(in_ctx: *mut F2CdFbCtx) => sift_table_pg_flush_insert);
pg_call!(flush_indexes(in_ctx: *mut F2CdFbCtx) -> FlushIndexes { indexes: *mut *mut sift_abi::HostRel, count: u32 } => sift_table_pg_flush_indexes);
pg_call!(flush_close(in_ctx: *mut F2CdFbCtx) => sift_table_pg_flush_close);
pg_call!(point(in_name: *const core::ffi::c_char) => sift_table_pg_point);
pg_call!(gate(in_phase: i32) => sift_table_pg_gate);
pg_call!(phase_visit_tbl(in_which: i32) => sift_table_pg_phase_visit_tbl);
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
