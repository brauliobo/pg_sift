use super::{
    Datum, ExprContext, ExprState, IndexFetchTableData, ItemPointer, MinimalTuple, Oid, Relation, ScanDirection,
    ScanKeyData, ScanOptions, Snapshot, TableScanDesc, TableScanDescData, TupleTableSlot, varlena,
};
use core::ffi::c_int;
use core::ptr::null_mut;

macro_rules! call {
    ($relation:expr, $callback:ident($($arg:expr),*)) => {
        // SAFETY: GetTableAmRoutine accepts only routines with every required callback set.
        (*(*$relation).rd_tableam).$callback.unwrap_unchecked()($($arg),*)
    };
}

#[inline(always)]
unsafe fn refuse_logical_decoding() {
    // SAFETY: the backend owns both globals; the raise is the caller's to guard.
    unsafe {
        if super::CheckXidAlive != 0 && !super::bsysscan {
            super::raise(|| {
                _ = super::errmsg_internal(c"unexpected table access method call during logical decoding".as_ptr())
            });
        }
    }
}

const SCAN_FLAGS: ScanOptions = ScanOptions(
    ScanOptions::SO_TYPE_SEQSCAN.0
        | ScanOptions::SO_ALLOW_STRAT.0
        | ScanOptions::SO_ALLOW_SYNC.0
        | ScanOptions::SO_ALLOW_PAGEMODE.0,
);

/// # Safety
/// The relation must be open, the snapshot live for the scan and `keys` readable for `key_count` keys. Can raise an error.
#[inline]
pub unsafe fn table_beginscan(
    relation: Relation,
    snapshot: Snapshot,
    key_count: c_int,
    keys: *mut ScanKeyData,
) -> TableScanDesc {
    // SAFETY: the caller upholds the contract of the access method.
    unsafe { scan_begin(relation, snapshot, key_count, keys, SCAN_FLAGS) }
}

/// # Safety
/// As [`table_beginscan`].
#[inline]
pub unsafe fn table_beginscan_strat(
    relation: Relation,
    snapshot: Snapshot,
    key_count: c_int,
    keys: *mut ScanKeyData,
    allow_strategy: bool,
    allow_sync: bool,
) -> TableScanDesc {
    let mut flags = ScanOptions::SO_TYPE_SEQSCAN.0 | ScanOptions::SO_ALLOW_PAGEMODE.0;
    if allow_strategy {
        flags |= ScanOptions::SO_ALLOW_STRAT.0;
    }
    if allow_sync {
        flags |= ScanOptions::SO_ALLOW_SYNC.0;
    }
    // SAFETY: the caller upholds the contract of the access method.
    unsafe { scan_begin(relation, snapshot, key_count, keys, ScanOptions(flags)) }
}

unsafe fn scan_begin(
    relation: Relation,
    snapshot: Snapshot,
    key_count: c_int,
    keys: *mut ScanKeyData,
    flags: ScanOptions,
) -> TableScanDesc {
    // SAFETY: the caller holds the relation open and keeps the snapshot and the keys.
    unsafe {
        #[cfg(feature = "pg19")]
        refuse_logical_decoding();
        call!(relation, scan_begin(relation, snapshot, key_count, keys, null_mut(), flags.0))
    }
}

/// # Safety
/// `scan` must be an open table scan, which this call frees. Can raise an error.
#[inline]
pub unsafe fn table_endscan(scan: TableScanDesc) {
    // SAFETY: the caller passes an open scan.
    unsafe { call!((*scan.cast::<TableScanDescData>()).rs_rd, scan_end(scan)) }
}

/// # Safety
/// `scan` must be an open table scan and `slot` a slot of its table. Can raise an error.
#[inline(always)]
pub unsafe fn table_scan_getnextslot(scan: TableScanDesc, direction: ScanDirection, slot: *mut TupleTableSlot) -> bool {
    // SAFETY: the caller passes an open scan and a matching slot.
    unsafe {
        let relation = (*scan.cast::<TableScanDescData>()).rs_rd;
        (*slot).tts_tableOid = (*relation).rd_id;
        #[cfg(not(feature = "pg19"))]
        refuse_logical_decoding();
        call!(relation, scan_getnextslot(scan, direction, slot))
    }
}

