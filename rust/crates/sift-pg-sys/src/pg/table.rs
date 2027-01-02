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

pub use super::apply_sort_comparator as ApplySortComparator;

#[inline(always)]
pub(crate) unsafe fn pgstat_should_count_relation(rel: Relation) -> bool {
    // SAFETY: caller passes an open relation.
    unsafe {
        if !(*rel).pgstat_info.is_null() {
            true
        } else if (*rel).pgstat_enabled {
            super::pgstat_assoc_relation(rel);
            true
        } else {
            false
        }
    }
}

/// # Safety
/// `index` must be open. Can raise an error.
#[inline(always)]
pub unsafe fn pgstat_count_index_tuples(index: Relation, delta: i64) {
    // SAFETY: caller passes an open relation.
    unsafe {
        if pgstat_should_count_relation(index) {
            (*(*index).pgstat_info).counts.tuples_returned += delta;
        }
    }
}

/// # Safety
/// `table` must be open. Can raise an error.
#[inline(always)]
pub unsafe fn table_index_fetch_begin(table: Relation) -> *mut IndexFetchTableData {
    // SAFETY: caller passes an open relation whose table AM provides `index_fetch_begin`.
    unsafe {
        #[cfg(feature = "pg19")]
        {
            call!(table, index_fetch_begin(table, 0))
        }
        #[cfg(not(feature = "pg19"))]
        {
            call!(table, index_fetch_begin(table))
        }
    }
}

/// # Safety
/// `fetch` must be an open index fetch descriptor. Can raise an error.
#[inline(always)]
pub unsafe fn table_index_fetch_end(fetch: *mut IndexFetchTableData) {
    // SAFETY: caller passes an open index fetch descriptor.
    unsafe { call!((*fetch).rel, index_fetch_end(fetch)) }
}

/// # Safety
/// `fetch` must be open, `tid`, `again` and `all_dead` valid, `snapshot` live, and `slot` matching. Can raise an error.
#[inline(always)]
pub unsafe fn table_index_fetch_tuple(
    fetch: *mut IndexFetchTableData,
    tid: ItemPointer,
    snapshot: Snapshot,
    slot: *mut TupleTableSlot,
    again: *mut bool,
    all_dead: *mut bool,
) -> bool {
    // SAFETY: caller passes an open fetch descriptor, live snapshot, and matching slot/pointers.
    unsafe {
        refuse_logical_decoding();
        call!((*fetch).rel, index_fetch_tuple(fetch, tid, snapshot, slot, again, all_dead))
    }
}

/// # Safety
/// `rel` must be open, `tid` valid, `snap` live, and `slot` matching. Can raise an error.
#[inline(always)]
pub unsafe fn table_tuple_fetch_row_version(
    rel: Relation,
    tid: ItemPointer,
    snap: Snapshot,
    slot: *mut TupleTableSlot,
) -> bool {
    // SAFETY: caller passes an open relation, live snapshot, and matching slot.
    unsafe {
        refuse_logical_decoding();
        call!(rel, tuple_fetch_row_version(rel, tid, snap, slot))
    }
}

const TIDRANGE_SCAN_FLAGS: ScanOptions =
    ScanOptions(ScanOptions::SO_TYPE_TIDRANGESCAN.0 | ScanOptions::SO_ALLOW_PAGEMODE.0);

/// # Safety
/// `rel` must be open, `snapshot` live, and `low`/`high` valid item pointers. Can raise an error.
#[inline]
pub unsafe fn table_beginscan_tidrange(
    rel: Relation,
    snapshot: Snapshot,
    low: ItemPointer,
    high: ItemPointer,
) -> TableScanDesc {
    // SAFETY: caller passes an open relation, live snapshot, and valid bounds.
    unsafe {
        let scan = call!(rel, scan_begin(rel, snapshot, 0, null_mut(), null_mut(), TIDRANGE_SCAN_FLAGS.0));
        call!((*scan.cast::<TableScanDescData>()).rs_rd, scan_set_tidrange(scan, low, high));
        scan
    }
}

/// # Safety
/// `scan` must be an open TID-range scan and `low`/`high` valid item pointers. Can raise an error.
#[inline]
pub unsafe fn table_rescan_tidrange(scan: TableScanDesc, low: ItemPointer, high: ItemPointer) {
    // SAFETY: caller passes an open TID-range scan and valid bounds.
    unsafe {
        let rel = (*scan.cast::<TableScanDescData>()).rs_rd;
        call!(rel, scan_rescan(scan, null_mut(), false, false, false, false));
        call!(rel, scan_set_tidrange(scan, low, high));
    }
}

