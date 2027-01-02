//! Scope key-store Table AM handler (`sift_values_handler`), ported from `postgres/am/table/f1_store.c`.

use crate::ks::vs_refuse_rel;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use sift_abi::HostRel;
use sift_pg_sys::pg::{
    self, BlockNumber, BulkInsertStateData, CommandId, Datum, IndexBuildCallback, IndexInfo, ItemPointer, MultiXactId,
    ParallelTableScanDesc, ReadStream, RelFileLocator, Relation, RelationGetNumberOfBlocks, SampleScanState,
    ScanDirection, ScanKeyData, Snapshot, TableAmRoutine, TableScanDesc, TableScanDescData, TransactionId,
    TupleTableSlot, ValidateIndexState,
};
use std::sync::OnceLock;

unsafe extern "C-unwind" {
    fn sift_tbl_routine() -> *const TableAmRoutine;
}

static VS_METHODS: OnceLock<usize> = OnceLock::new();

unsafe extern "C-unwind" fn vs_scan_begin(
    rel: Relation,
    s: Snapshot,
    _nk: c_int,
    _k: *mut ScanKeyData,
    p: ParallelTableScanDesc,
    f: u32,
) -> TableScanDesc {
    unsafe {
        let sc = pg::palloc0(size_of::<TableScanDescData>()).cast::<TableScanDescData>();
        (*sc).rs_rd = rel;
        (*sc).rs_snapshot = s;
        (*sc).rs_flags = f;
        (*sc).rs_parallel = p;
        sc
    }
}

unsafe extern "C-unwind" fn vs_scan_end(sc: TableScanDesc) {
    unsafe {
        if ((*sc).rs_flags & pg::ScanOptions::SO_TEMP_SNAPSHOT.0) != 0 {
            pg::UnregisterSnapshot((*sc).rs_snapshot);
        }
        pg::pfree(sc.cast());
    }
}

unsafe extern "C-unwind" fn vs_scan_rescan(
    _scan: TableScanDesc,
    _key: *mut ScanKeyData,
    _set_params: bool,
    _allow_strat: bool,
    _allow_sync: bool,
    _allow_pagemode: bool,
) {
}

unsafe extern "C-unwind" fn vs_getnext(_sc: TableScanDesc, _d: ScanDirection, sl: *mut TupleTableSlot) -> bool {
    unsafe { pg::ExecClearTuple(sl) };
    false
}

unsafe extern "C-unwind" fn vs_set_tidrange(_scan: TableScanDesc, _min: ItemPointer, _max: ItemPointer) {}

unsafe extern "C-unwind" fn vs_analyze_block(_scan: TableScanDesc, _stream: *mut ReadStream) -> bool {
    false
}

unsafe extern "C-unwind" fn vs_analyze_tuple(
    _scan: TableScanDesc,
    _oldest: TransactionId,
    _live: *mut f64,
    _dead: *mut f64,
    _slot: *mut TupleTableSlot,
) -> bool {
    false
}

unsafe extern "C-unwind" fn vs_sample_block(_scan: TableScanDesc, _state: *mut SampleScanState) -> bool {
    false
}

unsafe extern "C-unwind" fn vs_sample_tuple(
    _scan: TableScanDesc,
    _state: *mut SampleScanState,
    _slot: *mut TupleTableSlot,
) -> bool {
    false
}

unsafe extern "C-unwind" fn vs_tuple_insert(
    rel: Relation,
    _slot: *mut TupleTableSlot,
    _cid: CommandId,
    _options: c_int,
    _bistate: *mut BulkInsertStateData,
) {
    unsafe { vs_refuse_rel(&*rel.cast::<HostRel>()) };
}

unsafe extern "C-unwind" fn vs_validate_scan(
    rel: Relation,
    _index: Relation,
    _info: *mut IndexInfo,
    _snap: Snapshot,
    _state: *mut ValidateIndexState,
) {
    unsafe { vs_refuse_rel(&*rel.cast::<HostRel>()) };
}

unsafe extern "C-unwind" fn vs_insert_spec(
    rel: Relation,
    _slot: *mut TupleTableSlot,
    _cid: CommandId,
    _options: c_int,
    _bistate: *mut BulkInsertStateData,
    _spec: u32,
) {
    unsafe { vs_refuse_rel(&*rel.cast::<HostRel>()) };
}