/// # Safety
/// `slot` must be live and `attribute` a positive attribute number of it. Can raise an error.
#[inline(always)]
pub unsafe fn slot_getattr(slot: *mut TupleTableSlot, attribute: c_int, is_null: &mut bool) -> Datum {
    let index = (attribute - 1) as usize;
    // SAFETY: slot_getsomeattrs fills the arrays up to the attribute.
    unsafe {
        slot_getsomeattrs(slot, attribute);
        *is_null = *(*slot).tts_isnull.add(index);
        *(*slot).tts_values.add(index)
    }
}

/// # Safety
/// `slot` must be live and `attribute` at most its attribute count. Can raise an error.
#[inline(always)]
pub unsafe fn slot_getsomeattrs(slot: *mut TupleTableSlot, attribute: c_int) {
    // SAFETY: the caller passes a live slot.
    unsafe {
        if c_int::from((*slot).tts_nvalid) >= attribute {
            return;
        }
        #[cfg(feature = "pg19")]
        (*(*slot).tts_ops).getsomeattrs.unwrap_unchecked()(slot, attribute);
        #[cfg(not(feature = "pg19"))]
        super::slot_getsomeattrs_int(slot, attribute);
    }
}

/// # Safety
/// `slot` must be live. Can raise an error.
#[inline]
pub unsafe fn ExecMaterializeSlot(slot: *mut TupleTableSlot) {
    // SAFETY: the caller passes a live slot, and every kind of slot has this function.
    unsafe { (*(*slot).tts_ops).materialize.unwrap_unchecked()(slot) }
}

