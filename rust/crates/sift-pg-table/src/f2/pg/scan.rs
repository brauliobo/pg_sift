use super::{SiftErrBuf, SiftError, SiftStatus, c_void};
unsafe extern "C" {
    pub fn sift_table_pg_build_callback(
        in_relation: *mut sift_abi::HostRel,
        in_info: *mut c_void,
        estate: *mut sift_abi::PgExecutorState,
        exprcontext: *mut c_void,
        in_slot: *mut c_void,
        indexbuildcallback: *mut c_void,
        in_arg: *mut c_void,
        in_amount: u64,
        in_bool: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_end_executor(
        in_snapshot: *mut sift_abi::HostSnap,
        in_slot: *mut c_void,
        estate: *mut sift_abi::PgExecutorState,
        in_info: *mut c_void,
        in_bool: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_prepare_executor(
        in_relation: *mut sift_abi::HostRel,
        in_info: *mut c_void,
        out_estate: *mut *mut sift_abi::PgExecutorState,
        out_context: *mut *mut c_void,
        out_slot: *mut *mut sift_abi::HostSlot,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_validate_version(
        in_relation: *mut sift_abi::HostRel,
        in_relation2: *mut sift_abi::HostRel,
        in_info: *mut c_void,
        estate: *mut sift_abi::PgExecutorState,
        exprcontext: *mut c_void,
        in_slot: *mut c_void,
        in_snapshot: *mut sift_abi::HostSnap,
        validateindexstate: *mut c_void,
        in_amount: i64,
        in_amount2: i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_validate_tuple(
        in_relation: *mut sift_abi::HostRel,
        in_relation2: *mut sift_abi::HostRel,
        in_info: *mut c_void,
        estate: *mut sift_abi::PgExecutorState,
        exprcontext: *mut c_void,
        in_slot: *mut c_void,
        validateindexstate: *mut c_void,
        in_amount: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_index_attrs(
        in_info: *mut c_void,
        out_attrs: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_vacuum_indexes(
        in_relation: *mut sift_abi::HostRel,
        out_count: *mut i32,
        out_indexes: *mut *mut c_void,
        out_stats: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_bulk_delete(
        in_relation: *mut sift_abi::HostRel,
        in_relation2: *mut sift_abi::HostRel,
        indexbulkdeleteresult: *mut c_void,
        bufferaccessstrategy: *mut c_void,
        indexbulkdeletecallback: *mut c_void,
        in_arg: *mut c_void,
        in_number: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_cleanup_indexes(
        in_relation: *mut sift_abi::HostRel,
        in_relation2: *mut sift_abi::HostRel,
        indexbulkdeleteresult: *mut c_void,
        bufferaccessstrategy: *mut c_void,
        in_count: f64,
        in_number: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_vacuum_cutoffs(
        in_relation: *mut sift_abi::HostRel,
        vacuumparams: *mut c_void,
        out_xmin: *mut u32,
        out_oldest: *mut u32,
        out_aggressive: *mut bool,
        out_truncate: *mut bool,
        out_level: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_vacuum_relation(
        in_relation: *mut sift_abi::HostRel,
        in_bool: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_reloptions(
        in_oid: u32,
        out_options: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_cluster_sort(
        in_relation: *mut sift_abi::HostRel,
        in_relation2: *mut sift_abi::HostRel,
        out_sort: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_begin_scan(
        in_relation: *mut sift_abi::HostRel,
        in_snapshot: *mut sift_abi::HostSnap,
        in_bool: bool,
        out_scan: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_put_tuple(
        in_sort: *mut c_void,
        in_tuple: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_finish_scan(
        in_scan: *mut c_void,
        in_sort: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_get_tuple(
        in_sort: *mut c_void,
        out_tuple: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    #[link_name = "sift_pg_tuplesort_end"]
    pub fn sift_table_pg_end_sort(in_sort: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_table_pg_begin_index_scan(
        in_relation: *mut sift_abi::HostRel,
        in_relation2: *mut sift_abi::HostRel,
        out_scan: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_next_tid(
        indexscandesc: *mut c_void,
        out_ok: *mut bool,
        out_key: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_end_index_scan(
        indexscandesc: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_heap_sort(
        in_descriptor: *mut c_void,
        attrnumber: *mut c_void,
        in_oid: *mut c_void,
        in_oid2: *mut c_void,
        in_number: i32,
        out_sort: *mut *mut c_void,
        out_slot: *mut *mut sift_abi::HostSlot,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_put_slot(
        in_sort: *mut c_void,
        in_slot: *mut c_void,
        in_tuple: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_minimal_slot(
        in_descriptor: *mut c_void,
        out_slot: *mut *mut sift_abi::HostSlot,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_get_slot(
        in_sort: *mut c_void,
        in_slot: *mut c_void,
        out_ok: *mut bool,
        out_tuple: *mut *mut c_void,
        out_owned: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_validation_next(
        validateindexstate: *mut c_void,
        out_ok: *mut bool,
        out_key: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_root_sort(
        in_relation: *mut sift_abi::HostRel,
        in_snapshot: *mut sift_abi::HostSnap,
        out_sort: *mut *mut c_void,
        out_input: *mut *mut c_void,
        out_output: *mut *mut c_void,
        out_scan: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_next_slot(
        in_scan: *mut c_void,
        in_slot: *mut c_void,
        out_value: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_next_root(
        in_sort: *mut c_void,
        in_slot: *mut c_void,
        out_ok: *mut bool,
        out_root: *mut i64,
        out_own: *mut i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_end_bitmap(in_scan: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_table_pg_init_parallel(
        tblparallel: *mut c_void,
        in_relation: *mut sift_abi::HostRel,
    );
    pub fn sift_table_pg_sample_block(
        samplescanstate: *mut c_void,
        in_block: u32,
        in_number: u32,
        out_value: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_sample_tuple(
        samplescanstate: *mut c_void,
        in_block: u32,
        offsetnumber: u16,
        out_value: *mut u16,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_calls_function(
        in_str: *mut c_void,
        in_bool: bool,
        out_value: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_index_restrictions(
        in_oid: u32,
        in_bool: bool,
        out_value: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
pg_call!(build_callback(
    in_relation: *mut sift_abi::HostRel,
    in_info: *mut c_void,
    estate: *mut sift_abi::PgExecutorState,
    exprcontext: *mut c_void,
    in_slot: *mut c_void,
    indexbuildcallback: *mut c_void,
    in_arg: *mut c_void,
    in_amount: u64,
    in_bool: bool
) => sift_table_pg_build_callback);
pg_call!(end_executor(
    in_snapshot: *mut sift_abi::HostSnap,
    in_slot: *mut c_void,
    estate: *mut sift_abi::PgExecutorState,
    in_info: *mut c_void,
    in_bool: bool
) => sift_table_pg_end_executor);
pg_call!(prepare_executor(
    in_relation: *mut sift_abi::HostRel,
    in_info: *mut c_void
) -> PrepareExecutor {
    estate: *mut sift_abi::PgExecutorState,
    context: *mut c_void,
    slot: *mut sift_abi::HostSlot
} => sift_table_pg_prepare_executor);
pg_call!(validate_version(
    in_relation: *mut sift_abi::HostRel,
    in_relation2: *mut sift_abi::HostRel,
    in_info: *mut c_void,
    estate: *mut sift_abi::PgExecutorState,
    exprcontext: *mut c_void,
    in_slot: *mut c_void,
    in_snapshot: *mut sift_abi::HostSnap,
    validateindexstate: *mut c_void,
    in_amount: i64,
    in_amount2: i64
) => sift_table_pg_validate_version);
pg_call!(validate_tuple(
    in_relation: *mut sift_abi::HostRel,
    in_relation2: *mut sift_abi::HostRel,
    in_info: *mut c_void,
    estate: *mut sift_abi::PgExecutorState,
    exprcontext: *mut c_void,
    in_slot: *mut c_void,
    validateindexstate: *mut c_void,
    in_amount: u64
) => sift_table_pg_validate_tuple);
pg_call!(index_attrs(in_info: *mut c_void) -> *mut c_void => sift_table_pg_index_attrs);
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
    indexbulkdeleteresult: *mut c_void,
    bufferaccessstrategy: *mut c_void,
    indexbulkdeletecallback: *mut c_void,
    in_arg: *mut c_void,
    in_number: i32
) => sift_table_pg_bulk_delete);
pg_call!(cleanup_indexes(
    in_relation: *mut sift_abi::HostRel,
    in_relation2: *mut sift_abi::HostRel,
    indexbulkdeleteresult: *mut c_void,
    bufferaccessstrategy: *mut c_void,
    in_count: f64,
    in_number: i32
) => sift_table_pg_cleanup_indexes);
pg_call!(vacuum_cutoffs(
    in_relation: *mut sift_abi::HostRel,
    vacuumparams: *mut c_void
) -> VacuumCutoffs {
    xmin: u32,
    oldest: u32,
    aggressive: bool,
    truncate: bool,
    level: i32
} => sift_table_pg_vacuum_cutoffs);
pg_call!(vacuum_relation(in_relation: *mut sift_abi::HostRel, in_bool: bool) => sift_table_pg_vacuum_relation);
pg_call!(reloptions(in_oid: u32) -> *mut c_void => sift_table_pg_reloptions);
pg_call!(cluster_sort(
    in_relation: *mut sift_abi::HostRel,
    in_relation2: *mut sift_abi::HostRel
) -> *mut c_void => sift_table_pg_cluster_sort);
pg_call!(begin_scan(
    in_relation: *mut sift_abi::HostRel,
    in_snapshot: *mut sift_abi::HostSnap,
    in_bool: bool
) -> *mut c_void => sift_table_pg_begin_scan);
pg_call!(put_tuple(in_sort: *mut c_void, in_tuple: *mut c_void) => sift_table_pg_put_tuple);
pg_call!(finish_scan(in_scan: *mut c_void, in_sort: *mut c_void) => sift_table_pg_finish_scan);
pg_call!(get_tuple(in_sort: *mut c_void) -> *mut c_void => sift_table_pg_get_tuple);
pg_call!(end_sort(in_sort: *mut c_void) => sift_table_pg_end_sort);
pg_call!(begin_index_scan(
    in_relation: *mut sift_abi::HostRel,
    in_relation2: *mut sift_abi::HostRel
) -> *mut c_void => sift_table_pg_begin_index_scan);
pg_call!(next_tid(indexscandesc: *mut c_void) -> NextTid { ok: bool, key: u64 } => sift_table_pg_next_tid);
pg_call!(end_index_scan(indexscandesc: *mut c_void) => sift_table_pg_end_index_scan);
pg_call!(heap_sort(
    in_descriptor: *mut c_void,
    attrnumber: *mut c_void,
    in_oid: *mut c_void,
    in_oid2: *mut c_void,
    in_number: i32
) -> HeapSort { sort: *mut c_void, slot: *mut sift_abi::HostSlot } => sift_table_pg_heap_sort);
pg_call!(put_slot(
    in_sort: *mut c_void,
    in_slot: *mut c_void,
    in_tuple: *mut c_void
) => sift_table_pg_put_slot);
pg_call!(minimal_slot(in_descriptor: *mut c_void) -> *mut sift_abi::HostSlot => sift_table_pg_minimal_slot);
pg_call!(get_slot(
    in_sort: *mut c_void,
    in_slot: *mut c_void
) -> GetSlot { ok: bool, tuple: *mut c_void, owned: bool } => sift_table_pg_get_slot);
pg_call!(validation_next(
    validateindexstate: *mut c_void
) -> ValidationNext { ok: bool, key: u64 } => sift_table_pg_validation_next);
pg_call!(root_sort(
    in_relation: *mut sift_abi::HostRel,
    in_snapshot: *mut sift_abi::HostSnap
) -> RootSort {
    sort: *mut c_void,
    input: *mut c_void,
    output: *mut c_void,
    scan: *mut c_void
} => sift_table_pg_root_sort);
pg_call!(next_slot(in_scan: *mut c_void, in_slot: *mut c_void) -> bool => sift_table_pg_next_slot);
pg_call!(next_root(
    in_sort: *mut c_void,
    in_slot: *mut c_void
) -> NextRoot { ok: bool, root: i64, own: i64 } => sift_table_pg_next_root);
pg_call!(end_bitmap(in_scan: *mut c_void) => sift_table_pg_end_bitmap);
#[inline]
pub fn init_parallel(
    tblparallel: *mut c_void,
    in_relation: *mut sift_abi::HostRel,
) -> Result<(), SiftError> {
    unsafe { sift_table_pg_init_parallel(tblparallel, in_relation) };
    Ok(())
}
pg_call!(sample_block(
    samplescanstate: *mut c_void,
    in_block: u32,
    in_number: u32
) -> u32 => sift_table_pg_sample_block);
pg_call!(sample_tuple(
    samplescanstate: *mut c_void,
    in_block: u32,
    offsetnumber: u16
) -> u16 => sift_table_pg_sample_tuple);
pg_call!(calls_function(in_str: *mut c_void, in_bool: bool) -> bool => sift_table_pg_calls_function);
pg_call!(index_restrictions(in_oid: u32, in_bool: bool) -> i32 => sift_table_pg_index_restrictions);
