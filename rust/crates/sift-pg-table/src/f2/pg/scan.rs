use super::{SiftError, c_void};
use crate::host::sift_mem_budget_bytes;
use core::ffi::c_int;
use core::ptr;
use sift_abi::handles::SiftTblParallel;
use sift_pg_base::abi::consts::SIFT_BUDGET_MAINT_MEM;
use sift_pg_base::sys::pg::{
    self, ANUM_PG_CLASS_RELOPTIONS, BufferAccessStrategyData, GlobalVisState, HeapTupleData, INDEX_MAX_KEYS, INT8OID,
    IndexBulkDeleteResult, IndexInfo, IndexUniqueCheck, IndexVacuumInfo, Int8LessOperator, ItemPointerData, NoLock,
    ParallelTableScanDescData, RowExclusiveLock, SampleScanState, ScanDirection, SnapshotAnyData, SysCacheIdentifier,
    TTSOpsHeapTuple, TTSOpsMinimalTuple, TTSOpsVirtual, TUPLESORT_NONE, TableScanDescData, TsmRoutinePrefix,
    Tuplesortstate, VACOPT_VERBOSE, VacOptValue, VacuumCutoffs, VacuumParams, ValidateIndexState,
};

#[inline]
fn tid_from_key(k: u64) -> ItemPointerData {
    let blk = (k >> 16) as u32;
    ItemPointerData {
        ip_blkid: pg::BlockIdData { bi_hi: (blk >> 16) as u16, bi_lo: blk as u16 },
        ip_posid: (k & 0xFFFF) as u16,
    }
}

#[inline]
fn key_from_tid(tid: ItemPointerData) -> u64 {
    ((u64::from(tid.ip_blkid.bi_hi) << 16 | u64::from(tid.ip_blkid.bi_lo)) << 16) | u64::from(tid.ip_posid)
}

#[derive(Debug, Default)]
pub struct PrepareExecutor {
    pub estate: *mut sift_abi::PgExecutorState,
    pub context: *mut sift_abi::PgExprContext,
    pub slot: *mut sift_abi::HostSlot,
}

#[derive(Debug, Default)]
pub struct TableVacuumIndexes {
    pub count: i32,
    pub indexes: *mut c_void,
    pub stats: *mut c_void,
}

#[derive(Debug, Default)]
pub struct VacuumCutoffsOut {
    pub xmin: u32,
    pub oldest: u32,
    pub aggressive: bool,
    pub truncate: bool,
    pub level: i32,
}

#[derive(Debug, Default)]
pub struct NextTid {
    pub ok: bool,
    pub key: u64,
}

#[derive(Debug, Default)]
pub struct HeapSort {
    pub sort: *mut Tuplesortstate,
    pub slot: *mut sift_abi::HostSlot,
}

#[derive(Debug, Default)]
pub struct GetSlot {
    pub ok: bool,
    pub tuple: *mut HeapTupleData,
    pub owned: bool,
}

#[derive(Debug, Default)]
pub struct ValidationNext {
    pub ok: bool,
    pub key: u64,
}

#[derive(Debug, Default)]
pub struct RootSort {
    pub sort: *mut Tuplesortstate,
    pub input: *mut sift_abi::HostSlot,
    pub output: *mut sift_abi::HostSlot,
    pub scan: *mut TableScanDescData,
}

#[derive(Debug, Default)]
pub struct NextRoot {
    pub ok: bool,
    pub root: i64,
    pub own: i64,
}

#[inline]
pub fn init_parallel(tblparallel: &mut SiftTblParallel, in_relation: &sift_abi::HostRel) {
    // SAFETY: `SiftTblParallel` begins with `ParallelTableScanDescData` and `in_relation` is open.
    unsafe {
        let par = ptr::from_mut(tblparallel).cast::<ParallelTableScanDescData>();
        pg::set_phs_rel(par, in_relation.as_ptr().cast());
        (*par).phs_syncscan = false;
        (*par).phs_snapshot_any = false;
        (*par).phs_snapshot_off = 0;
    }
}