// SAFETY: every pointer must address a live object of its type. All of them can raise an error.
unsafe extern "C-unwind" {
    #[link_name = "sift_shim_index_fetch_begin"]
    pub fn table_index_fetch_begin(table: Relation) -> *mut IndexFetchTableData;
    #[link_name = "sift_shim_index_fetch_end"]
    pub fn table_index_fetch_end(fetch: *mut IndexFetchTableData);
    #[link_name = "sift_shim_index_fetch_tuple"]
    pub fn table_index_fetch_tuple(
        fetch: *mut IndexFetchTableData,
        tid: ItemPointer,
        snapshot: Snapshot,
        slot: *mut TupleTableSlot,
        again: *mut bool,
        all_dead: *mut bool,
    ) -> bool;
    #[link_name = "sift_shim_clear_slot"]
    pub fn ExecClearTuple(slot: *mut TupleTableSlot) -> *mut TupleTableSlot;
    #[link_name = "sift_shim_copy_slot"]
    pub fn ExecCopySlot(to: *mut TupleTableSlot, from: *mut TupleTableSlot) -> *mut TupleTableSlot;
    #[link_name = "sift_shim_copy_minimal"]
    pub fn ExecCopySlotMinimalTuple(slot: *mut TupleTableSlot) -> MinimalTuple;
    #[link_name = "sift_shim_qual"]
    pub fn ExecQual(qual: *mut ExprState, context: *mut ExprContext) -> bool;
    #[link_name = "sift_shim_eval_expr"]
    pub fn ExecEvalExprSwitchContext(state: *mut ExprState, context: *mut ExprContext, is_null: *mut bool) -> Datum;
    #[link_name = "sift_shim_check_interrupts"]
    pub fn CHECK_FOR_INTERRUPTS();
    /// # Safety
    /// `toast` must be open, `length` bytes from `offset` must be inside the `size` bytes of `value`, and `slice` must
    /// have room for a header and for them. Can raise an error.
    #[link_name = "sift_shim_table_relation_fetch_toast_slice"]
    pub fn table_relation_fetch_toast_slice(
        toast: Relation,
        value: Oid,
        size: i32,
        offset: i32,
        length: i32,
        slice: *mut varlena,
    );
    #[link_name = "sift_shim_tuple_xmin"]
    pub fn HeapTupleHeaderGetXmin(tuple: *mut super::HeapTupleHeaderData) -> super::TransactionId;
    #[link_name = "sift_shim_tuple_update_xid"]
    pub fn HeapTupleHeaderGetUpdateXid(tuple: *mut super::HeapTupleHeaderData) -> super::TransactionId;
    #[link_name = "sift_shim_xmax_is_locked_only"]
    pub fn HEAP_XMAX_IS_LOCKED_ONLY(infomask: u16) -> bool;
    #[link_name = "sift_shim_index_build_scan"]
    pub fn table_index_build_scan(
        table: Relation,
        index: Relation,
        info: *mut super::IndexInfo,
        progress: bool,
        callback: super::IndexBuildCallback,
        state: *mut ::core::ffi::c_void,
        scan: TableScanDesc,
    ) -> f64;
    #[link_name = "sift_shim_relation_estimate_size"]
    pub fn table_relation_estimate_size(
        rel: Relation,
        pages: *mut super::BlockNumber,
        tuples: *mut f64,
        visible: *mut f64,
    );
    #[link_name = "sift_shim_tuple_raw_xmin"]
    pub fn HeapTupleHeaderGetRawXmin(tuple: *mut super::HeapTupleHeaderData) -> super::TransactionId;
    #[link_name = "sift_shim_tuple_xmin_frozen"]
    pub fn HeapTupleHeaderXminFrozen(tuple: *mut super::HeapTupleHeaderData) -> bool;
    #[link_name = "sift_shim_tuple_is_heap_only"]
    pub fn HeapTupleIsHeapOnly(tuple: super::HeapTuple) -> bool;
    #[link_name = "sift_shim_beginscan_tidrange"]
    pub fn table_beginscan_tidrange(
        rel: Relation,
        snapshot: Snapshot,
        low: ItemPointer,
        high: ItemPointer,
    ) -> TableScanDesc;
    #[link_name = "sift_shim_rescan_tidrange"]
    pub fn table_rescan_tidrange(scan: TableScanDesc, low: ItemPointer, high: ItemPointer);
    #[link_name = "sift_shim_getnextslot_tidrange"]
    pub fn table_scan_getnextslot_tidrange(
        scan: TableScanDesc,
        direction: super::ScanDirection,
        slot: *mut TupleTableSlot,
    ) -> bool;
    #[link_name = "sift_shim_file_read"]
    pub fn FileRead(
        file: super::File,
        buffer: *mut ::core::ffi::c_void,
        amount: usize,
        offset: i64,
        wait: u32,
    ) -> isize;
    #[link_name = "sift_shim_file_write"]
    pub fn FileWrite(
        file: super::File,
        buffer: *const ::core::ffi::c_void,
        amount: usize,
        offset: i64,
        wait: u32,
    ) -> isize;
    #[link_name = "sift_shim_parallel_workers"]
    pub fn RelationGetParallelWorkers(rel: Relation, fallback: ::core::ffi::c_int) -> ::core::ffi::c_int;
    #[link_name = "sift_shim_per_tuple_context"]
    pub fn GetPerTupleExprContext(estate: *mut super::EState) -> *mut super::ExprContext;
    #[link_name = "sift_shim_count_index_tuples"]
    pub fn pgstat_count_index_tuples(index: Relation, delta: i64);
    #[link_name = "sift_shim_project"]
    pub fn ExecProject(proj: *mut super::ProjectionInfo) -> *mut TupleTableSlot;
    #[link_name = "sift_shim_eval_expr_direct"]
    pub fn ExecEvalExpr(state: *mut ExprState, context: *mut ExprContext, is_null: *mut bool) -> Datum;
    #[link_name = "sift_shim_slot_getsysattr"]
    pub fn slot_getsysattr(slot: *mut TupleTableSlot, attnum: c_int, is_null: *mut bool) -> Datum;
    #[link_name = "sift_shim_apply_sort_comparator"]
    pub fn ApplySortComparator(a: Datum, a_null: bool, b: Datum, b_null: bool, ssup: super::SortSupport) -> c_int;
    #[link_name = "sift_shim_fetch_row_version"]
    pub fn table_tuple_fetch_row_version(
        rel: Relation,
        tid: ItemPointer,
        snap: Snapshot,
        slot: *mut TupleTableSlot,
    ) -> bool;
    #[link_name = "sift_shim_epq_has_sub"]
    pub fn epq_has_sub(epq: *mut super::EPQState, rti: super::Index) -> bool;
    #[link_name = "sift_shim_epq_take_done"]
    pub fn epq_take_done(epq: *mut super::EPQState, rti: super::Index, test_out: *mut *mut TupleTableSlot) -> bool;
    #[link_name = "sift_shim_exec_param_slot"]
    pub fn exec_param_slot(es: *mut super::EState, grp: c_int) -> *mut Datum;
    #[link_name = "sift_shim_reset_per_tuple_ecxt"]
    pub fn ResetPerTupleExprContext(es: *mut super::EState);
    #[link_name = "sift_shim_reset_ecxt"]
    pub fn ResetExprContext(ec: *mut ExprContext);
    #[link_name = "sift_shim_fill_ts_lexeme"]
    pub fn fill_ts_lexeme(buf: *mut core::ffi::c_void, lexeme: *mut core::ffi::c_char, filter: bool);
    #[link_name = "sift_shim_ts_lexeme_size"]
    pub fn ts_lexeme_size() -> super::Size;
    pub fn EvalPlanQualFetchRowMark(epq: *mut super::EPQState, rti: super::Index, slot: *mut TupleTableSlot) -> bool;
    pub fn ExecInitExprList(nodes: *mut super::List, parent: *mut super::PlanState) -> *mut super::List;
    pub fn MultiExecProcNode(node: *mut super::PlanState) -> *mut super::Node;
    pub fn tbm_free(tbm: *mut super::TIDBitmap);
    pub fn cost_seqscan(
        path: *mut super::Path,
        root: *mut super::PlannerInfo,
        baserel: *mut super::RelOptInfo,
        param_info: *mut super::ParamPathInfo,
    );
    pub fn defGetString(def: *mut super::DefElem) -> *mut core::ffi::c_char;
    pub fn ExecFetchSlotHeapTupleDatum(slot: *mut TupleTableSlot) -> Datum;
}