/// # Safety
/// `scan` must be an open TID-range scan and `slot` a matching slot. Can raise an error.
#[inline(always)]
pub unsafe fn table_scan_getnextslot_tidrange(
    scan: TableScanDesc,
    direction: ScanDirection,
    slot: *mut TupleTableSlot,
) -> bool {
    // SAFETY: caller passes an open TID-range scan and matching slot.
    unsafe { call!((*scan.cast::<TableScanDescData>()).rs_rd, scan_getnextslot_tidrange(scan, direction, slot)) }
}

/// # Safety
/// `table` and `index` must be open, `info` live, and `scan` null or open. Can raise an error.
#[inline]
#[allow(clippy::too_many_arguments)]
pub unsafe fn table_index_build_scan_ex(
    table: Relation,
    index: Relation,
    info: *mut super::IndexInfo,
    allow_sync: bool,
    progress: bool,
    callback: super::IndexBuildCallback,
    state: *mut ::core::ffi::c_void,
    scan: TableScanDesc,
) -> f64 {
    // SAFETY: caller passes open relations and valid build state.
    unsafe {
        call!(
            table,
            index_build_range_scan(
                table,
                index,
                info,
                allow_sync,
                false,
                progress,
                0,
                super::InvalidBlockNumber,
                callback,
                state,
                scan
            )
        )
    }
}

/// # Safety
/// As [`table_index_build_scan_ex`] with `allow_sync = true`.
#[inline]
pub unsafe fn table_index_build_scan(
    table: Relation,
    index: Relation,
    info: *mut super::IndexInfo,
    progress: bool,
    callback: super::IndexBuildCallback,
    state: *mut ::core::ffi::c_void,
    scan: TableScanDesc,
) -> f64 {
    // SAFETY: caller passes open relations and valid build state.
    unsafe { table_index_build_scan_ex(table, index, info, true, progress, callback, state, scan) }
}

/// # Safety
/// `rel` must be open and output pointers writable. Can raise an error.
#[inline(always)]
pub unsafe fn table_relation_estimate_size(
    rel: Relation,
    pages: *mut super::BlockNumber,
    tuples: *mut f64,
    visible: *mut f64,
) {
    // SAFETY: caller passes an open relation and writable output pointers.
    unsafe { call!(rel, relation_estimate_size(rel, null_mut(), pages, tuples, visible)) }
}

/// # Safety
/// `toast` must be open, `length` bytes from `offset` must be inside the `size` bytes of `value`, and `slice` must
/// have room for a header and for them. Can raise an error.
#[inline]
pub unsafe fn table_relation_fetch_toast_slice(
    toast: Relation,
    value: Oid,
    size: i32,
    offset: i32,
    length: i32,
    slice: *mut varlena,
) {
    // SAFETY: caller passes an open toast relation and valid slice buffer.
    unsafe {
        if size < 0 || offset < 0 || length < 0 {
            super::raise(|| {
                _ = super::errmsg_internal(
                    c"invalid toast slice: offset %d, length %d, value size %d".as_ptr(),
                    offset,
                    length,
                    size,
                )
            });
        }
        if length > size - offset {
            super::raise(|| _ = super::errmsg_internal(c"slice length is too big".as_ptr()));
        }
        call!(toast, relation_fetch_toast_slice(toast, value, size, offset, length, slice))
    }
}

/// # Safety
/// `slot` must be live. Can raise an error.
#[inline(always)]
pub unsafe fn ExecClearTuple(slot: *mut TupleTableSlot) -> *mut TupleTableSlot {
    // SAFETY: caller passes a live slot whose ops table provides `clear`.
    unsafe {
        (*(*slot).tts_ops).clear.unwrap_unchecked()(slot);
        slot
    }
}

/// # Safety
/// `to` and `from` must be distinct live slots with matching descriptors, and `from` non-empty. Can raise an error.
#[inline(always)]
pub unsafe fn ExecCopySlot(to: *mut TupleTableSlot, from: *mut TupleTableSlot) -> *mut TupleTableSlot {
    // SAFETY: caller passes live slots with matching descriptors.
    unsafe {
        (*(*to).tts_ops).copyslot.unwrap_unchecked()(to, from);
        to
    }
}

/// # Safety
/// `slot` must be live. Can raise an error.
#[inline(always)]
pub unsafe fn ExecCopySlotMinimalTuple(slot: *mut TupleTableSlot) -> MinimalTuple {
    // SAFETY: caller passes a live slot whose ops table provides `copy_minimal_tuple`.
    unsafe {
        #[cfg(feature = "pg17")]
        {
            (*(*slot).tts_ops).copy_minimal_tuple.unwrap_unchecked()(slot)
        }
        #[cfg(not(feature = "pg17"))]
        {
            (*(*slot).tts_ops).copy_minimal_tuple.unwrap_unchecked()(slot, 0)
        }
    }
}

