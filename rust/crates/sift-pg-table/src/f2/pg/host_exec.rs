//! Table storage, scan, index-build, and granule/cache host operations ported from `postgres/am/table/leaf.c`.

use super::SiftError;
use super::host::{
    AttrLayout, BeginTableScan, BitmapPage, CreateRel, IndexBuildCallback, IndexSetup, LeaseGrow, LeaseVblock, MetaShm,
    RelBlocks, RewriteInfo, SampleNextBlock, SelfVisible, ValidateNext,
};
use crate::leaf::scan_prune::CSiftTblF2Parallel;
use crate::types::{CSiftDictPredCache, CSiftF2GranuleBuf, CSiftF2PartPin, CSiftF2Store, CSiftPart};
use core::ffi::c_char;
use core::mem::size_of;
use core::ptr;
use sift_abi::handles::{SiftColPred, SiftPartDict};
use sift_f2_manifest::wire::SiftColMetaPageData;
use sift_pg_base::abi::sift_types::{CSiftCell, SiftGranuleDict};
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_col::gran::chunk_api::{sift_granule_str_codes, sift_part_dict_load};
use sift_pg_col::gran::tramps::sift_dict_pred_prepare;
use sift_pg_col::host::types::part::CPartDict;
use sift_pg_col::pg_prim::sift_mem_allocset_create;
use sift_pg_sys::pg::{self as pg_sys, ExprState, SampleScanState, TableScanDescData, ValidateIndexState};

const TBL_AM_TABLE: i32 = 3;
const TBL_BUF_LOCK_SHARE: i32 = 1;
const TBL_DICT_KIND_STR: i32 = 0;
const TSM_NEXT_BLOCK_OFF: usize = 48;
const TSM_NEXT_TUPLE_OFF: usize = 56;
const TRIG_INS_BEF_OFF: usize = 12;
const TRIG_INS_AFT_OFF: usize = 13;
const TRIG_INS_INST_OFF: usize = 14;

use super::catalog::sift_tbl_ops;
use crate::leaf::dispatch::sift_f2_slot_ops;

#[inline]
pub(super) unsafe fn attr_has_leaf(att: *const pg_sys::FormData_pg_attribute) -> bool {
    unsafe { !(*att).attisdropped && !sift_pg_sys::version::attr_is_virtual(att) }
}

#[inline]
pub(super) unsafe fn attr_bare_bytes(att: *const pg_sys::FormData_pg_attribute) -> bool {
    let ty = unsafe { (*att).atttypid };
    ty == pg_sys::TEXTOID
        || ty == pg_sys::VARCHAROID
        || ty == pg_sys::BPCHAROID
        || ty == pg_sys::BYTEAOID
        || ty == pg_sys::NAMEOID
}

#[inline]
pub(super) fn am_is_derived(kind: i32) -> bool {
    (5..=7).contains(&kind)
}