pub const CUSTOMPATH_SUPPORT_PROJECTION: u32 = 0x0004;

/// The delay point of a vacuum, which is told about ANALYZE only since 18.
///
/// # Safety
/// Must be called in a backend. Can raise an error.
#[inline(always)]
pub unsafe fn vacuum_delay() {
    // SAFETY: the caller is in a backend.
    unsafe {
        #[cfg(feature = "pg17")]
        super::vacuum_delay_point();
        #[cfg(not(feature = "pg17"))]
        super::vacuum_delay_point(false);
    }
}

/// # Safety
/// Both relations must be open and `snapshot` live for the scan. Can raise an error.
#[inline]
pub unsafe fn index_beginscan_compat(
    heap: Relation,
    index: Relation,
    snapshot: Snapshot,
    nkeys: c_int,
) -> super::IndexScanDesc {
    // SAFETY: the caller upholds the index AM contract.
    unsafe {
        #[cfg(feature = "pg19")]
        return super::index_beginscan(heap, index, snapshot, null_mut(), nkeys, 0, 0);
        #[cfg(all(not(feature = "pg17"), not(feature = "pg19")))]
        return super::index_beginscan(heap, index, snapshot, null_mut(), nkeys, 0);
        #[cfg(feature = "pg17")]
        return super::index_beginscan(heap, index, snapshot, nkeys, 0);
    }
}

/// # Safety
/// `pscan` and `relation` must be valid.
#[inline]
pub unsafe fn set_phs_rel(pscan: super::ParallelTableScanDesc, relation: Relation) {
    // SAFETY: the caller passes a live parallel scan descriptor and open relation.
    unsafe {
        #[cfg(feature = "pg17")]
        {
            (*pscan).phs_relid = (*relation).rd_id;
        }
        #[cfg(not(feature = "pg17"))]
        {
            (*pscan).phs_locator = (*relation).rd_locator;
        }
    }
}