/// # Safety
/// `state` and `context` must be live and `is_null` writable. Can raise an error.
#[inline(always)]
pub unsafe fn ExecEvalExpr(state: *mut ExprState, context: *mut ExprContext, is_null: *mut bool) -> Datum {
    // SAFETY: caller passes live state, context, and writable null flag.
    unsafe { (*state).evalfunc.unwrap_unchecked()(state, context, is_null) }
}

/// # Safety
/// `state` and `context` must be live and `is_null` writable. Can raise an error.
#[inline(always)]
pub unsafe fn ExecEvalExprSwitchContext(state: *mut ExprState, context: *mut ExprContext, is_null: *mut bool) -> Datum {
    // SAFETY: matches PG's ExecEvalExprSwitchContext; PG error handling resets CurrentMemoryContext on longjmp.
    unsafe {
        let old = super::CurrentMemoryContext;
        super::CurrentMemoryContext = (*context).ecxt_per_tuple_memory;
        let ret = ExecEvalExpr(state, context, is_null);
        super::CurrentMemoryContext = old;
        ret
    }
}

/// # Safety
/// `qual` must be null or a live qual `ExprState` and `context` live. Can raise an error.
#[inline(always)]
pub unsafe fn ExecQual(qual: *mut ExprState, context: *mut ExprContext) -> bool {
    if qual.is_null() {
        return true;
    }
    let mut is_null = false;
    // SAFETY: caller passes a live qual ExprState and ExprContext.
    unsafe { ExecEvalExprSwitchContext(qual, context, &raw mut is_null) != 0 }
}

/// # Safety
/// `proj` must be a live `ProjectionInfo`. Can raise an error.
#[inline(always)]
pub unsafe fn ExecProject(proj: *mut super::ProjectionInfo) -> *mut TupleTableSlot {
    // SAFETY: matches PG's ExecProject inline helper.
    unsafe {
        let econtext = (*proj).pi_exprContext;
        let state = &raw mut (*proj).pi_state;
        let slot = (*state).resultslot;
        ExecClearTuple(slot);
        let mut is_null = false;
        let _ = ExecEvalExprSwitchContext(state, econtext, &raw mut is_null);
        (*slot).tts_flags &= !(super::TTS_FLAG_EMPTY as u16);
        (*slot).tts_nvalid = (*(*slot).tts_tupleDescriptor).natts as i16;
        slot
    }
}

/// # Safety
/// `slot` must be live, `attnum < 0`, and `is_null` writable. Can raise an error.
#[inline(always)]
pub unsafe fn slot_getsysattr(slot: *mut TupleTableSlot, attnum: c_int, is_null: *mut bool) -> Datum {
    // SAFETY: TableOidAttributeNumber = -6, SelfItemPointerAttributeNumber = -1 (sysattr.h).
    unsafe {
        if attnum == -6 {
            *is_null = false;
            return (*slot).tts_tableOid as Datum;
        }
        if attnum == -1 {
            *is_null = false;
            return (&raw mut (*slot).tts_tid).addr();
        }
        (*(*slot).tts_ops).getsysattr.unwrap_unchecked()(slot, attnum, is_null)
    }
}

/// # Safety
/// Must be called in a backend. Can raise an error if an interrupt is pending.
#[inline(always)]
pub unsafe fn CHECK_FOR_INTERRUPTS() {
    // SAFETY: backend owns InterruptPending; ProcessInterrupts handles cancellation/termination.
    unsafe {
        if super::InterruptPending != 0 {
            super::ProcessInterrupts();
        }
    }
}

/// # Safety
/// `tuple` must point to a live `HeapTupleHeaderData`.
#[inline(always)]
pub unsafe fn HeapTupleHeaderGetRawXmin(tuple: *mut super::HeapTupleHeaderData) -> super::TransactionId {
    // SAFETY: caller passes a live heap tuple header.
    unsafe { (*tuple).t_choice.t_heap.t_xmin }
}

/// # Safety
/// `tuple` must point to a live `HeapTupleHeaderData`.
#[inline(always)]
pub unsafe fn HeapTupleHeaderXminFrozen(tuple: *mut super::HeapTupleHeaderData) -> bool {
    const XMIN_FROZEN: u16 = 0x0100 | 0x0200;
    // SAFETY: caller passes a live heap tuple header.
    unsafe { ((*tuple).t_infomask & XMIN_FROZEN) == XMIN_FROZEN }
}

