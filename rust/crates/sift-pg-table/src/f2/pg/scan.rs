use super::{SiftErrBuf, SiftError, SiftStatus, c_void};
use sift_abi::handles::SiftTblParallel;
use sift_pg_base::sys::pg::{
    BufferAccessStrategyData, GlobalVisState, HeapTupleData, IndexBulkDeleteResult, SampleScanState, TableScanDescData,
    Tuplesortstate, VacuumParams, ValidateIndexState,
};
sift_pg_base::pg_extern! {
    pub fn sift_table_pg_init_parallel(tblparallel: *mut SiftTblParallel, in_relation: *mut sift_abi::HostRel);
}
pg_call!(build_callback(
    in_relation: *mut sift_abi::HostRel,
    in_info: *mut sift_abi::PgIndexInfo,
    estate: *mut sift_abi::PgExecutorState,
    exprcontext: *mut sift_abi::PgExprContext,
    in_slot: *mut sift_abi::HostSlot,
    indexbuildcallback: *mut c_void,
    in_arg: *mut c_void,
    in_amount: u64,
    in_bool: bool
) => sift_table_pg_build_callback);
pg_call!(end_executor(
    in_snapshot: *mut sift_abi::HostSnap,
    in_slot: *mut sift_abi::HostSlot,
    estate: *mut sift_abi::PgExecutorState,
    in_info: *mut sift_abi::PgIndexInfo,
    in_bool: bool
) => sift_table_pg_end_executor);
pg_call!(prepare_executor(
    in_relation: *mut sift_abi::HostRel,
    in_info: *mut sift_abi::PgIndexInfo
) -> PrepareExecutor {
    estate: *mut sift_abi::PgExecutorState,
    context: *mut sift_abi::PgExprContext,
    slot: *mut sift_abi::HostSlot
} => sift_table_pg_prepare_executor);
pg_call!(validate_version(
    in_relation: *mut sift_abi::HostRel,
    in_relation2: *mut sift_abi::HostRel,
    in_info: *mut sift_abi::PgIndexInfo,
    estate: *mut sift_abi::PgExecutorState,
    exprcontext: *mut sift_abi::PgExprContext,
    in_slot: *mut sift_abi::HostSlot,
    in_snapshot: *mut sift_abi::HostSnap,
    validateindexstate: *mut ValidateIndexState,
    in_amount: i64,
    in_amount2: i64
) => sift_table_pg_validate_version);
pg_call!(validate_tuple(
    in_relation: *mut sift_abi::HostRel,
    in_relation2: *mut sift_abi::HostRel,
    in_info: *mut sift_abi::PgIndexInfo,
    estate: *mut sift_abi::PgExecutorState,
    exprcontext: *mut sift_abi::PgExprContext,
    in_slot: *mut sift_abi::HostSlot,
    validateindexstate: *mut ValidateIndexState,
    in_amount: u64
) => sift_table_pg_validate_tuple);
pg_call!(index_attrs(in_info: *mut sift_abi::PgIndexInfo) -> *mut sift_abi::PgBitmapset => sift_table_pg_index_attrs);
pg_call!(vacuum_indexes(
    in_relation: *mut sift_abi::HostRel
) -> VacuumIndexes {
    count: i32,
    indexes: *mut c_void,
    stats: *mut c_void
} => sift_table_pg_vacuum_indexes);
pg_call!(bulk_delete(
    in_relation: *mut sift_abi::HostRel,
    in_relation2: *mut sift_abi::HostRel,
    indexbulkdeleteresult: *mut IndexBulkDeleteResult,
    bufferaccessstrategy: *mut BufferAccessStrategyData,
    indexbulkdeletecallback: *mut c_void,
    in_arg: *mut c_void,
    in_number: i32
) => sift_table_pg_bulk_delete);
pg_call!(cleanup_indexes(
    in_relation: *mut sift_abi::HostRel,
    in_relation2: *mut sift_abi::HostRel,
    indexbulkdeleteresult: *mut IndexBulkDeleteResult,
    bufferaccessstrategy: *mut BufferAccessStrategyData,
    in_count: f64,
    in_number: i32
) => sift_table_pg_cleanup_indexes);
pg_call!(vacuum_cutoffs(
    in_relation: *mut sift_abi::HostRel,
    vacuumparams: *mut VacuumParams
) -> VacuumCutoffs {
    xmin: u32,
    oldest: u32,
    aggressive: bool,
    truncate: bool,
    level: i32
} => sift_table_pg_vacuum_cutoffs);
pg_call!(vacuum_relation(in_relation: *mut sift_abi::HostRel, in_bool: bool) => sift_table_pg_vacuum_relation);
pg_call!(reloptions(in_oid: u32) -> *mut sift_abi::PgList => sift_table_pg_reloptions);
pg_call!(cluster_sort(
    in_relation: *mut sift_abi::HostRel,
    in_relation2: *mut sift_abi::HostRel
) -> *mut Tuplesortstate => sift_table_pg_cluster_sort);
pg_call!(begin_scan(
    in_relation: *mut sift_abi::HostRel,
    in_snapshot: *mut sift_abi::HostSnap,
    in_bool: bool
) -> *mut TableScanDescData => sift_table_pg_begin_scan);
pg_call!(put_tuple(in_sort: *mut Tuplesortstate, in_tuple: *mut HeapTupleData) => sift_table_pg_put_tuple);
pg_call!(finish_scan(in_scan: *mut TableScanDescData, in_sort: *mut Tuplesortstate) => sift_table_pg_finish_scan);
pg_call!(get_tuple(in_sort: *mut Tuplesortstate) -> *mut HeapTupleData => sift_table_pg_get_tuple);
pub fn end_sort(in_sort: Option<core::ptr::NonNull<Tuplesortstate>>) -> Result<(), sift_host::SiftError> {
    let Some(sort) = in_sort else {
        return Ok(());
    };
    sift_pg_base::pg::tuplesort_end(sort)
}
pg_try! {
    end_index_scan(indexscandesc: *mut sift_abi::HostIndexScan) => sift_pg_sys::pg::index_endscan(indexscandesc.cast());
    minimal_slot(in_descriptor: *mut sift_abi::PgTupleDesc) -> *mut sift_abi::HostSlot =>
        sift_pg_base::pg::server::MakeSingleTupleTableSlot(in_descriptor, &raw const sift_pg_sys::pg::TTSOpsMinimalTuple);
}
pg_call!(begin_index_scan(
    in_relation: *mut sift_abi::HostRel,
    in_relation2: *mut sift_abi::HostRel
) -> *mut sift_abi::HostIndexScan => sift_table_pg_begin_index_scan);
pg_call!(next_tid(indexscandesc: *mut sift_abi::HostIndexScan) -> NextTid { ok: bool, key: u64 } => sift_table_pg_next_tid);
pg_call!(heap_sort(
    in_descriptor: *mut sift_abi::PgTupleDesc,
    attrnumber: *mut i16,
    in_oid: *mut u32,
    in_oid2: *mut u32,
    in_number: i32
) -> HeapSort { sort: *mut Tuplesortstate, slot: *mut sift_abi::HostSlot } => sift_table_pg_heap_sort);
pg_call!(put_slot(
    in_sort: *mut Tuplesortstate,
    in_slot: *mut sift_abi::HostSlot,
    in_tuple: *mut HeapTupleData
) => sift_table_pg_put_slot);
pg_call!(get_slot(
    in_sort: *mut Tuplesortstate,
    in_slot: *mut sift_abi::HostSlot
) -> GetSlot { ok: bool, tuple: *mut HeapTupleData, owned: bool } => sift_table_pg_get_slot);
pg_call!(validation_next(
    validateindexstate: *mut ValidateIndexState
) -> ValidationNext { ok: bool, key: u64 } => sift_table_pg_validation_next);
pg_call!(root_sort(
    in_relation: *mut sift_abi::HostRel,
    in_snapshot: *mut sift_abi::HostSnap
) -> RootSort {
    sort: *mut Tuplesortstate,
    input: *mut sift_abi::HostSlot,
    output: *mut sift_abi::HostSlot,
    scan: *mut TableScanDescData
} => sift_table_pg_root_sort);
pg_call!(next_slot(in_scan: *mut TableScanDescData, in_slot: *mut sift_abi::HostSlot) -> bool => sift_table_pg_next_slot);
pg_call!(next_root(
    in_sort: *mut Tuplesortstate,
    in_slot: *mut sift_abi::HostSlot
) -> NextRoot { ok: bool, root: i64, own: i64 } => sift_table_pg_next_root);
pg_call!(end_bitmap(in_scan: *mut TableScanDescData) => sift_table_pg_end_bitmap);
#[inline]
pub fn init_parallel(tblparallel: &mut SiftTblParallel, in_relation: &sift_abi::HostRel) {
    unsafe { sift_table_pg_init_parallel(tblparallel, in_relation.as_ptr()) };
}
pg_call!(sample_block(
    samplescanstate: *mut SampleScanState,
    in_block: u32,
    in_number: u32
) -> u32 => sift_table_pg_sample_block);
pg_call!(sample_tuple(
    samplescanstate: *mut SampleScanState,
    in_block: u32,
    offsetnumber: u16
) -> u16 => sift_table_pg_sample_tuple);
pg_call!(calls_function(in_str: *mut core::ffi::c_char, in_bool: bool) -> bool => sift_table_pg_calls_function);
pg_call!(index_restrictions(in_oid: u32, in_bool: bool) -> i32 => sift_table_pg_index_restrictions);
pg_call!(lazy_granule(
    in_relation: *mut sift_abi::HostRel,
    in_granule: *mut c_void,
    in_chunk: i32
) => sift_table_pg_lazy_granule);
pg_call!(global_vis(in_relation: *mut sift_abi::HostRel) -> *mut GlobalVisState => sift_table_pg_global_vis);
pg_try! {
    snapshot_self() -> *mut sift_abi::HostSnap => (&raw mut sift_pg_sys::pg::SnapshotSelfData).cast();
    snapshot_any() -> *mut sift_abi::HostSnap => (&raw mut sift_pg_sys::pg::SnapshotAnyData).cast();
}
pg_call!(publish_lock(in_relation: *mut sift_abi::HostRel) -> *mut c_void => sift_table_pg_publish_lock);