pg_try! {
    create_rel(
        in_locator: *const sift_abi::ffi::CRelFileLocator,
        in_persistence: c_char,
        in_compat: u64,
    ) -> CreateRel => {
        let loc: pg_sys::RelFileLocator = *in_locator.cast();
        let sr = pg_sys::RelationCreateStorage(loc, in_persistence, true);
        let xmin = pg_sys::RecentXmin;
        let oldest = pg_sys::GetOldestMultiXactId();
        if in_persistence == pg_sys::RELPERSISTENCE_UNLOGGED {
            pg_sys::smgrcreate(sr, pg_sys::ForkNumber::INIT_FORKNUM, false);
            pg_sys::log_smgrcreate(&loc, pg_sys::ForkNumber::INIT_FORKNUM);
        }
        if in_persistence == pg_sys::RELPERSISTENCE_TEMP as c_char {
            crate::host::sift_col_meta_init_smgr(sr.cast(), pg_sys::ForkNumber::MAIN_FORKNUM.0, false, TBL_AM_TABLE, in_compat, 0, 0);
        }
        pg_sys::smgrclose(sr);
        CreateRel { xmin, oldest }
    };
    init_table_meta(
        in_relation: *mut sift_abi::HostRel,
        in_locator: *const sift_abi::ffi::CRelFileLocator,
        in_persistence: c_char,
        in_compat: u64,
    ) => {
        let target: pg_sys::Relation = if !in_locator.is_null() {
            let t = pg_sys::CreateFakeRelcacheEntry(*in_locator.cast());
            (*(*t).rd_rel).relpersistence = in_persistence;
            (*t).rd_createSubid = pg_sys::GetCurrentSubTransactionId();
            t
        } else {
            in_relation.cast()
        };
        crate::host::sift_col_meta_init(target.cast(), TBL_AM_TABLE, in_compat, 0, 0);
        if (*(*target).rd_rel).relpersistence == pg_sys::RELPERSISTENCE_UNLOGGED {
            crate::host::sift_col_meta_init_fork(target.cast(), TBL_AM_TABLE, in_compat, 0, 0);
        }
        crate::host::sift_fsm_mark_clean_init(target.cast());
        if !in_locator.is_null() {
            pg_sys::FreeFakeRelcacheEntry(target);
        }
    };
    rel_blocks(in_relation: *mut sift_abi::HostRel, in_widths: *mut i32) -> RelBlocks => {
        let rel: pg_sys::Relation = in_relation.cast();
        let blocks = pg_sys::RelationGetNumberOfBlocks(rel);
        let tuples = (*(*rel).rd_rel).reltuples as i64;
        if !in_widths.is_null() {
            let _ = pg_sys::get_rel_data_width(rel, in_widths);
        }
        RelBlocks { blocks, tuples }
    };
    top_xid(in_xid: u32) -> u32 => {
        let tx = pg_sys::TransactionXmin;
        if in_xid.wrapping_sub(tx) as i32 >= 0 {
            pg_sys::SubTransGetTopmostTransaction(in_xid)
        } else {
            in_xid
        }
    };
    rewrite_info(in_relation: *mut sift_abi::HostRel) -> RewriteInfo => {
        let xid = (pg_sys::ReadNextFullTransactionId().value & 0xffff_ffff) as u32;
        let oldest = pg_sys::GetOldestMultiXactId();
        let ops = sift_tbl_ops(in_relation);
        let major = if ops.is_null() { 0 } else { u32::from((*ops).format_major) };
        RewriteInfo { xid, oldest, major }
    };
    begin_table_scan(
        in_relation: *mut sift_abi::HostRel,
        in_snapshot: *mut sift_abi::HostSnap,
        in_kind: u32,
        in_strategy: bool,
        in_sync: bool,
    ) -> BeginTableScan => {
        let mut owned: *mut sift_abi::HostSnap = ptr::null_mut();
        let sn: pg_sys::Snapshot = if in_kind == 1 {
            &raw mut pg_sys::SnapshotAnyData
        } else if in_kind == 2 {
            let sd = pg_sys::palloc0(size_of::<pg_sys::SnapshotData>()).cast::<pg_sys::SnapshotData>();
            (*sd).snapshot_type = pg_sys::SnapshotType::SNAPSHOT_NON_VACUUMABLE;
            (*sd).vistest = pg_sys::GlobalVisTestFor(in_relation.cast());
            owned = sd.cast();
            sd
        } else {
            in_snapshot.cast()
        };
        let scan = if in_strategy {
            pg_sys::table_beginscan_strat(in_relation.cast(), sn, 0, ptr::null_mut(), true, in_sync)
        } else {
            sift_pg_sys::version::table_beginscan_compat(in_relation.cast(), sn)
        };
        BeginTableScan { scan, owned }
    };
    fetch_version(
        in_relation: *mut sift_abi::HostRel,
        in_tid: u64,
        in_snapshot: *mut sift_abi::HostSnap,
        in_slot: *mut sift_abi::HostSlot,
    ) -> bool => {
        let mut at = pg_sys::ItemPointerData {
            ip_blkid: pg_sys::BlockIdData {
                bi_hi: ((in_tid >> 32) & 0xffff) as u16,
                bi_lo: ((in_tid >> 16) & 0xffff) as u16,
            },
            ip_posid: (in_tid & 0xffff) as u16,
        };
        pg_sys::table_tuple_fetch_row_version(in_relation.cast(), &mut at, in_snapshot.cast(), in_slot.cast())
    };
    self_visible(in_relation: *mut sift_abi::HostRel, in_slot: *mut sift_abi::HostSlot) -> SelfVisible => {
        let mut isn = false;
        let slot: *mut pg_sys::TupleTableSlot = in_slot.cast();
        let xmin = pg_sys::slot_getsysattr(slot, pg_sys::MinTransactionIdAttributeNumber.into(), &mut isn) as u32;
        let cmin = pg_sys::slot_getsysattr(slot, pg_sys::MinCommandIdAttributeNumber.into(), &mut isn) as u32;
        let rel: pg_sys::Relation = in_relation.cast();
        let sat = if let Some(f) = (*(*rel).rd_tableam).tuple_satisfies_snapshot {
            f(rel, slot, &raw mut pg_sys::SnapshotSelfData)
        } else {
            false
        };
        let dead = !sat;
        let (xmax, cmax) = if dead {
            (
                pg_sys::slot_getsysattr(slot, pg_sys::MaxTransactionIdAttributeNumber.into(), &mut isn) as u32,
                pg_sys::slot_getsysattr(slot, pg_sys::MaxCommandIdAttributeNumber.into(), &mut isn) as u32,
            )
        } else {
            (0, 0)
        };
        SelfVisible { xmin, cmin, dead, xmax, cmax }
    };
    index_setup(
        _in_relation: *mut sift_abi::HostRel,
        in_info: *mut sift_abi::PgIndexInfo,
        in_index: *mut sift_abi::HostRel,
        in_slot: *mut sift_abi::HostSlot,
    ) -> IndexSetup => {
        let es = pg_sys::CreateExecutorState();
        let ec = pg_sys::GetPerTupleExprContext(es);
        (*ec).ecxt_scantuple = in_slot.cast();
        let info = &*in_info.cast::<pg_sys::IndexInfo>();
        let pred = pg_sys::ExecPrepareQual(info.ii_Predicate, es);
        let concurrent = info.ii_Concurrent;
        let unique = info.ii_Unique || !info.ii_ExclusionOps.is_null();
        let idx: pg_sys::Relation = in_index.cast();
        let other = !idx.is_null() && (*(*idx).rd_rel).relam != (*sift_pg_base::pg::externs::sift_catalog()).am;
        let derived = if !idx.is_null() {
            u32::from(am_is_derived(crate::host::sift_derived_kind((*(*idx).rd_rel).relam)))
        } else {
            0
        };
        IndexSetup { estate: es.cast(), pred, concurrent, unique, other, derived }
    };
    index_teardown(in_info: *mut sift_abi::PgIndexInfo, in_estate: *mut sift_abi::PgExecutorState, in_broken: bool) => {
        let info = &mut *in_info.cast::<pg_sys::IndexInfo>();
        if in_broken {
            info.ii_BrokenHotChain = true;
        }
        pg_sys::FreeExecutorState(in_estate.cast());
        info.ii_ExpressionsState = ptr::null_mut();
        info.ii_PredicateState = ptr::null_mut();
    };
    index_row(
        in_relation: *mut sift_abi::HostRel,
        in_estate: *mut sift_abi::PgExecutorState,
        in_pred: *mut ExprState,
        in_info: *mut sift_abi::PgIndexInfo,
        in_slot: *mut sift_abi::HostSlot,
        in_callback: Option<IndexBuildCallback>,
        in_index: *mut sift_abi::HostRel,
        in_state: *mut u8,
        in_validate: u32,
        in_alive: bool,
    ) -> bool => {
        let es: *mut pg_sys::EState = in_estate.cast();
        let ec = pg_sys::GetPerTupleExprContext(es);
        let mut vals = [0usize; pg_sys::INDEX_MAX_KEYS as usize];
        let mut isn = [false; pg_sys::INDEX_MAX_KEYS as usize];
        pg_sys::MemoryContextReset((*ec).ecxt_per_tuple_memory);
        if !in_pred.is_null() && !pg_sys::ExecQual(in_pred, ec) {
            false
        } else {
            let slot: *mut pg_sys::TupleTableSlot = in_slot.cast();
            pg_sys::FormIndexDatum(in_info.cast(), slot, es, vals.as_mut_ptr(), isn.as_mut_ptr());
            if in_validate == 0 {
                if let Some(cb) = in_callback {
                    cb(in_index, (&raw mut (*slot).tts_tid).cast(), vals.as_mut_ptr(), isn.as_mut_ptr(), in_alive, in_state);
                }
            } else {
                let mut eb = sift_abi::SiftErrBuf::zero();
                let _ = super::host_vm::sift_cf2_pg_point(c"sift-tbl-validate-insert".as_ptr().cast_mut().cast(), &mut eb);
                let info = &*in_info.cast::<pg_sys::IndexInfo>();
                let check = if info.ii_Unique { pg_sys::IndexUniqueCheck::UNIQUE_CHECK_YES } else { pg_sys::IndexUniqueCheck::UNIQUE_CHECK_NO };
                pg_sys::index_insert(in_index.cast(), vals.as_mut_ptr(), isn.as_mut_ptr(), &raw mut (*slot).tts_tid, in_relation.cast(), check, false, in_info.cast());
            }
            true
        }
    };
    validate_next(in_state: *mut ValidateIndexState) -> ValidateNext => {
        let mut iv: pg_sys::Datum = 0;
        let mut isn = false;
        let ok = pg_sys::tuplesort_getdatum((*in_state).tuplesort, true, false, &mut iv, &mut isn, ptr::null_mut());
        ValidateNext { ok, key: if ok { iv as i64 as u64 } else { 0 } }
    };
    validate_count(in_state: *mut ValidateIndexState, in_htups: u64, in_inserted: u64) => {
        (*in_state).htups += in_htups as f64;
        (*in_state).tups_inserted += in_inserted as f64;
    };
    sample_next_block(in_state: *mut SampleScanState, in_block: u32) -> SampleNextBlock => {
        let t = (*in_state).tsmroutine.cast::<u8>();
        let f: Option<unsafe extern "C-unwind" fn(*mut SampleScanState, u32) -> u32> =
            ptr::read_unaligned(t.add(TSM_NEXT_BLOCK_OFF).cast());
        if let Some(cb) = f {
            SampleNextBlock { ok: true, block: cb(in_state, in_block) }
        } else {
            SampleNextBlock { ok: false, block: pg_sys::InvalidBlockNumber }
        }
    };
    sample_next_tuple(in_state: *mut SampleScanState, in_block: u32, in_max: u16) -> u16 => {
        let t = (*in_state).tsmroutine.cast::<u8>();
        let f: Option<unsafe extern "C-unwind" fn(*mut SampleScanState, u32, u16) -> u16> =
            ptr::read_unaligned(t.add(TSM_NEXT_TUPLE_OFF).cast());
        if let Some(cb) = f { cb(in_state, in_block, in_max) } else { 0 }
    };
    bitmap_page(in_scan: *mut TableScanDescData, in_offsets: *mut u16) -> BitmapPage => {
        if let Some((block, lossy, recheck, count)) = sift_pg_sys::version::tbm_next_page(in_scan, in_offsets) {
            BitmapPage { ok: true, block, lossy, recheck, count }
        } else {
            BitmapPage::default()
        }
    };
    attr_layout(in_relation: *mut sift_abi::HostRel, in_number: i32) -> AttrLayout => {
        let rel: pg_sys::Relation = in_relation.cast();
        let at = pg_sys::TupleDescAttr((*rel).rd_att, (in_number - 1) as usize);
        let mut sc = 0u8;
        let flags = u64::from(attr_has_leaf(at))
            | (u64::from(crate::host::sift_f2_attr_num64(at.cast(), &mut sc)) << 1)
            | (u64::from(attr_bare_bytes(at)) << 2)
            | (u64::from(!(*at).attbyval && (*at).attlen == -1) << 3)
            | (u64::from((*at).attisdropped) << 4);
        let kind = crate::host::sift_f2_kind_of_attribute(at.cast()) as u32;
        AttrLayout { flags, kind, typid: (*at).atttypid, scale: sc }
    };
    index_oids(in_relation: *mut sift_abi::HostRel, out_oids: *mut u32, in_capacity: u32) -> u32 => {
        let ix = pg_sys::RelationGetIndexList(in_relation.cast());
        let len = pg_sys::list_length(ix).max(0) as usize;
        let cap = len.min(in_capacity as usize);
        if cap > 0 && !out_oids.is_null() {
            let dst = opt_slice_mut(out_oids, cap);
            for (i, slot) in dst.iter_mut().enumerate() {
                *slot = (*(*ix).elements.add(i)).oid_value;
            }
        }
        pg_sys::list_free(ix);
        len as u32
    };
    insert_triggers(in_relation: *mut sift_abi::HostRel) -> bool => {
        let rel: pg_sys::Relation = in_relation.cast();
        !rel.is_null() && !(*rel).trigdesc.is_null() && {
            let td = (*rel).trigdesc.cast::<u8>();
            *td.add(TRIG_INS_BEF_OFF) != 0 || *td.add(TRIG_INS_AFT_OFF) != 0 || *td.add(TRIG_INS_INST_OFF) != 0
        }
    };
    lease_vblock(
        in_relation: *mut sift_abi::HostRel,
        in_want: u64,
        in_min: u64,
        in_grow: LeaseGrow,
        in_arg: *mut u8,
    ) -> LeaseVblock => {
        let rel: pg_sys::Relation = in_relation.cast();
        let mut got = 0u64;
        let first = crate::host::sift_lease_take_vblock((&raw const (*rel).rd_locator).cast(), in_want, in_min, in_grow, in_arg, &mut got);
        LeaseVblock { first, got }
    };
    log_key(
        in_relation: *mut sift_abi::HostRel,
        in_new: *mut sift_abi::HostSlot,
        in_old: *mut sift_abi::HostSlot,
        in_action: u32,
    ) => {
        let mut fn_free = false;
        let nr = if !in_new.is_null() {
            crate::am::leaf::sift_tbl_detoast_slot_tuple(in_relation.as_ref(), in_new.as_mut(), Some(&mut fn_free))
        } else {
            None
        };
        let ot = if !in_old.is_null() {
            crate::am::leaf::sift_tbl_slot_old_key(in_relation.as_ref(), in_old.as_mut())
        } else {
            None
        };
        crate::am::wal::sift_tbl_log_key(in_relation.as_ref(), in_action as i32, nr, ot);
        if fn_free && let Some(p) = nr {
            pg_sys::pfree(p.as_ptr().cast());
        }
        if let Some(p) = ot {
            pg_sys::heap_freetuple(p.as_ptr());
        }
    };
    single_slot(in_relation: *mut sift_abi::HostRel, in_f2: bool) -> *mut sift_abi::HostSlot => {
        let rel: pg_sys::Relation = in_relation.cast();
        let ops = if in_f2 { ptr::from_ref(sift_f2_slot_ops()).cast() } else { &raw const pg_sys::TTSOpsVirtual };
        pg_sys::MakeSingleTupleTableSlot((*rel).rd_att, ops).cast()
    };
    datum_equal(
        in_relation: *mut sift_abi::HostRel,
        in_number: i32,
        in_left: usize,
        in_left_null: bool,
        in_right: usize,
        in_right_null: bool,
    ) -> bool => {
        let rel: pg_sys::Relation = in_relation.cast();
        let at = pg_sys::TupleDescAttr((*rel).rd_att, (in_number - 1) as usize);
        if in_left_null || in_right_null {
            in_left_null == in_right_null
        } else if (*at).attlen == -1 {
            let da = pg_sys::pg_detoast_datum(in_left as *mut pg_sys::varlena);
            let db = pg_sys::pg_detoast_datum(in_right as *mut pg_sys::varlena);
            let eq = pg_sys::datumIsEqual(da as usize, db as usize, false, -1);
            if da as usize != in_left { pg_sys::pfree(da.cast()); }
            if db as usize != in_right { pg_sys::pfree(db.cast()); }
            eq
        } else {
            pg_sys::datumIsEqual(in_left, in_right, (*at).attbyval, (*at).attlen.into())
        }
    };
    cell_of(
        in_relation: *mut sift_abi::HostRel,
        in_store: *const CSiftF2Store,
        in_slot: *mut sift_abi::HostSlot,
        in_number: i32,
        in_datum: usize,
        out_cell: *mut CSiftCell,
    ) => {
        let desc = if !in_slot.is_null() {
            (*in_slot.cast::<pg_sys::TupleTableSlot>()).tts_tupleDescriptor
        } else {
            (*in_relation.cast::<pg_sys::RelationData>()).rd_att
        };
        let at = pg_sys::TupleDescAttr(desc, (in_number - 1) as usize);
        crate::host::sift_f2_cell_of_datum(in_store, at.cast(), in_datum as u64, pg_sys::CurrentMemoryContext.cast(), false, out_cell);
    };
    scan_begin_rel(
        in_relation: *mut sift_abi::HostRel,
        in_snapshot: *mut sift_abi::HostSnap,
        in_flags: u32,
    ) -> *mut sift_abi::HostSnap => {
        pg_sys::RelationIncrementReferenceCount(in_relation.cast());
        if (in_flags & pg_sys::ScanOptions::SO_TYPE_SEQSCAN.0) != 0 {
            pg_sys::pgstat_count_index_scan(in_relation.cast());
        }
        if (in_flags & pg_sys::ScanOptions::SO_TYPE_ANALYZE.0) != 0 {
            pg_sys::GetActiveSnapshot().cast()
        } else {
            in_snapshot
        }
    };
    scan_end_shell(in_scan: *mut TableScanDescData, in_release: bool) => {
        sift_pg_sys::version::end_bitmap_scan(in_scan);
        if in_release {
            if ((*in_scan).rs_flags & pg_sys::ScanOptions::SO_TEMP_SNAPSHOT.0) != 0 {
                pg_sys::UnregisterSnapshot((*in_scan).rs_snapshot);
            }
            pg_sys::RelationDecrementReferenceCount((*in_scan).rs_rd);
        }
    };
    parallel_scan(in_relation: *mut sift_abi::HostRel, in_parallel: *mut CSiftTblF2Parallel) => {
        let p = &mut *in_parallel;
        let base = (&raw mut p._base_pad).cast::<pg_sys::ParallelTableScanDescData>();
        sift_pg_sys::version::set_phs_rel(base, in_relation.cast());
        (*base).phs_syncscan = false;
        pg_sys::LWLockInitialize((&raw mut p.lock).cast(), crate::host::sift_tranche_shared(c"sift table scan".as_ptr()));
    };
    stream_block(in_stream: *mut sift_abi::HostReadStream) -> u32 => {
        sift_pg_sys::version::read_stream_next_block_compat(in_stream.cast())
    };
    gbuf_load(
        in_relation: *mut sift_abi::HostRel,
        in_store: *mut CSiftF2Store,
        in_pin: *mut CSiftF2PartPin,
        in_granule: u32,
        in_sliced: bool,
        in_context: *mut sift_abi::HostMemCtx,
    ) -> *mut CSiftF2GranuleBuf => {
        if in_sliced {
            crate::host::sift_f2_gbuf_open_sliced(in_relation, in_store, in_pin, in_granule, in_context)
        } else {
            crate::host::sift_f2_gbuf_load(in_relation, in_store, in_pin, in_granule)
        }
    };
    str_codes(
        in_granule: *const CSiftF2GranuleBuf,
        in_column: i32,
        out_codes: *mut u32,
        out_nulls: *mut bool,
        out_dict: *mut SiftGranuleDict,
    ) -> bool => {
        sift_granule_str_codes((&raw const (*in_granule).view).cast(), in_column, out_codes, out_nulls, out_dict)
    };
    part_dict(
        in_relation: *mut sift_abi::HostRel,
        in_part: *const CSiftPart,
        in_column: i32,
    ) -> *const SiftPartDict => {
        sift_part_dict_load(in_relation, in_part.cast(), in_column, TBL_DICT_KIND_STR)
    };
    dict_pred(in_pred: *const SiftColPred, in_dict: *const SiftPartDict) -> *mut CSiftDictPredCache => {
        let d = &*in_dict.cast::<CPartDict>();
        sift_dict_pred_prepare(in_pred, d.n, d.off, d.bytes).cast()
    };
    serial_needed(in_relation: *mut sift_abi::HostRel, in_snapshot: *mut sift_abi::HostSnap) -> bool => {
        pg_sys::XactIsoLevel == pg_sys::XACT_SERIALIZABLE
            && pg_sys::CheckForSerializableConflictOutNeeded(in_relation.cast(), in_snapshot.cast())
    };
    serial_page(in_relation: *mut sift_abi::HostRel, in_block: u32, in_snapshot: *mut sift_abi::HostSnap) => {
        if pg_sys::XactIsoLevel == pg_sys::XACT_SERIALIZABLE {
            pg_sys::PredicateLockPage(in_relation.cast(), in_block, in_snapshot.cast());
        }
    };
    gbuf_hold(in_granule: *mut CSiftF2GranuleBuf) -> *mut CSiftF2GranuleBuf => {
        crate::host::sift_f2_gbuf_hold(&*in_granule.cast()).cast()
    };
    pin_hold(in_pin: *mut CSiftF2PartPin) -> *mut CSiftF2PartPin => {
        crate::host::sift_f2_pin_hold(in_pin)
    };
    gbuf_hold_ref(in_granule: *mut CSiftF2GranuleBuf) -> *mut CSiftF2GranuleBuf => {
        crate::host::sift_f2_gbuf_hold_ref(in_granule)
    };
    meta_shm(in_relation: *mut sift_abi::HostRel, in_page: *const SiftColMetaPageData) -> MetaShm => {
        let (total, visible, frozen) = crate::host::sift_col_meta_shm_vm(in_relation, in_page.cast());
        MetaShm { total, visible, frozen }
    };
    pd_lock(in_relation: *mut sift_abi::HostRel, in_block: u32, in_part: u32) -> i32 => {
        crate::host::sift_pd_lock_page(in_relation, in_block, in_part, TBL_BUF_LOCK_SHARE)
    };
    gbuf_lazy(
        in_relation: *mut sift_abi::HostRel,
        in_store: *mut CSiftF2Store,
        in_pin: *mut CSiftF2PartPin,
        in_granule: u32,
    ) -> *mut CSiftF2GranuleBuf => {
        crate::host::sift_f2_gbuf_load_lazy(in_relation, in_store, in_pin, in_granule, pg_sys::CurrentMemoryContext.cast())
    };
    allocset(in_parent: *mut sift_abi::HostMemCtx, in_name: *const c_char) -> *mut sift_abi::HostMemCtx => {
        sift_mem_allocset_create(in_parent, in_name)
    };
}