/// # Safety
/// `tuple` must point to a live `HeapTupleHeaderData`.
#[inline(always)]
pub unsafe fn HeapTupleHeaderGetXmin(tuple: *mut super::HeapTupleHeaderData) -> super::TransactionId {
    // SAFETY: caller passes a live heap tuple header.
    unsafe {
        if HeapTupleHeaderXminFrozen(tuple) { super::FrozenTransactionId } else { HeapTupleHeaderGetRawXmin(tuple) }
    }
}

const HEAP_XMAX_KEYSHR_LOCK: u16 = 0x0010;
const HEAP_XMAX_EXCL_LOCK: u16 = 0x0040;
const HEAP_XMAX_LOCK_ONLY: u16 = 0x0080;
const HEAP_XMAX_IS_MULTI: u16 = 0x1000;
const HEAP_XMAX_LOCK_MASK: u16 = HEAP_XMAX_KEYSHR_LOCK | HEAP_XMAX_EXCL_LOCK;

/// # Safety
/// `tuple` must point to a live `HeapTupleHeaderData`. Can raise an error when resolving multixacts.
#[inline(always)]
pub unsafe fn HeapTupleHeaderGetUpdateXid(tuple: *mut super::HeapTupleHeaderData) -> super::TransactionId {
    // SAFETY: caller passes a live heap tuple header.
    unsafe {
        let infomask = (*tuple).t_infomask;
        if (infomask & super::HEAP_XMAX_INVALID as u16) == 0
            && (infomask & HEAP_XMAX_IS_MULTI) != 0
            && (infomask & HEAP_XMAX_LOCK_ONLY) == 0
        {
            HeapTupleGetUpdateXid(tuple)
        } else {
            (*tuple).t_choice.t_heap.t_xmax
        }
    }
}

/// # Safety
/// `infomask` is a heap tuple header `t_infomask` value.
#[inline(always)]
pub const unsafe fn HEAP_XMAX_IS_LOCKED_ONLY(infomask: u16) -> bool {
    (infomask & HEAP_XMAX_LOCK_ONLY) != 0
        || (infomask & (HEAP_XMAX_IS_MULTI | HEAP_XMAX_LOCK_MASK)) == HEAP_XMAX_EXCL_LOCK
}

/// # Safety
/// `tuple` must point to a live `HeapTupleData` with a valid `t_data`.
#[inline(always)]
pub unsafe fn HeapTupleIsHeapOnly(tuple: super::HeapTuple) -> bool {
    // SAFETY: caller passes a live heap tuple with initialized t_data.
    unsafe { ((*(*tuple).t_data).t_infomask2 & super::HEAP_ONLY_TUPLE) != 0 }
}

/// # Safety
/// `es` must be a live `EState` and `grp` a 1-based parameter slot index.
#[inline(always)]
pub unsafe fn exec_param_slot(es: *mut super::EState, grp: c_int) -> *mut Datum {
    // SAFETY: caller passes a valid 1-based index into es_param_exec_vals.
    unsafe { &raw mut (*(*es).es_param_exec_vals.add((grp - 1) as usize)).value }
}

/// # Safety
/// `estate` must be a live `EState`. Can raise an error when allocating the context.
#[inline(always)]
pub unsafe fn GetPerTupleExprContext(estate: *mut super::EState) -> *mut super::ExprContext {
    // SAFETY: caller passes a live EState.
    unsafe {
        let ec = (*estate).es_per_tuple_exprcontext;
        if !ec.is_null() { ec } else { super::MakePerTupleExprContext(estate) }
    }
}

/// # Safety
/// `ec` must be a live `ExprContext`. Can raise an error.
#[inline(always)]
pub unsafe fn ResetExprContext(ec: *mut ExprContext) {
    // SAFETY: caller passes a live ExprContext.
    unsafe { super::MemoryContextReset((*ec).ecxt_per_tuple_memory) }
}

/// # Safety
/// `es` must be a live `EState`. Can raise an error.
#[inline(always)]
pub unsafe fn ResetPerTupleExprContext(es: *mut super::EState) {
    // SAFETY: caller passes a live EState.
    unsafe {
        let ec = (*es).es_per_tuple_exprcontext;
        if !ec.is_null() {
            ResetExprContext(ec);
        }
    }
}

/// # Safety
/// `vd` must point to a live `VariableStatData`. Can raise an error.
#[inline(always)]
pub unsafe fn ReleaseVariableStats(vd: *mut super::VariableStatData) {
    // SAFETY: caller passes a live VariableStatData.
    unsafe {
        let tup = (*vd).statsTuple;
        if !tup.is_null()
            && let Some(free) = (*vd).freefunc
        {
            free(tup);
        }
    }
}