pg_try! {
    build_callback(
        in_relation: *mut sift_abi::HostRel,
        in_info: *mut sift_abi::PgIndexInfo,
        estate: *mut sift_abi::PgExecutorState,
        exprcontext: *mut sift_abi::PgExprContext,
        in_slot: *mut sift_abi::HostSlot,
        indexbuildcallback: *mut c_void,
        in_arg: *mut c_void,
        in_amount: u64,
        in_bool: bool,
    ) => {
        let mut tid = tid_from_key(in_amount);
        let mut values = [0usize; INDEX_MAX_KEYS as usize];
        let mut nulls = [false; INDEX_MAX_KEYS as usize];
        let info = in_info.cast::<IndexInfo>();
        let ctx = exprcontext.cast::<pg::ExprContext>();
        pg::MemoryContextReset((*ctx).ecxt_per_tuple_memory);
        if (*info).ii_PredicateState.is_null() || pg::ExecQual((*info).ii_PredicateState, ctx) {
            pg::FormIndexDatum(info, in_slot.cast(), estate.cast(), values.as_mut_ptr(), nulls.as_mut_ptr());
            let cb: pg::IndexBuildCallback = core::ptr::read((&raw const indexbuildcallback).cast());
            if let Some(f) = cb {
                f(in_relation.cast(), &mut tid, values.as_mut_ptr(), nulls.as_mut_ptr(), in_bool, in_arg);
            }
        }
    };
    end_executor(
        in_snapshot: *mut sift_abi::HostSnap,
        in_slot: *mut sift_abi::HostSlot,
        estate: *mut sift_abi::PgExecutorState,
        in_info: *mut sift_abi::PgIndexInfo,
        in_bool: bool,
    ) => {
        if in_bool {
            pg::UnregisterSnapshot(in_snapshot.cast());
        }
        pg::ExecDropSingleTupleTableSlot(in_slot.cast());
        pg::FreeExecutorState(estate.cast());
        let info = in_info.cast::<IndexInfo>();
        (*info).ii_ExpressionsState = ptr::null_mut();
        (*info).ii_PredicateState = ptr::null_mut();
    };
    prepare_executor(
        in_relation: *mut sift_abi::HostRel,
        in_info: *mut sift_abi::PgIndexInfo,
    ) -> PrepareExecutor => {
        let es = pg::CreateExecutorState();
        let ec = pg::GetPerTupleExprContext(es);
        let sl = pg::table_slot_create(in_relation.cast(), ptr::null_mut());
        (*ec).ecxt_scantuple = sl;
        let info = in_info.cast::<IndexInfo>();
        (*info).ii_PredicateState = pg::ExecPrepareQual((*info).ii_Predicate, es);
        PrepareExecutor { estate: es.cast(), context: ec.cast(), slot: sl.cast() }
    };
    validate_version(
        in_relation: *mut sift_abi::HostRel,
        in_relation2: *mut sift_abi::HostRel,
        in_info: *mut sift_abi::PgIndexInfo,
        estate: *mut sift_abi::PgExecutorState,
        exprcontext: *mut sift_abi::PgExprContext,
        in_slot: *mut sift_abi::HostSlot,
        in_snapshot: *mut sift_abi::HostSnap,
        validateindexstate: *mut ValidateIndexState,
        in_amount: i64,
        in_amount2: i64,
    ) => {
        let mut tid = tid_from_key(in_amount as u64);
        let mut own = tid_from_key(in_amount2 as u64);
        if pg::table_tuple_fetch_row_version(in_relation.cast(), &mut own, in_snapshot.cast(), in_slot.cast()) {
            let info = in_info.cast::<IndexInfo>();
            let ctx = exprcontext.cast::<pg::ExprContext>();
            pg::MemoryContextReset((*ctx).ecxt_per_tuple_memory);
            if (*info).ii_PredicateState.is_null() || pg::ExecQual((*info).ii_PredicateState, ctx) {
                let mut values = [0usize; INDEX_MAX_KEYS as usize];
                let mut nulls = [false; INDEX_MAX_KEYS as usize];
                pg::FormIndexDatum(info, in_slot.cast(), estate.cast(), values.as_mut_ptr(), nulls.as_mut_ptr());
                let check = if (*info).ii_Unique { IndexUniqueCheck::UNIQUE_CHECK_YES } else { IndexUniqueCheck::UNIQUE_CHECK_NO };
                pg::index_insert(in_relation2.cast(), values.as_mut_ptr(), nulls.as_mut_ptr(), &mut tid, in_relation.cast(), check, false, info);
                (*validateindexstate).tups_inserted += 1.0;
            }
        }
    };
    validate_tuple(
        in_relation: *mut sift_abi::HostRel,
        in_relation2: *mut sift_abi::HostRel,
        in_info: *mut sift_abi::PgIndexInfo,
        estate: *mut sift_abi::PgExecutorState,
        exprcontext: *mut sift_abi::PgExprContext,
        in_slot: *mut sift_abi::HostSlot,
        validateindexstate: *mut ValidateIndexState,
        in_amount: u64,
    ) => {
        let mut tid = tid_from_key(in_amount);
        let info = in_info.cast::<IndexInfo>();
        let ctx = exprcontext.cast::<pg::ExprContext>();
        pg::MemoryContextReset((*ctx).ecxt_per_tuple_memory);
        if (*info).ii_PredicateState.is_null() || pg::ExecQual((*info).ii_PredicateState, ctx) {
            let mut values = [0usize; INDEX_MAX_KEYS as usize];
            let mut nulls = [false; INDEX_MAX_KEYS as usize];
            pg::FormIndexDatum(info, in_slot.cast(), estate.cast(), values.as_mut_ptr(), nulls.as_mut_ptr());
            let check = if (*info).ii_Unique { IndexUniqueCheck::UNIQUE_CHECK_YES } else { IndexUniqueCheck::UNIQUE_CHECK_NO };
            pg::index_insert(in_relation2.cast(), values.as_mut_ptr(), nulls.as_mut_ptr(), &mut tid, in_relation.cast(), check, false, info);
            (*validateindexstate).tups_inserted += 1.0;
        }
    };
    index_attrs(in_info: *mut sift_abi::PgIndexInfo) -> *mut sift_abi::PgBitmapset => {
        let ii = in_info.cast::<IndexInfo>();
        let mut attrs: *mut pg::Bitmapset = ptr::null_mut();
        for i in 0..((*ii).ii_NumIndexAttrs as usize) {
            let att = (*ii).ii_IndexAttrNumbers[i];
            if att != 0 {
                attrs = pg::bms_add_member(
                    attrs,
                    c_int::from(att) - sift_pg_base::abi::consts_shared::FIRST_LOW_INVALID_HEAP_ATT,
                );
            }
        }
        pg::pull_varattnos((*ii).ii_Expressions.cast(), 1, &mut attrs);
        pg::pull_varattnos((*ii).ii_Predicate.cast(), 1, &mut attrs);
        attrs.cast()
    };
    vacuum_indexes(in_relation: *mut sift_abi::HostRel) -> TableVacuumIndexes => {
        let mut ni: c_int = 0;
        let mut ir: *mut pg::Relation = ptr::null_mut();
        pg::vac_open_indexes(in_relation.cast(), RowExclusiveLock, &mut ni, &mut ir);
        let stats = pg::palloc0((ni.max(1) as usize) * core::mem::size_of::<*mut IndexBulkDeleteResult>());
        TableVacuumIndexes { count: ni, indexes: ir.cast(), stats }
    };
    bulk_delete(
        in_relation: *mut sift_abi::HostRel,
        in_relation2: *mut sift_abi::HostRel,
        indexbulkdeleteresult: *mut IndexBulkDeleteResult,
        bufferaccessstrategy: *mut BufferAccessStrategyData,
        indexbulkdeletecallback: *mut c_void,
        in_arg: *mut c_void,
        in_number: i32,
    ) => {
        let rel: pg::Relation = in_relation.cast();
        let ir = in_relation2.cast::<pg::Relation>();
        let is = indexbulkdeleteresult.cast::<*mut IndexBulkDeleteResult>();
        let nt = f64::from((*(*rel).rd_rel).reltuples);
        let cb: pg::IndexBulkDeleteCallback = core::ptr::read((&raw const indexbulkdeletecallback).cast());
        let n = in_number.max(0) as usize;
        let (ir_s, is_s) = (sift_pg_base::guard::opt_slice(ir, n), sift_pg_base::guard::opt_slice_mut(is, n));
        for (&index, slot) in ir_s.iter().zip(is_s.iter_mut()) {
            let mut iv = core::mem::MaybeUninit::<IndexVacuumInfo>::zeroed();
            let ivp = iv.as_mut_ptr();
            ((*ivp).index, (*ivp).heaprel, (*ivp).estimated_count) = (index, rel, true);
            ((*ivp).message_level, (*ivp).num_heap_tuples, (*ivp).strategy) = (pg::DEBUG2, nt, bufferaccessstrategy);
            *slot = pg::index_bulk_delete(ivp, *slot, cb, in_arg);
        }
    };
    cleanup_indexes(
        in_relation: *mut sift_abi::HostRel,
        in_relation2: *mut sift_abi::HostRel,
        indexbulkdeleteresult: *mut IndexBulkDeleteResult,
        bufferaccessstrategy: *mut BufferAccessStrategyData,
        in_count: f64,
        in_number: i32,
    ) => {
        let rel: pg::Relation = in_relation.cast();
        let ir = in_relation2.cast::<pg::Relation>();
        let is = indexbulkdeleteresult.cast::<*mut IndexBulkDeleteResult>();
        let n = in_number.max(0) as usize;
        let (ir_s, is_s) = (sift_pg_base::guard::opt_slice(ir, n), sift_pg_base::guard::opt_slice(is, n));
        for (&index, &stats) in ir_s.iter().zip(is_s.iter()) {
            let mut iv = core::mem::MaybeUninit::<IndexVacuumInfo>::zeroed();
            let ivp = iv.as_mut_ptr();
            ((*ivp).index, (*ivp).heaprel, (*ivp).message_level) = (index, rel, pg::DEBUG2);
            ((*ivp).num_heap_tuples, (*ivp).strategy) = (in_count, bufferaccessstrategy);
            let res = pg::index_vacuum_cleanup(ivp, stats);
            if !res.is_null() {
                pg::pfree(res.cast());
            }
        }
        pg::vac_close_indexes(in_number, ir, NoLock);
    };
    vacuum_cutoffs(
        in_relation: *mut sift_abi::HostRel,
        vacuumparams: *mut VacuumParams,
    ) -> VacuumCutoffsOut => {
        let mut c = VacuumCutoffs {
            relfrozenxid: 0,
            relminmxid: 0,
            OldestXmin: 0,
            OldestMxact: 0,
            FreezeLimit: 0,
            MultiXactCutoff: 0,
        };
        let aggressive = pg::vacuum_get_cutoffs(in_relation.cast(), vacuumparams, &mut c);
        VacuumCutoffsOut {
            xmin: c.OldestXmin,
            oldest: c.OldestMxact,
            aggressive,
            truncate: (*vacuumparams).truncate == VacOptValue::VACOPTVALUE_ENABLED,
            level: if ((*vacuumparams).options & (VACOPT_VERBOSE as u32)) != 0 { pg::INFO } else { pg::DEBUG2 },
        }
    };
    reloptions(in_oid: u32) -> *mut sift_abi::PgList => {
        let tup = pg::SearchSysCache1(SysCacheIdentifier::RELOID, in_oid as usize);
        let mut out: *mut pg::List = ptr::null_mut();
        if !tup.is_null() {
            let mut nl = false;
            let opts = pg::SysCacheGetAttr(SysCacheIdentifier::RELOID, tup, ANUM_PG_CLASS_RELOPTIONS, &mut nl);
            if !nl {
                out = pg::untransformRelOptions(opts);
            }
            pg::ReleaseSysCache(tup);
        }
        out.cast()
    };
    cluster_sort(
        in_relation: *mut sift_abi::HostRel,
        in_relation2: *mut sift_abi::HostRel,
    ) -> *mut Tuplesortstate => {
        let wm = (sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) / 1024) as c_int;
        pg::tuplesort_begin_cluster(pg::RelationGetDescr(in_relation.cast()), in_relation2.cast(), wm, ptr::null_mut(), TUPLESORT_NONE)
    };
    begin_scan(
        in_relation: *mut sift_abi::HostRel,
        in_snapshot: *mut sift_abi::HostSnap,
        in_bool: bool,
    ) -> *mut TableScanDescData => {
        let snap = if in_bool { in_snapshot.cast() } else { &raw mut SnapshotAnyData };
        pg::table_beginscan(in_relation.cast(), snap, 0, ptr::null_mut())
    };
    put_tuple(in_sort: *mut Tuplesortstate, in_tuple: *mut HeapTupleData) => {
        pg::tuplesort_putheaptuple(in_sort, in_tuple);
    };
    finish_scan(in_scan: *mut TableScanDescData, in_sort: *mut Tuplesortstate) => {
        pg::table_endscan(in_scan);
        if !in_sort.is_null() {
            pg::tuplesort_performsort(in_sort);
        }
    };
    get_tuple(in_sort: *mut Tuplesortstate) -> *mut HeapTupleData => {
        pg::tuplesort_getheaptuple(in_sort, true)
    };
    begin_index_scan(
        in_relation: *mut sift_abi::HostRel,
        in_relation2: *mut sift_abi::HostRel,
    ) -> *mut sift_abi::HostIndexScan => {
        let is = pg::index_beginscan_compat(in_relation.cast(), in_relation2.cast(), &raw mut SnapshotAnyData, 0);
        pg::index_rescan(is, ptr::null_mut(), 0, ptr::null_mut(), 0);
        is.cast()
    };
    next_tid(indexscandesc: *mut sift_abi::HostIndexScan) -> NextTid => {
        let t = pg::index_getnext_tid(indexscandesc.cast(), ScanDirection::ForwardScanDirection);
        NextTid { ok: !t.is_null(), key: if t.is_null() { 0 } else { key_from_tid(*t) } }
    };
    minimal_slot(in_descriptor: *mut sift_abi::PgTupleDesc) -> *mut sift_abi::HostSlot =>
        pg::MakeSingleTupleTableSlot(in_descriptor.cast(), &raw const TTSOpsMinimalTuple).cast();
    end_index_scan(indexscandesc: *mut sift_abi::HostIndexScan) => {
        pg::index_endscan(indexscandesc.cast());
    };
    heap_sort(
        in_descriptor: *mut sift_abi::PgTupleDesc,
        attrnumber: *mut i16,
        in_oid: *mut u32,
        in_oid2: *mut u32,
        in_number: i32,
    ) -> HeapSort => {
        let wm = (sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) / 1024) as c_int;
        let mut nf = [false; 8];
        let sort = pg::tuplesort_begin_heap(
            in_descriptor.cast(),
            in_number,
            attrnumber,
            in_oid,
            in_oid2,
            nf.as_mut_ptr(),
            wm,
            ptr::null_mut(),
            TUPLESORT_NONE,
        );
        let slot = pg::MakeSingleTupleTableSlot(in_descriptor.cast(), &raw const TTSOpsHeapTuple);
        HeapSort { sort, slot: slot.cast() }
    };
    put_slot(
        in_sort: *mut Tuplesortstate,
        in_slot: *mut sift_abi::HostSlot,
        in_tuple: *mut HeapTupleData,
    ) => {
        if !in_tuple.is_null() {
            pg::ExecForceStoreHeapTuple(in_tuple, in_slot.cast(), false);
        }
        pg::tuplesort_puttupleslot(in_sort, in_slot.cast());
    };
    get_slot(
        in_sort: *mut Tuplesortstate,
        in_slot: *mut sift_abi::HostSlot,
    ) -> GetSlot => {
        let ok = pg::tuplesort_gettupleslot(in_sort, true, false, in_slot.cast(), ptr::null_mut());
        let mut sf = false;
        let tuple = if ok { pg::ExecFetchSlotHeapTuple(in_slot.cast(), false, &mut sf) } else { ptr::null_mut() };
        GetSlot { ok, tuple, owned: sf }
    };
    validation_next(validateindexstate: *mut ValidateIndexState) -> ValidationNext => {
        let mut d: pg::Datum = 0;
        let mut nl = false;
        let ok = pg::tuplesort_getdatum((*validateindexstate).tuplesort, true, false, &mut d, &mut nl, ptr::null_mut());
        ValidationNext { ok, key: d as u64 }
    };
    root_sort(
        in_relation: *mut sift_abi::HostRel,
        in_snapshot: *mut sift_abi::HostSnap,
    ) -> RootSort => {
        let wm = (sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) / 1024) as c_int;
        let d = pg::tuple_desc(2, |td| {
            pg::TupleDescInitEntry(td, 1, c"root".as_ptr(), INT8OID, -1, 0);
            pg::TupleDescInitEntry(td, 2, c"own".as_ptr(), INT8OID, -1, 0);
        });
        let mut sc: i16 = 1;
        let mut sop: pg::Oid = Int8LessOperator;
        let mut coll: pg::Oid = 0;
        let mut nf = false;
        let sort = pg::tuplesort_begin_heap(d, 1, &mut sc, &mut sop, &mut coll, &mut nf, wm, ptr::null_mut(), TUPLESORT_NONE);
        let input = pg::MakeSingleTupleTableSlot(d, &raw const TTSOpsVirtual);
        let output = pg::MakeSingleTupleTableSlot(d, &raw const TTSOpsMinimalTuple);
        let scan = pg::table_beginscan(in_relation.cast(), in_snapshot.cast(), 0, ptr::null_mut());
        RootSort { sort, input: input.cast(), output: output.cast(), scan }
    };
    next_slot(in_scan: *mut TableScanDescData, in_slot: *mut sift_abi::HostSlot) -> bool => {
        let ok = pg::table_scan_getnextslot(in_scan, ScanDirection::ForwardScanDirection, in_slot.cast());
        pg::CHECK_FOR_INTERRUPTS();
        ok
    };
    next_root(
        in_sort: *mut Tuplesortstate,
        in_slot: *mut sift_abi::HostSlot,
    ) -> NextRoot => {
        let ok = pg::tuplesort_gettupleslot(in_sort, true, false, in_slot.cast(), ptr::null_mut());
        pg::CHECK_FOR_INTERRUPTS();
        let (mut root, mut own) = (0i64, 0i64);
        if ok {
            let mut nl = false;
            root = pg::slot_getattr(in_slot.cast(), 1, &mut nl) as i64;
            own = pg::slot_getattr(in_slot.cast(), 2, &mut nl) as i64;
        }
        NextRoot { ok, root, own }
    };
    end_bitmap(in_scan: *mut TableScanDescData) => {
        pg::end_bitmap_scan(in_scan);
    };
    sample_block(
        samplescanstate: *mut SampleScanState,
        in_block: u32,
        in_number: u32,
    ) -> u32 => {
        let tsm = (*samplescanstate).tsmroutine.cast::<TsmRoutinePrefix>();
        match (*tsm).next_sample_block {
            Some(f) => f(samplescanstate, in_block),
            None => if in_number == sift_abi::pg::INVALID_BLOCK_NUMBER { 0 } else { in_number + 1 },
        }
    };
    sample_tuple(
        samplescanstate: *mut SampleScanState,
        in_block: u32,
        offsetnumber: u16,
    ) -> u16 => {
        let tsm = (*samplescanstate).tsmroutine.cast::<TsmRoutinePrefix>();
        match (*tsm).next_sample_tuple {
            Some(f) => f(samplescanstate, in_block, offsetnumber),
            None => 0,
        }
    };
}
pub fn end_sort(in_sort: Option<core::ptr::NonNull<Tuplesortstate>>) -> Result<(), SiftError> {
    let Some(sort) = in_sort else {
        return Ok(());
    };
    sift_pg_base::pg::tuplesort_end(sort)
}
unsafe extern "C-unwind" fn calls_fn_walker(node: *mut sift_pg_sys::pg::Node, ctx: *mut c_void) -> bool {
    use sift_pg_sys::pg::{self, NodeTag};
    // SAFETY: `node` is null or a live PG expression tree node.
    unsafe {
        let Some(n) = node.as_ref() else { return false };
        let par = !ctx.is_null();
        let fid = match n.type_ {
            NodeTag::T_FuncExpr => (*node.cast::<pg::FuncExpr>()).funcid,
            NodeTag::T_OpExpr | NodeTag::T_DistinctExpr | NodeTag::T_NullIfExpr => {
                pg::set_opfuncid(node.cast());
                (*node.cast::<pg::OpExpr>()).opfuncid
            }
            NodeTag::T_ScalarArrayOpExpr if !par => {
                pg::set_sa_opfuncid(node.cast());
                (*node.cast::<pg::ScalarArrayOpExpr>()).opfuncid
            }
            _ => 0,
        };
        if fid != 0
            && if par { pg::func_parallel(fid) == pg::PROPARALLEL_UNSAFE } else { fid >= pg::FirstNormalObjectId }
        {
            return true;
        }
        pg::expression_tree_walker_impl(node, Some(calls_fn_walker), ctx)
    }
}
pg_try! {
    calls_function(in_str: *mut core::ffi::c_char, in_bool: bool) -> bool => {
        let node = sift_pg_sys::pg::stringToNode(in_str).cast::<sift_pg_sys::pg::Node>();
        calls_fn_walker(node, if in_bool { core::ptr::without_provenance_mut(1) } else { core::ptr::null_mut() })
    };
    index_restrictions(in_oid: u32, in_bool: bool) -> i32 => {
        use sift_pg_sys::pg::{self, SysCacheIdentifier};
        if in_bool {
            let ix = pg::index_open(in_oid, pg::NoLock as i32);
            let bad = (*(*ix).rd_rel).relam != pg::BTREE_AM_OID
                || !pg::RelationGetIndexExpressions(ix).is_null()
                || !pg::RelationGetIndexPredicate(ix).is_null();
            pg::index_close(ix, pg::NoLock as i32);
            i32::from(bad)
        } else {
            let tup = pg::SearchSysCache1(SysCacheIdentifier::INDEXRELID, pg::ObjectIdGetDatum(in_oid));
            let code = if !tup.is_null() {
                let idx = &*pg::GETSTRUCT::<pg::FormData_pg_index>(tup);
                let c = if idx.indisunique { 2 } else if idx.indisexclusion { 3 } else { 0 };
                pg::ReleaseSysCache(tup);
                c
            } else {
                0
            };
            if code != 0 {
                code
            } else {
                let idx = pg::index_open(in_oid, pg::AccessShareLock as i32);
                let bad = calls_fn_walker(pg::RelationGetIndexExpressions(idx).cast(), core::ptr::null_mut())
                    || calls_fn_walker(pg::RelationGetIndexPredicate(idx).cast(), core::ptr::null_mut());
                pg::index_close(idx, pg::AccessShareLock as i32);
                if bad { 4 } else { 0 }
            }
        }
    };
}
#[repr(C)]
struct CManifestPublishLock {
    lock: *mut c_void,
    _rest: [usize; 3],
}
unsafe extern "C-unwind" {
    fn sift_manifest_publish_lock(rel: *mut sift_abi::HostRel, mode: i32) -> CManifestPublishLock;
}
pg_try! {
    lazy_granule(in_relation: *mut sift_abi::HostRel, in_granule: *mut c_void, in_chunk: i32) => {
        let mut ch = in_chunk;
        let lazy = (*in_granule.cast::<crate::types::CSiftF2GranuleBuf>()).lazy;
        sift_pg_col::gran::tramps::sift_lazy_granule_load(in_relation, lazy.cast(), &mut ch, 1);
    };
    global_vis(in_relation: *mut sift_abi::HostRel) -> *mut GlobalVisState => sift_pg_sys::pg::GlobalVisTestFor(in_relation.cast());
    snapshot_self() -> *mut sift_abi::HostSnap => (&raw mut sift_pg_sys::pg::SnapshotSelfData).cast();
    snapshot_any() -> *mut sift_abi::HostSnap => (&raw mut sift_pg_sys::pg::SnapshotAnyData).cast();
    publish_lock(in_relation: *mut sift_abi::HostRel) -> *mut c_void => sift_manifest_publish_lock(in_relation, sift_pg_sys::pg::LWLockMode::LW_SHARED.0 as i32).lock;
}