unsafe extern "C-unwind" fn vs_complete_spec(rel: Relation, _slot: *mut TupleTableSlot, _spec: u32, _succeeded: bool) {
    unsafe { vs_refuse_rel(&*rel.cast::<HostRel>()) };
}

unsafe extern "C-unwind" fn vs_multi_insert(
    rel: Relation,
    _slots: *mut *mut TupleTableSlot,
    _nslots: c_int,
    _cid: CommandId,
    _options: c_int,
    _bistate: *mut BulkInsertStateData,
) {
    unsafe { vs_refuse_rel(&*rel.cast::<HostRel>()) };
}

unsafe extern "C-unwind" fn vs_truncate(rel: Relation) {
    unsafe { vs_refuse_rel(&*rel.cast::<HostRel>()) };
}

unsafe extern "C-unwind" fn vs_index_build(
    rel: Relation,
    _index: Relation,
    _info: *mut IndexInfo,
    _allow_sync: bool,
    _anyvisible: bool,
    _progress: bool,
    _start: BlockNumber,
    _nblocks: BlockNumber,
    _cb: IndexBuildCallback,
    _cb_state: *mut c_void,
    _scan: TableScanDesc,
) -> f64 {
    unsafe { vs_refuse_rel(&*rel.cast::<HostRel>()) };
    0.0
}

unsafe extern "C-unwind" fn vs_new_loc(
    rel: Relation,
    nl: *const RelFileLocator,
    pers: c_char,
    fx: *mut TransactionId,
    mm: *mut MultiXactId,
) {
    unsafe {
        let cur = (*rel).rd_locator;
        let dst = *nl;
        let same = cur.relNumber == dst.relNumber && cur.dbOid == dst.dbOid && cur.spcOid == dst.spcOid;
        if !same && RelationGetNumberOfBlocks(rel) > 0 {
            vs_refuse_rel(&*rel.cast::<HostRel>());
        }
        if let Some(f) = (*sift_tbl_routine()).relation_set_new_filelocator {
            f(rel, nl, pers, fx, mm);
        }
    }
}

unsafe extern "C-unwind" fn vs_est(r: Relation, _aw: *mut i32, p: *mut BlockNumber, t: *mut f64, av: *mut f64) {
    unsafe {
        *p = RelationGetNumberOfBlocks(r);
        *t = 0.0;
        *av = 0.0;
    }
}

/// Returns the `TableAmRoutine` pointer for `sift_values_handler` as a `Datum`.
pub fn values_handler_datum() -> Datum {
    *VS_METHODS.get_or_init(|| unsafe {
        let mut tam = *sift_tbl_routine();
        tam.scan_begin = Some(vs_scan_begin);
        tam.scan_end = Some(vs_scan_end);
        tam.scan_rescan = Some(vs_scan_rescan);
        tam.scan_getnextslot = Some(vs_getnext);
        tam.scan_getnextslot_tidrange = Some(vs_getnext);
        tam.scan_set_tidrange = Some(vs_set_tidrange);
        tam.parallelscan_estimate = Some(pg::table_block_parallelscan_estimate);
        tam.parallelscan_initialize = Some(pg::table_block_parallelscan_initialize);
        tam.parallelscan_reinitialize = Some(pg::table_block_parallelscan_reinitialize);
        tam.scan_analyze_next_block = Some(vs_analyze_block);
        tam.scan_analyze_next_tuple = Some(vs_analyze_tuple);
        tam.scan_sample_next_block = Some(vs_sample_block);
        tam.scan_sample_next_tuple = Some(vs_sample_tuple);
        tam.tuple_insert = Some(vs_tuple_insert);
        tam.index_validate_scan = Some(vs_validate_scan);
        tam.tuple_insert_speculative = Some(vs_insert_spec);
        tam.tuple_complete_speculative = Some(vs_complete_spec);
        tam.multi_insert = Some(vs_multi_insert);
        tam.relation_nontransactional_truncate = Some(vs_truncate);
        tam.index_build_range_scan = Some(vs_index_build);
        tam.relation_set_new_filelocator = Some(vs_new_loc);
        tam.relation_estimate_size = Some(vs_est);
        sift_pg_sys::version::patch_values_tam(&mut tam);
        Box::into_raw(Box::new(tam)) as usize
    }) as Datum
}