/// # Safety
/// Reads PostgreSQL backend global `XactIsoLevel`.
#[inline(always)]
pub unsafe fn IsolationIsSerializable() -> bool {
    // SAFETY: backend owns XactIsoLevel.
    unsafe { super::XactIsoLevel == super::XACT_SERIALIZABLE }
}

/// # Safety
/// Reads PostgreSQL backend global `ParallelWorkerNumber`.
#[inline(always)]
pub unsafe fn IsParallelWorker() -> bool {
    // SAFETY: backend owns ParallelWorkerNumber.
    unsafe { super::ParallelWorkerNumber >= 0 }
}

/// # Safety
/// Pure computation over a `FullTransactionId` and `TransactionId`.
#[inline(always)]
pub const unsafe fn full_xid_allowable(next_fxid: super::FullTransactionId, xid: super::TransactionId) -> u64 {
    if xid < super::FirstNormalTransactionId {
        xid as u64
    } else {
        super::full_xid_from_allowable_at(next_fxid.value, xid)
    }
}

/// # Safety
/// `tag` must point to writable `LOCKTAG` storage.
#[inline(always)]
pub unsafe fn set_locktag_relation(tag: *mut super::LOCKTAG, dbid: Oid, relid: Oid) {
    // SAFETY: caller passes writable LOCKTAG storage.
    unsafe {
        *tag = super::LOCKTAG {
            locktag_field1: dbid,
            locktag_field2: relid,
            locktag_field3: 0,
            locktag_field4: 0,
            locktag_type: super::LOCKTAG_RELATION as u8,
            locktag_lockmethodid: super::DEFAULT_LOCKMETHOD as u8,
        };
    }
}

/// # Safety
/// `proc_number` must identify a valid `PGPROC` slot.
#[inline(always)]
pub unsafe fn proc_xid(proc_number: c_int) -> super::TransactionId {
    // SAFETY: caller passes a valid proc number in ProcGlobal->allProcs.
    unsafe { (*ProcNumberGetProc(proc_number)).xid }
}