/// # Safety
/// `scan` must be an open table scan. Can raise an error.
#[inline]
pub unsafe fn end_bitmap_scan(scan: TableScanDesc) {
    #[cfg(not(feature = "pg17"))]
    // SAFETY: on PG 18+, `st.rs_tbmiterator` is active when `SO_TYPE_BITMAPSCAN` is set.
    unsafe {
        const SO_TYPE_BITMAPSCAN: u32 = 1 << 1;
        if ((*scan).rs_flags & SO_TYPE_BITMAPSCAN) != 0 {
            let iter = &raw mut (*scan).st.rs_tbmiterator;
            if !(*iter).i.private_iterator.is_null() {
                tbm_end_iterate(iter);
            }
        }
    }
    #[cfg(feature = "pg17")]
    let _ = scan;
}

/// Layout prefix of PostgreSQL `TsmRoutine` up to `NextSampleTuple` (identical across PG 17/18/19).
#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub struct TsmRoutinePrefix {
    pub type_: super::NodeTag,
    pub parameter_types: *mut super::List,
    pub repeatable_across_queries: bool,
    pub repeatable_across_scans: bool,
    pub sample_scan_get_sample_size: *const core::ffi::c_void,
    pub init_sample_scan: *const core::ffi::c_void,
    pub begin_sample_scan: *const core::ffi::c_void,
    pub next_sample_block:
        Option<unsafe extern "C-unwind" fn(*mut super::SampleScanState, super::BlockNumber) -> super::BlockNumber>,
    pub next_sample_tuple: Option<
        unsafe extern "C-unwind" fn(
            *mut super::SampleScanState,
            super::BlockNumber,
            super::OffsetNumber,
        ) -> super::OffsetNumber,
    >,
}

/// `Anum_pg_class_reloptions` (32 on PG 17, 33 on PG 18/19).
pub const ANUM_PG_CLASS_RELOPTIONS: super::AttrNumber = if cfg!(feature = "pg17") { 32 } else { 33 };

/// Default `VacuumParams` for relation vacuum with configurable truncation across PG 17/18/19.
#[inline]
pub fn default_vacuum_params(truncate: bool) -> super::VacuumParams {
    super::VacuumParams {
        options: 0,
        freeze_min_age: -1,
        freeze_table_age: -1,
        multixact_freeze_min_age: -1,
        multixact_freeze_table_age: -1,
        is_wraparound: false,
        #[cfg(not(feature = "pg19"))]
        log_min_duration: -1,
        #[cfg(feature = "pg19")]
        log_vacuum_min_duration: -1,
        #[cfg(feature = "pg19")]
        log_analyze_min_duration: -1,
        index_cleanup: super::VacOptValue::VACOPTVALUE_ENABLED,
        truncate: if truncate {
            super::VacOptValue::VACOPTVALUE_ENABLED
        } else {
            super::VacOptValue::VACOPTVALUE_DISABLED
        },
        toast_parent: 0,
        #[cfg(not(feature = "pg17"))]
        max_eager_freeze_failure_rate: 0.0,
        nworkers: 0,
    }
}

// SAFETY: PostgreSQL server functions whose ABI is stable across PG 17/18/19.
unsafe extern "C-unwind" {
    pub fn tuplesort_begin_cluster(
        tup_desc: super::TupleDesc,
        index_rel: Relation,
        work_mem: c_int,
        coordinate: *mut super::SortCoordinateData,
        sortopt: c_int,
    ) -> *mut super::Tuplesortstate;
    pub fn tuplesort_putheaptuple(state: *mut super::Tuplesortstate, tup: super::HeapTuple);
    pub fn tuplesort_getheaptuple(state: *mut super::Tuplesortstate, forward: bool) -> super::HeapTuple;
    pub fn ExecForceStoreHeapTuple(tuple: super::HeapTuple, slot: *mut TupleTableSlot, should_free: bool);
    pub fn untransformRelOptions(options: Datum) -> *mut super::List;
    #[cfg(not(feature = "pg17"))]
    pub fn tbm_end_iterate(iterator: *mut super::TBMIterator);
}