// SAFETY: every pointer must address a live object of its type. All of them can raise an error.
unsafe extern "C-unwind" {
    fn HeapTupleGetUpdateXid(tuple: *const super::HeapTupleHeaderData) -> super::TransactionId;
    fn ProcNumberGetProc(proc_number: c_int) -> *mut super::PGPROC;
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
    #[link_name = "sift_shim_epq_has_sub"]
    pub fn epq_has_sub(epq: *mut super::EPQState, rti: super::Index) -> bool;
    #[link_name = "sift_shim_epq_take_done"]
    pub fn epq_take_done(epq: *mut super::EPQState, rti: super::Index, test_out: *mut *mut TupleTableSlot) -> bool;
    #[link_name = "sift_shim_fill_ts_lexeme"]
    pub fn fill_ts_lexeme(buf: *mut core::ffi::c_void, lexeme: *mut core::ffi::c_char, filter: bool);
    #[link_name = "sift_shim_ts_lexeme_size"]
    pub fn ts_lexeme_size() -> super::Size;
    #[link_name = "sift_shim_spin_init"]
    pub fn SpinLockInit(lock: *mut super::slock_t);
    #[link_name = "sift_shim_spin_acquire"]
    pub fn SpinLockAcquire(lock: *mut super::slock_t);
    #[link_name = "sift_shim_spin_release"]
    pub fn SpinLockRelease(lock: *mut super::slock_t);
    #[cfg(not(feature = "pg17"))]
    #[link_name = "ProcessParallelMessages"]
    pub fn read_parallel_messages();
    #[cfg(feature = "pg17")]
    #[link_name = "HandleParallelMessages"]
    pub fn read_parallel_messages();
    #[link_name = "sift_shim_ts_config_lenmap"]
    pub fn ts_config_lenmap(c: *const ::core::ffi::c_void) -> c_int;
    #[link_name = "sift_shim_ts_config_dict_len"]
    pub fn ts_config_dict_len(c: *const ::core::ffi::c_void, token: c_int) -> c_int;
    #[link_name = "sift_shim_ts_config_dict_id"]
    pub fn ts_config_dict_id(c: *const ::core::ffi::c_void, token: c_int, dict: c_int) -> Oid;
    #[link_name = "sift_shim_ts_dict_lexize"]
    pub fn ts_dict_lexize(
        d: *mut ::core::ffi::c_void,
        flinfo: *mut *mut super::FmgrInfo,
        dict_data: *mut *mut ::core::ffi::c_void,
    );
    pub fn FunctionCall4Coll(
        flinfo: *mut super::FmgrInfo,
        collation: Oid,
        arg1: Datum,
        arg2: Datum,
        arg3: Datum,
        arg4: Datum,
    ) -> Datum;
    #[link_name = "sift_shim_ts_lexeme_at"]
    pub fn ts_lexeme_at(
        lex: *const ::core::ffi::c_void,
        idx: c_int,
        str_out: *mut *mut ::core::ffi::c_char,
        flags_out: *mut u16,
    ) -> c_int;
    #[link_name = "sift_shim_support_kind"]
    pub fn support_kind(req: *const super::Node) -> c_int;
    #[link_name = "sift_shim_support_simplify"]
    pub fn support_simplify(
        req: *const super::Node,
        root: *mut *mut super::PlannerInfo,
        fcall: *mut *mut super::FuncExpr,
    );
    #[link_name = "sift_shim_support_index_cond"]
    pub fn support_index_cond(
        req: *mut super::Node,
        funcid: *mut Oid,
        node: *mut *mut super::Node,
        indexarg: *mut c_int,
        index: *mut *mut super::IndexOptInfo,
        collation: *mut Oid,
        clear_lossy: bool,
    );
    #[link_name = "sift_shim_support_selectivity"]
    pub fn support_selectivity(
        req: *mut super::Node,
        root: *mut *mut super::PlannerInfo,
        funcid: *mut Oid,
        args: *mut *mut super::List,
        is_join: *mut bool,
        var_relid: *mut c_int,
    );
    #[link_name = "sift_shim_support_set_selectivity"]
    pub fn support_set_selectivity(req: *mut super::Node, sel: f64);
    #[link_name = "sift_shim_ts_cache_ids"]
    pub fn ts_cache_ids(out: *mut c_int);
    pub fn ConditionVariableSignal(cv: *mut super::ConditionVariable);
    pub fn VirtualXactLock(vxid: VirtualTransactionId, wait: bool) -> bool;
    pub fn lookup_ts_config_cache(cfg_id: Oid) -> *mut ::core::ffi::c_void;
    pub fn lookup_ts_dictionary_cache(dict_id: Oid) -> *mut ::core::ffi::c_void;
    pub fn regconfigin(fcinfo: super::FunctionCallInfo) -> Datum;
    pub fn GetCurrentTransactionIdIfAny() -> super::TransactionId;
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
    #[cfg(feature = "pg17")]
    pub fn standard_ExecutorRun(
        queryDesc: *mut super::QueryDesc,
        direction: super::ScanDirection,
        count: u64,
        execute_once: bool,
    );
    #[cfg(not(feature = "pg17"))]
    pub fn standard_ExecutorRun(queryDesc: *mut super::QueryDesc, direction: super::ScanDirection, count: u64);
    pub fn standard_ProcessUtility(
        pstmt: *mut super::PlannedStmt,
        queryString: *const core::ffi::c_char,
        readOnlyTree: bool,
        context: super::ProcessUtilityContext,
        params: super::ParamListInfo,
        queryEnv: *mut super::QueryEnvironment,
        dest: *mut super::DestReceiver,
        qc: *mut super::QueryCompletion,
    );
}

/// Fills a `LOCKTAG` for `LOCKTAG_OBJECT` (`DEFAULT_LOCKMETHOD = 1`, `LOCKTAG_OBJECT = 8`).
#[inline(always)]
pub const fn set_locktag_object(dbid: Oid, classid: Oid, objid: u32, objsubid: u16) -> super::LOCKTAG {
    super::LOCKTAG {
        locktag_field1: dbid,
        locktag_field2: classid,
        locktag_field3: objid,
        locktag_field4: objsubid,
        locktag_type: 8,
        locktag_lockmethodid: 1,
    }
}

use core::cell::UnsafeCell;

struct HookSlot<T>(UnsafeCell<T>);
// SAFETY: PostgreSQL backend hooks are installed once during `_PG_init` on the single backend thread.
unsafe impl<T> Sync for HookSlot<T> {}

type ExecRunBody = fn(&super::QueryDesc, &mut dyn FnMut());
type PlannerBody = fn(
    core::ptr::NonNull<super::Query>,
    &mut dyn FnMut() -> Option<core::ptr::NonNull<super::PlannedStmt>>,
) -> Option<core::ptr::NonNull<super::PlannedStmt>>;

static EXEC_RUN_PREV: HookSlot<super::ExecutorRun_hook_type> = HookSlot(UnsafeCell::new(None));
static EXEC_RUN_CB: HookSlot<Option<ExecRunBody>> = HookSlot(UnsafeCell::new(None));
static PLANNER_PREV: HookSlot<super::planner_hook_type> = HookSlot(UnsafeCell::new(None));
static PLANNER_CB: HookSlot<Option<PlannerBody>> = HookSlot(UnsafeCell::new(None));

#[cfg(feature = "pg17")]
unsafe extern "C-unwind" fn exec_run_tramp(
    qd: *mut super::QueryDesc,
    dir: super::ScanDirection,
    count: u64,
    execute_once: bool,
) {
    // SAFETY: installed by `install_executor_run_hook` on the backend main thread.
    unsafe {
        if let Some(cb) = *EXEC_RUN_CB.0.get() {
            let prev = *EXEC_RUN_PREV.0.get();
            let mut next = || match prev {
                Some(f) => f(qd, dir, count, execute_once),
                None => standard_ExecutorRun(qd, dir, count, execute_once),
            };
            cb(&*qd, &mut next);
        }
    }
}

#[cfg(not(feature = "pg17"))]
unsafe extern "C-unwind" fn exec_run_tramp(qd: *mut super::QueryDesc, dir: super::ScanDirection, count: u64) {
    // SAFETY: installed by `install_executor_run_hook` on the backend main thread.
    unsafe {
        if let Some(cb) = *EXEC_RUN_CB.0.get() {
            let prev = *EXEC_RUN_PREV.0.get();
            let mut next = || match prev {
                Some(f) => f(qd, dir, count),
                None => standard_ExecutorRun(qd, dir, count),
            };
            cb(&*qd, &mut next);
        }
    }
}

/// # Safety
/// Must be called during `_PG_init` on the backend main thread.
pub unsafe fn install_executor_run_hook(cb: ExecRunBody) {
    // SAFETY: backend startup owns the PG hook chain.
    unsafe {
        *EXEC_RUN_CB.0.get() = Some(cb);
        *EXEC_RUN_PREV.0.get() = super::ExecutorRun_hook;
        super::ExecutorRun_hook = Some(exec_run_tramp);
    }
}

#[cfg(not(feature = "pg19"))]
unsafe extern "C-unwind" fn planner_tramp(
    parse: *mut super::Query,
    qs: *const core::ffi::c_char,
    opts: c_int,
    params: super::ParamListInfo,
) -> *mut super::PlannedStmt {
    // SAFETY: installed by `install_planner_hook` on the backend main thread.
    unsafe {
        let prev = *PLANNER_PREV.0.get();
        let mut next = || {
            core::ptr::NonNull::new(match prev {
                Some(f) => f(parse, qs, opts, params),
                None => super::standard_planner(parse, qs, opts, params),
            })
        };
        match (*PLANNER_CB.0.get(), core::ptr::NonNull::new(parse)) {
            (Some(cb), Some(p)) => cb(p, &mut next),
            _ => next(),
        }
        .map_or(core::ptr::null_mut(), core::ptr::NonNull::as_ptr)
    }
}

#[cfg(feature = "pg19")]
unsafe extern "C-unwind" fn planner_tramp(
    parse: *mut super::Query,
    qs: *const core::ffi::c_char,
    opts: c_int,
    params: super::ParamListInfo,
    es: *mut super::ExplainState,
) -> *mut super::PlannedStmt {
    // SAFETY: installed by `install_planner_hook` on the backend main thread.
    unsafe {
        let prev = *PLANNER_PREV.0.get();
        let mut next = || {
            core::ptr::NonNull::new(match prev {
                Some(f) => f(parse, qs, opts, params, es),
                None => super::standard_planner(parse, qs, opts, params, es),
            })
        };
        match (*PLANNER_CB.0.get(), core::ptr::NonNull::new(parse)) {
            (Some(cb), Some(p)) => cb(p, &mut next),
            _ => next(),
        }
        .map_or(core::ptr::null_mut(), core::ptr::NonNull::as_ptr)
    }
}

/// # Safety
/// Must be called during `_PG_init` on the backend main thread.
pub unsafe fn install_planner_hook(cb: PlannerBody) {
    // SAFETY: backend startup owns the PG hook chain.
    unsafe {
        *PLANNER_CB.0.get() = Some(cb);
        *PLANNER_PREV.0.get() = super::planner_hook;
        super::planner_hook = Some(planner_tramp);
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct VirtualTransactionId {
    pub procNumber: c_int,
    pub localTransactionId: u32,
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
    pub fn table_block_relation_size(rel: Relation, forkNumber: super::ForkNumber) -> u64;
    pub fn GetIndexAmRoutineByAmId(amoid: Oid, noerror: bool) -> *mut super::IndexAmRoutine;
    pub fn LockRelationIdForSession(lockrelid: *mut super::LockRelId, lockmode: super::LOCKMODE);
    pub fn UnlockRelationIdForSession(lockrelid: *mut super::LockRelId, lockmode: super::LOCKMODE);
    pub fn EnsurePortalSnapshotExists();
    pub fn regclassout(fcinfo: super::FunctionCallInfo) -> Datum;
    pub fn RelationBuildPublicationDesc(relation: Relation, pubdesc: *mut super::PublicationDesc);
    pub fn s_lock(
        lock: *mut super::slock_t,
        file: *const core::ffi::c_char,
        line: c_int,
        func: *const core::ffi::c_char,
    ) -> c_int;
    pub fn ReorderBufferProcessXid(rb: *mut super::ReorderBuffer, xid: super::TransactionId, lsn: super::XLogRecPtr);
    pub fn SnapBuildCurrentState(builder: *mut super::SnapBuild) -> SnapBuildState;
    pub fn SnapBuildProcessChange(
        builder: *mut super::SnapBuild,
        xid: super::TransactionId,
        lsn: super::XLogRecPtr,
    ) -> bool;
    pub fn filter_by_origin_cb_wrapper(ctx: *mut super::LogicalDecodingContext, origin_id: super::RepOriginId) -> bool;
    pub fn ReorderBufferAllocChange(rb: *mut super::ReorderBuffer) -> *mut super::ReorderBufferChange;
    pub fn ReorderBufferAllocTupleBuf(rb: *mut super::ReorderBuffer, tuple_len: super::Size) -> super::HeapTuple;
    pub fn ReorderBufferQueueChange(
        rb: *mut super::ReorderBuffer,
        xid: super::TransactionId,
        lsn: super::XLogRecPtr,
        change: *mut super::ReorderBufferChange,
        toast_insert: bool,
    );
}

#[repr(transparent)]
#[derive(Debug, Copy, Clone, Hash, PartialEq, Eq)]
pub struct SnapBuildState(pub u32);
impl SnapBuildState {
    pub const SNAPBUILD_FULL_SNAPSHOT: SnapBuildState = SnapBuildState(1);
}

pub const RELEASE_PRIO_RELCACHE_REFS: i32 = 300;
pub const WAL_LEVEL_LOGICAL: i32 = 2;
pub const XLOG_INCLUDE_ORIGIN: i32 = 1;

impl super::ObjectType {
    pub const OBJECT_INDEX: super::ObjectType = super::ObjectType(20);
}

impl super::ProcessUtilityContext {
    pub const PROCESS_UTILITY_TOPLEVEL: super::ProcessUtilityContext = super::ProcessUtilityContext(0);
}

impl super::NodeTag {
    #[cfg(feature = "pg17")]
    pub const T_CreateStmt: super::NodeTag = super::NodeTag(157);
    #[cfg(not(feature = "pg17"))]
    pub const T_CreateStmt: super::NodeTag = super::NodeTag(160);
    #[cfg(feature = "pg17")]
    pub const T_TruncateStmt: super::NodeTag = super::NodeTag(195);
    #[cfg(not(feature = "pg17"))]
    pub const T_TruncateStmt: super::NodeTag = super::NodeTag(198);
    #[cfg(feature = "pg17")]
    pub const T_RenameStmt: super::NodeTag = super::NodeTag(212);
    #[cfg(not(feature = "pg17"))]
    pub const T_RenameStmt: super::NodeTag = super::NodeTag(215);
    #[cfg(feature = "pg17")]
    pub const T_AlterObjectSchemaStmt: super::NodeTag = super::NodeTag(214);
    #[cfg(not(feature = "pg17"))]
    pub const T_AlterObjectSchemaStmt: super::NodeTag = super::NodeTag(217);
    #[cfg(feature = "pg17")]
    pub const T_ClusterStmt: super::NodeTag = super::NodeTag(235);
    #[cfg(feature = "pg18")]
    pub const T_ClusterStmt: super::NodeTag = super::NodeTag(238);
    #[cfg(feature = "pg19")]
    pub const T_ClusterStmt: super::NodeTag = super::NodeTag(238);
    #[cfg(feature = "pg17")]
    pub const T_DiscardStmt: super::NodeTag = super::NodeTag(242);
    #[cfg(not(feature = "pg17"))]
    pub const T_DiscardStmt: super::NodeTag = super::NodeTag(245);
}
