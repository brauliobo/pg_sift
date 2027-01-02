mod ops;
pub(super) use ops::SCOPE_PG;

use core::cell::RefCell;
use core::ffi::{c_char, c_int};
use core::mem::{MaybeUninit, offset_of};
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};

use crate::f1_store_pg::ERRCODE_DATA_CORRUPTED;
use sift_abi::handles::SiftScopeSpec;
use sift_abi::pg::{INT8OID, INVALID_BLOCK_NUMBER, INVALID_OID};
use sift_abi::{HostRel, HostSnap};
use sift_host::SiftError;
use sift_pg_base::abi::consts::BUFFER_LOCK_SHARE;
use sift_pg_base::abi::shared_types::SyncCacheKind;
use sift_pg_base::cstr::cstr_lossy;
use sift_pg_base::guard::copy_opt;
use sift_pg_base::pg::mcxt::PgMcxtGuard;
use sift_pg_base::sys::pg::*;
use sift_pg_base::{counted_mut, slice_i32};
use sift_pg_col::host::scope_pg::SpecView;
use sift_pg_col::host::types::{CCacheKind, SiftConnTagsC};
use sift_pg_f2_storage::host::CSiftParLeader;

#[unsafe(no_mangle)]
pub static sift_agg_scope: AtomicBool = AtomicBool::new(true);
#[unsafe(no_mangle)]
pub static sift_scope_max_multiplicity: AtomicU64 = AtomicU64::new(3.0_f64.to_bits());
#[unsafe(no_mangle)]
pub static sift_col_scope_refresh_pct: AtomicI32 = AtomicI32::new(10);
#[unsafe(no_mangle)]
pub static sift_col_journal_empty: AtomicBool = AtomicBool::new(false);
#[unsafe(no_mangle)]
pub static sift_col_journal_validating: AtomicBool = AtomicBool::new(false);

pub(super) static BTREE_MEMO_HOOKED: AtomicBool = AtomicBool::new(false);
pub(super) static PENDING_HOOKED: AtomicBool = AtomicBool::new(false);

const JOURNAL_QUEUE_BYTES: usize = 64 * 1024;
const PGSTAT_NUM_PROGRESS_PARAM: usize = 20;
const PROGRESS_CREATEIDX_PHASE: c_int = 9;
const PROGRESS_CREATEIDX_PHASE_VALIDATE_IDXSCAN: i64 = 4;
const PROGRESS_CREATEIDX_PHASE_VALIDATE_TABLESCAN: i64 = 6;
pub(super) const RELATION_RELATION_ID: Oid = 1259;
pub(super) const DESCRIPTION_RELATION_ID: Oid = 2609;
pub(super) const ANUM_PG_DESCRIPTION_CLASSOID: AttrNumber = 2;
pub(super) const ANUM_PG_DESCRIPTION_OBJSUBID: AttrNumber = 3;
pub(super) const ANUM_PG_DESCRIPTION_DESCRIPTION: AttrNumber = 4;
pub(super) const INDEX_CREATE_SET_VALID: c_int = 1;
pub(super) const INDEX_DROP_CLEAR_VALID: c_int = 2;
pub(super) const TEMP_REL_PERSISTENCE: c_char = b't' as c_char;
const BUFFER_LOCK_UNLOCK: c_int = 0;
const SUBXACT_EVENT_COMMIT_SUB: c_int = 1;
const SUBXACT_EVENT_ABORT_SUB: c_int = 2;
pub(super) const KEEP_PARENT_KEY_VISIT_TAG: c_int = 24;

#[derive(Default, Copy, Clone)]
struct ScopeRingMemo {
    r#gen: u64,
    seen_inval: u64,
    seen_xid: u32,
    seen_sub: u32,
    seen_cid: u32,
}
thread_local! {
    static SCOPE_MEMOS: RefCell<[ScopeRingMemo; 3]> = RefCell::new([ScopeRingMemo::default(); 3]);
}
#[repr(C)]
pub(super) struct SiftScopeRelC {
    schema: *mut c_char,
    name: *mut c_char,
    a: *mut c_char,
    b: *mut c_char,
    index_name: *mut c_char,
}
#[repr(C)]
pub(super) struct SiftScopeSpecC {
    key_name: *mut c_char,
    fk: *mut c_char,
    rel: SiftScopeRelC,
    joined: *mut SiftScopeRelC,
    via: *mut SiftScopeRelC,
    cols: *mut List,
    max_multiplicity: f64,
    text: *mut c_char,
}
#[repr(C)]
pub(super) struct ScopeSpecsRaw {
    pub n: c_int,
    pub s: [*mut SiftScopeSpecC; 16],
}
#[repr(C)]
pub(super) struct GmBuf {
    pub m: *mut i64,
    pub n: u32,
    pub space: u32,
    pub cap: u32,
    pub over: bool,
    pub member: AttrNumber,
}
#[repr(C)]
struct SiftParCommonC {
    heaprelid: Oid,
    indexrelid: Oid,
    isconcurrent: bool,
    heaplock: c_int,
    indexlock: c_int,
    pace: [u8; 24],
}
#[repr(C)]
struct JournalScan {
    common: SiftParCommonC,
    blocks: BlockNumber,
    workers: c_int,
    nattrs: c_int,
    attrs: [AttrNumber; 0],
}
#[repr(C)]
struct JournalIndex {
    rel: Relation,
    info: *mut IndexInfo,
    tids: *mut Tuplesortstate,
    lanes: [AttrNumber; 2],
    next: i64,
    present: [bool; MaxHeapTuplesPerPage as usize],
}
#[repr(C)]
struct JournalFill {
    heap: Relation,
    indexes: *mut JournalIndex,
    nindexes: c_int,
    page: BlockNumber,
}
#[repr(C)]
pub(super) struct PendingJournal {
    pub index: Oid,
    pub gone: MemoryContextCallback,
}
#[repr(C)]
pub(super) struct JournalProgress {
    command: c_int,
    target: Oid,
    params: [i64; PGSTAT_NUM_PROGRESS_PARAM],
}
#[repr(C)]
pub(super) struct JournalPhase {
    pub what: *const c_char,
    pub journal: Oid,
}
#[repr(C)]
struct SiftParWorkerC {
    toc: *mut RawVoid,
    shared: *mut RawVoid,
    parts: *mut RawVoid,
    heap: *mut HostRel,
    index: *mut HostRel,
    info: *mut sift_abi::PgIndexInfo,
    snapshot: *mut HostSnap,
    heaplock: c_int,
    indexlock: c_int,
    restored: bool,
}
#[cfg(feature = "testing")]
#[repr(C)]
struct SiftPlanWork {
    joins: u64,
    specs: u64,
    legs: u64,
    btrees: u64,
    lateral_copies: u64,
    plan_passes: u64,
}

unsafe extern "C-unwind" {
    pub(super) static mut sift_new_format_journal: bool;
    #[cfg(feature = "testing")]
    static mut sift_plan_work: *mut SiftPlanWork;
    fn sift_pg_progress_save(cmd: *mut c_int, target: *mut Oid, params: *mut i64);
    pub(super) fn sift_f2s3_jrnl_visit(tag: c_int, count: u32);
    pub(super) fn sift_pg_f1_col_set_option(
        ptr: *mut RawVoid,
        name: *mut RawVoid,
        value: *mut RawVoid,
        err: *mut sift_abi::SiftErrBuf,
    ) -> sift_abi::SiftStatus;
}

#[inline]
fn tid_block(tid: &ItemPointerData) -> BlockNumber {
    (u32::from(tid.ip_blkid.bi_hi) << 16) | u32::from(tid.ip_blkid.bi_lo)
}
#[inline]
fn itemptr_encode(tid: &ItemPointerData) -> i64 {
    ((u64::from(tid_block(tid)) << 16) | u64::from(tid.ip_posid)) as i64
}
#[inline]
fn itemptr_decode(tid: &mut ItemPointerData, encoded: i64) {
    let u = encoded as u64;
    ItemPointerSet(tid, (u >> 16) as BlockNumber, (u & 0xFFFF) as OffsetNumber);
}

sift_pg_base::pg_plain_fns! {
    pub(super) reraise_err(e: SiftError) -> () => { sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || Err(e)); };
    pub(super) scope_memo_gen(ring: i32) -> u64 => {
        let (xid, inval) = (GetTopTransactionIdIfAny(), SharedInvalidMessageCounter);
        let (sub, cid) = if xid != 0 { (GetCurrentSubTransactionId(), GetCurrentCommandId(false)) } else { (0, 0) };
        SCOPE_MEMOS.with(|cell| {
            let mut arr = cell.borrow_mut();
            let m = &mut arr[ring as usize];
            if m.seen_inval != inval || m.seen_xid != xid || m.seen_sub != sub || m.seen_cid != cid {
                m.r#gen += 1;
                (m.seen_inval, m.seen_xid, m.seen_sub, m.seen_cid) = (inval, xid, sub, cid);
            }
            m.r#gen + 1
        })
    };
    pub(super) jprog_save() -> JournalProgress => {
        let mut s = JournalProgress { command: 0, target: INVALID_OID, params: [0; PGSTAT_NUM_PROGRESS_PARAM] };
        sift_pg_progress_save(&raw mut s.command, &raw mut s.target, s.params.as_mut_ptr());
        s
    };
    pub(super) jprog_restore(s: &JournalProgress) -> () => {
        if s.command == 0 { return; }
        let p = core::array::from_fn::<c_int, PGSTAT_NUM_PROGRESS_PARAM, _>(|i| i as c_int);
        pgstat_progress_start_command(ProgressCommandType(s.command as u32), s.target);
        pgstat_progress_update_multi_param(PGSTAT_NUM_PROGRESS_PARAM as c_int, p.as_ptr(), s.params.as_ptr());
    };
    pub(super) index_predicate(indexoid: Oid) -> *mut List => {
        let idx = index_open(indexoid, AccessShareLock as c_int);
        let pred = list_copy(RelationGetIndexPredicate(idx));
        index_close(idx, AccessShareLock as c_int);
        pred
    };
    pub(super) owner_scope_text(owner: Oid, am: Oid, fact: *mut Oid) -> *mut c_char => {
        let itup = SearchSysCache1(SysCacheIdentifier::INDEXRELID, ObjectIdGetDatum(owner));
        if itup.is_null() { return ptr::null_mut(); }
        let ix = GETSTRUCT::<FormData_pg_index>(itup);
        *fact = (*ix).indrelid;
        let member = if (*ix).indnatts > 0 { *(*ix).indkey.values.as_ptr() } else { 0 };
        let ctup = if (*ix).indisvalid && (*ix).indisready {
            SearchSysCache1(SysCacheIdentifier::RELOID, ObjectIdGetDatum(owner))
        } else { ptr::null_mut() };
        ReleaseSysCache(itup);
        if ctup.is_null() { return ptr::null_mut(); }
        let owner_am = (*GETSTRUCT::<FormData_pg_class>(ctup)).relam;
        let mut isnull = false;
        let opts = SysCacheGetAttr(SysCacheIdentifier::RELOID, ctup, ANUM_PG_CLASS_RELOPTIONS, &raw mut isnull);
        let scope_am = (*sift_pg_runtime::crt::catalog_callbacks::sift_catalog()).scope_am;
        let mut text: *mut c_char = ptr::null_mut();
        if !isnull && (owner_am == am || owner_am == scope_am) {
            let opt = if owner_am == scope_am { "pairs" } else { "scope" };
            for d in sift_pg_base::pg::ast::list_iter_ptr::<DefElem>(untransformRelOptions(opts)) {
                if !d.is_null() && cstr_lossy((*d).defname) == opt { text = defGetString(d); }
            }
        }
        ReleaseSysCache(ctup);
        if text.is_null() || owner_am != scope_am { return text; }
        let attname = if member > 0 { get_attname(*fact, member, true) } else { ptr::null_mut() };
        if attname.is_null() { return ptr::null_mut(); }
        let s = std::ffi::CString::new(format!("_scope: {} -> {}", cstr_lossy(quote_identifier(attname)), cstr_lossy(text))).unwrap_or_default();
        pstrdup(s.as_ptr())
    };
    row_desc(heap: Relation, plan: *const JournalScan) -> TupleDesc => {
        let (attrs, hdesc) = (slice_i32((&raw const (*plan).attrs).cast::<AttrNumber>(), (*plan).nattrs), RelationGetDescr(heap));
        tuple_desc((*plan).nattrs + 1, |desc| {
            TupleDescInitEntry(desc, 1, ptr::null(), INT8OID, -1, 0);
            for (i, &attno) in attrs.iter().enumerate() {
                let att = TupleDescAttr(hdesc, (attno - 1) as usize);
                TupleDescInitEntry(desc, (i + 2) as AttrNumber, ptr::null(), (*att).atttypid, (*att).atttypmod, c_int::from((*att).attndims));
            }
        })
    };
    fill_row_impl(slot: *mut TupleTableSlot, fill: *mut JournalFill) -> bool => {
        let mut tid = ItemPointerData { ip_blkid: BlockIdData { bi_hi: 0, bi_lo: 0 }, ip_posid: 0 };
        let mut nl = false;
        CHECK_FOR_INTERRUPTS();
        itemptr_decode(&mut tid, slot_getattr(slot, 1, &mut nl) as i64);
        let (page, off) = (tid_block(&tid), tid.ip_posid);
        for j in counted_mut((*fill).indexes, (*fill).nindexes) {
            if (*fill).page != page {
                j.present.fill(false);
                while j.next != i64::MAX {
                    if j.next != 0 {
                        let mut xt = ItemPointerData { ip_blkid: BlockIdData { bi_hi: 0, bi_lo: 0 }, ip_posid: 0 };
                        itemptr_decode(&mut xt, j.next);
                        if tid_block(&xt) > page { break; }
                        if tid_block(&xt) == page { j.present[(xt.ip_posid - 1) as usize] = true; }
                    }
                    let mut xv: Datum = 0;
                    j.next = if tuplesort_getdatum(j.tids, true, false, &raw mut xv, &raw mut nl, ptr::null_mut()) { xv as i64 } else { i64::MAX };
                }
            }
            if !j.present[(off - 1) as usize] {
                let mut nls = [false; 2];
                let mut vals = [slot_getattr(slot, c_int::from(j.lanes[0]), &mut nls[0]), slot_getattr(slot, c_int::from(j.lanes[1]), &mut nls[1])];
                index_insert(j.rel, vals.as_mut_ptr(), nls.as_mut_ptr(), &raw mut tid, (*fill).heap, IndexUniqueCheck::UNIQUE_CHECK_NO, false, j.info);
                j.present[(off - 1) as usize] = true;
            }
        }
        if (*fill).page != page { pgstat_progress_update_param(PROGRESS_SCAN_BLOCKS_DONE, i64::from(page)); }
        (*fill).page = page;
        true
    };
    scan_journal_rows(
        heap: Relation,
        snap: Snapshot,
        plan: *const JournalScan,
        first: BlockNumber,
        end: BlockNumber,
        consume: extern "C" fn(*mut TupleTableSlot, *mut RawVoid) -> bool,
        arg: *mut RawVoid,
    ) -> u64 => {
        let scan = table_beginscan_strat(heap, snap, 0, ptr::null_mut(), true, false);
        let in_slot = table_slot_create(heap, ptr::null_mut());
        let out_slot = MakeSingleTupleTableSlot(row_desc(heap, plan), &raw const TTSOpsVirtual);
        let (desc, mut root_page, mut rows) = ((*out_slot).tts_tupleDescriptor, INVALID_BLOCK_NUMBER, 0u64);
        let mut roots = [0 as OffsetNumber; MaxHeapTuplesPerPage as usize];
        let attrs = slice_i32((&raw const (*plan).attrs).cast::<AttrNumber>(), (*plan).nattrs);
        heap_setscanlimits(scan, first, end - first);
        while table_scan_getnextslot(scan, ScanDirection::ForwardScanDirection, in_slot) {
            let tuple = ExecFetchSlotHeapTuple(in_slot, false, ptr::null_mut());
            let mut root = (*tuple).t_self;
            CHECK_FOR_INTERRUPTS();
            rows += 1;
            if ((*(*tuple).t_data).t_infomask2 & HEAP_ONLY_TUPLE) != 0 {
                let (page, off) = (tid_block(&root), root.ip_posid);
                if root_page != page {
                    let buf = (*scan.cast::<HeapScanDescPrefix>()).rs_cbuf;
                    LockBuffer(buf, buf_lock_mode(BUFFER_LOCK_SHARE));
                    heap_get_root_tuples(BufferGetPage(buf), roots.as_mut_ptr());
                    LockBuffer(buf, buf_lock_mode(BUFFER_LOCK_UNLOCK));
                    root_page = page;
                }
                let root_off = roots[(off - 1) as usize];
                if root_off == 0 && errstart(ERROR as c_int, ptr::null()) {
                    errcode(ERRCODE_DATA_CORRUPTED);
                    errmsg_internal(c"heap-only tuple (%u,%u) has no root in table \"%s\"".as_ptr(), page, u32::from(off), RelationGetRelationName(heap));
                    errfinish(c"scope_pg.rs".as_ptr(), line!() as c_int, c"scan_journal_rows".as_ptr());
                }
                ItemPointerSet(&mut root, page, root_off);
            }
            ExecClearTuple(out_slot);
            let (vals, isnulls) = (counted_mut((*out_slot).tts_values, attrs.len() + 1), counted_mut((*out_slot).tts_isnull, attrs.len() + 1));
            (vals[0], isnulls[0]) = (itemptr_encode(&root) as Datum, false);
            for (i, &att) in attrs.iter().enumerate() {
                let mut isnull = false;
                let v = slot_getattr(in_slot, c_int::from(att), &mut isnull);
                (vals[i + 1], isnulls[i + 1]) = (v, isnull);
            }
            ExecStoreVirtualTuple(out_slot);
            if !consume(out_slot, arg) { break; }
        }
        ExecDropSingleTupleTableSlot(out_slot);
        FreeTupleDesc(desc);
        ExecDropSingleTupleTableSlot(in_slot);
        table_endscan(scan);
        rows
    };
    pub(super) scope_journal_fill(heapid: Oid, journals: *const List, snap: Snapshot) -> () => {
        let heap = table_open(heapid, NoLock as c_int);
        let (mut uid, mut sec) = (INVALID_OID, 0 as c_int);
        let cx = sift_pg_runtime::crt::host::memory_transactions::sift_mem_allocset_create(CurrentMemoryContext.cast(), c"scope journal validation".as_ptr());
        let mcxt_guard = PgMcxtGuard::switch(cx);
        GetUserIdAndSecContext(&raw mut uid, &raw mut sec);
        SetUserIdAndSecContext((*(*heap).rd_rel).relowner, sec | SECURITY_RESTRICTED_OPERATION);
        let nest = NewGUCNestLevel();
        RestrictSearchPath();
        sift_col_journal_validating.store(true, Ordering::Relaxed);
        let res = sift_pg_base::pg::pg_try_call(|| {
            let j_elems = if journals.is_null() { &[] } else { slice_i32((*journals).elements, (*journals).length) };
            let n = j_elems.len() as c_int;
            let (mut launched, mut nattrs, mut workers, mut work_kb) = (0 as c_int, 0i32, 0i32, 0i32);
            let indexes = palloc0(j_elems.len() * size_of::<JournalIndex>()).cast::<JournalIndex>();
            let indkeys = palloc(j_elems.len().max(1) * size_of::<[i16; 2]>()).cast::<[i16; 2]>();
            let lanes = palloc(j_elems.len().max(1) * size_of::<[i16; 2]>()).cast::<[i16; 2]>();
            let attrs = palloc((j_elems.len() * 2).max(1) * size_of::<i16>()).cast::<i16>();
            let (blocks, mut first, mut rows) = (RelationGetNumberOfBlocks(heap), 0 as BlockNumber, 0u64);
            let (indexes_s, indkeys_s) = (counted_mut(indexes, j_elems.len()), counted_mut(indkeys, j_elems.len().max(1)));
            for (idx, elem) in j_elems.iter().enumerate() {
                let rel = index_open(elem.oid_value, RowExclusiveLock as c_int);
                indexes_s[idx].rel = rel;
                let ik = (*(*rel).rd_index).indkey.values.as_slice(2);
                indkeys_s[idx] = [ik[0], ik[1]];
            }
            let can_par = (*(*heap).rd_rel).relpersistence != TEMP_REL_PERSISTENCE && !IsInParallelMode() && !IsSubTransaction();
            crate::f2::scope::store::sibling::sift_rs_f2b_plan_journal_fill(
                indkeys.as_ref(), n as u32, blocks, can_par, max_parallel_workers, max_parallel_maintenance_workers,
                sift_pg_runtime::crt::memtrack::sift_mem_maint_kb(), attrs.as_mut(), Some(&mut nattrs), lanes.as_mut(), Some(&mut workers), Some(&mut work_kb),
            );
            let lanes_s = counted_mut(lanes, j_elems.len().max(1));
            for (j, &lane) in indexes_s.iter_mut().zip(&lanes_s[..j_elems.len()]) {
                let mut iv = MaybeUninit::<IndexVacuumInfo>::zeroed();
                let ivp = iv.as_mut_ptr();
                ((*ivp).index, (*ivp).heaprel, (*ivp).report_progress, (*ivp).estimated_count, (*ivp).message_level, (*ivp).num_heap_tuples) =
                    (j.rel, heap, true, true, DEBUG2 as c_int, f64::from((*(*heap).rd_rel).reltuples));
                j.lanes = lane;
                pgstat_progress_update_param(PROGRESS_CREATEIDX_PHASE, PROGRESS_CREATEIDX_PHASE_VALIDATE_IDXSCAN);
                j.info = BuildIndexInfo(j.rel);
                (*j.info).ii_Concurrent = true;
                j.tids = tuplesort_begin_datum(INT8OID, Int8LessOperator, INVALID_OID, false, work_kb, ptr::null_mut(), 0);
                pfree(index_bulk_delete(ivp, ptr::null_mut(), Some(collect_tid), j.tids.cast()).cast());
                tuplesort_performsort(j.tids);
            }
            let psz = offset_of!(JournalScan, attrs) + (nattrs.max(0) as usize) * size_of::<AttrNumber>();
            let plan = palloc0(psz).cast::<JournalScan>();
            ((*plan).common.heaprelid, (*plan).common.indexrelid, (*plan).common.isconcurrent) = (RelationGetRelid(heap), j_elems[0].oid_value, true);
            ((*plan).blocks, (*plan).workers, (*plan).nattrs) = (blocks, workers, nattrs);
            counted_mut((&raw mut (*plan).attrs).cast::<AttrNumber>(), nattrs).copy_from_slice(slice_i32(attrs, nattrs));
            let mut fill = JournalFill { heap, indexes, nindexes: n, page: INVALID_BLOCK_NUMBER };
            pgstat_progress_update_param(PROGRESS_CREATEIDX_PHASE, PROGRESS_CREATEIDX_PHASE_VALIDATE_TABLESCAN);
            pgstat_progress_update_param(PROGRESS_SCAN_BLOCKS_TOTAL, i64::from(blocks));
            pgstat_progress_update_param(PROGRESS_SCAN_BLOCKS_DONE, 0);
            if workers > 0 {
                let ldr = sift_pg_runtime::crt::host::worker_par::sift_par_enter(false).cast::<CSiftParLeader>();
                let ts = tuplestore_begin_heap(false, false, work_kb);
                let desc = row_desc(heap, plan);
                let sl = MakeSingleTupleTableSlot(desc, &raw const TTSOpsMinimalTuple);
                if sift_pg_runtime::crt::host::worker_par::sift_par_setup(ldr.cast(), c"sift_scope_journal_worker".as_ptr(), workers, psz, (workers as usize) * JOURNAL_QUEUE_BYTES, snap.cast()) {
                    copy_opt(plan.cast::<u8>(), (*ldr).shared.cast::<u8>(), psz);
                    let parts = counted_mut((*ldr).parts.cast::<[u8; JOURNAL_QUEUE_BYTES]>(), workers);
                    for part in parts.iter_mut() { shm_mq_set_receiver(shm_mq_create(part.as_mut_ptr().cast(), JOURNAL_QUEUE_BYTES), MyProc); }
                    if sift_pg_runtime::crt::host::worker_par::sift_par_launch(ldr.cast(), c"scope journal validation".as_ptr(), (*indexes).rel.cast(), workers, ptr::null_mut()) {
                        let par_res = sift_pg_base::pg::pg_try_call(|| {
                            launched = (*(*ldr).pcxt).nworkers_launched;
                            for (part, wk) in parts.iter_mut().zip(slice_i32((*(*ldr).pcxt).worker, launched)) {
                                let h = shm_mq_attach(part.as_mut_ptr().cast(), (*(*ldr).pcxt).seg, wk.bgwhandle);
                                let (mut nb, mut dt) = (0usize, ptr::null_mut::<RawVoid>());
                                while shm_mq_receive(h, &raw mut nb, &raw mut dt, false) == shm_mq_result::SHM_MQ_SUCCESS {
                                    let copy = palloc(nb).cast::<u8>();
                                    copy_opt(dt.cast::<u8>(), copy, nb);
                                    ExecStoreMinimalTuple(copy.cast(), sl, true);
                                    tuplestore_puttupleslot(ts, sl);
                                    rows += 1;
                                }
                                ExecClearTuple(sl);
                                shm_mq_detach(h);
                            }
                            sift_pg_runtime::crt::host::worker_par::sift_par_wait(ldr.cast());
                        });
                        sift_pg_runtime::crt::host::worker_par::sift_par_end(ldr.cast());
                        if let Err(e) = par_res { reraise_err(e); }
                    }
                }
                while tuplestore_gettupleslot(ts, true, false, sl) { let _ = fill_row_impl(sl, &raw mut fill); }
                ExecDropSingleTupleTableSlot(sl);
                FreeTupleDesc(desc);
                tuplestore_end(ts);
                first = crate::f2::scope::store::sibling::sift_rs_f2b_journal_range_start((*plan).blocks, (*plan).workers, launched);
            }
            if first < blocks { rows += scan_journal_rows(heap, snap, plan, first, blocks, fill_row_cb, (&raw mut fill).cast()); }
            pgstat_progress_update_param(PROGRESS_SCAN_BLOCKS_DONE, i64::from(blocks));
            if errstart(DEBUG1 as c_int, ptr::null()) {
                errmsg_internal(c"sift scope journal validation: pairs_heap_scans=%d workers_launched=%d rows_examined=%llu journals=%d".as_ptr(), c_int::from(blocks != 0), launched, rows, n);
                errfinish(c"scope_pg.rs".as_ptr(), line!() as c_int, c"scope_journal_fill".as_ptr());
            }
            for j in counted_mut(indexes, n) {
                tuplesort_end(j.tids);
                index_insert_cleanup(j.rel, j.info);
                index_close(j.rel, NoLock as c_int);
            }
        });
        sift_col_journal_validating.store(false, Ordering::Relaxed);
        AtEOXact_GUC(false, nest);
        SetUserIdAndSecContext(uid, sec);
        drop(mcxt_guard);
        if let Err(e) = res { reraise_err(e); }
        MemoryContextDelete(cx.cast());
        table_close(heap, NoLock as c_int);
    };
    pub(super) sift_sc_spec_view(spec: *const SiftScopeSpec, hop: i32, out: *mut SpecView) -> () => {
        let sp = &*spec.cast::<SiftScopeSpecC>();
        let rel = if hop == 0 { &raw const sp.rel } else if hop == 1 { sp.joined } else { sp.via };
        if rel.is_null() { return; }
        let r = &*rel;
        *out = SpecView {
            key_name: sp.key_name, fk: sp.fk, schema: r.schema, name: r.name, a: r.a, b: r.b, index_name: r.index_name,
            text: sp.text, cols_list: sp.cols.cast(), max_mult: sp.max_multiplicity, has_joined: !sp.joined.is_null(), has_cols: !sp.cols.is_null(),
        };
    };
    pub(super) sift_sc_pair(index: *mut HostRel, member: i16, key: i16, unique: *mut bool) -> bool => {
        let idx: Relation = index.cast();
        let i = &*(*idx).rd_index;
        let ik = i.indkey.values.as_slice(2);
        *unique = i.indisunique;
        (*(*idx).rd_rel).relam == BTREE_AM_OID && i.indimmediate && i.indisvalid && i.indisready && i.indnatts == 2 && i.indnkeyatts == 2
            && ((ik[0] == member && ik[1] == key) || (ik[0] == key && ik[1] == member))
    };
    pub(super) sift_sc_count_btree() -> () => {
        #[cfg(feature = "testing")]
        if !sift_plan_work.is_null() { (*sift_plan_work).btrees += 1; }
    };
    pub(super) sift_sc_memo_valid(ring: i32, generation: u64) -> bool => { scope_memo_gen(ring) == generation };
    pub(super) sift_sc_register_groups() -> () => { sift_pg_runtime::crt::cachebudget_evict::sift_cache_register(&raw const GROUPS_KIND.0); };
    journal_worker_body(seg: *mut dsm_segment, toc: *mut shm_toc) -> () => {
        let (mut w, id) = (MaybeUninit::<SiftParWorkerC>::zeroed(), ParallelWorkerNumber);
        sift_pg_runtime::crt::host::worker_par::sift_par_worker_begin(w.as_mut_ptr().cast(), toc.cast());
        let wp = w.as_ptr();
        let plan = (*wp).shared.cast::<JournalScan>();
        let parts = counted_mut((*wp).parts.cast::<[u8; JOURNAL_QUEUE_BYTES]>(), (*plan).workers);
        let q = parts[id as usize].as_mut_ptr().cast::<shm_mq>();
        shm_mq_set_sender(q, MyProc);
        let h = shm_mq_attach(q, seg, ptr::null_mut());
        let s0 = crate::f2::scope::store::sibling::sift_rs_f2b_journal_range_start((*plan).blocks, (*plan).workers, id);
        let s1 = crate::f2::scope::store::sibling::sift_rs_f2b_journal_range_start((*plan).blocks, (*plan).workers, id + 1);
        scan_journal_rows((*wp).heap.cast(), (*wp).snapshot.cast(), plan, s0, s1, send_row_cb, h.cast());
        shm_mq_detach(h);
        sift_pg_runtime::crt::host::worker_par::sift_par_worker_end(w.as_mut_ptr().cast());
    };
    #[cfg(feature = "testing")]
    journals_probe_body(index: Relation, scope: c_int, fail_at: c_int, failed: *mut bool) -> c_int => {
        let mut counted: c_int = 0;
        *failed = false;
        sift_pg_col::scope::journal::sift_rs_scope_probe_arm(fail_at);
        match sift_pg_base::pg::subxact(|| {
            sift_pg_base::guard::call_host(|eb| {
                sift_pg_col::scope::journal::sift_rs_scope_probe_open_close(index.cast::<HostRel>().as_ref(), scope, Some(&mut counted), Some(eb))
            })
        }) {
            Ok(Ok(())) => {}
            Ok(Err(_)) => *failed = true,
            Err(e) => reraise_err(e),
        }
        counted
    };
    groups_fill_body(t: *mut SiftConnTagsC, arg: *mut RawVoid) -> () => {
        sift_pg_base::pg::frame::pg_rs_call(ptr::null_mut(), |eb| sift_pg_col::scope::journal::sift_rs_sj_groups_fill(t.cast::<RawVoid>().as_mut(), arg.as_ref(), Some(eb)));
    };
    jphase_ctx_body(arg: *mut RawVoid) -> () => {
        let p = &*arg.cast::<JournalPhase>();
        let nm = if p.journal != INVALID_OID { sift_pg_runtime::crt::host::memory_transactions::sift_errctx_name(p.journal) } else { ptr::null_mut() };
        if !nm.is_null() { errcontext_msg(c"scope journal \"%s\": %s".as_ptr(), nm, p.what); pfree(nm.cast()); }
        else { errcontext_msg(c"scope journals: %s".as_ptr(), p.what); }
    };
    collect_tid_body(tid: ItemPointer, arg: *mut RawVoid) -> bool => { tuplesort_putdatum(arg.cast(), itemptr_encode(&*tid) as Datum, false); false };
    send_row_body(slot: *mut TupleTableSlot, arg: *mut RawVoid) -> bool => {
        let t = ExecCopySlotMinimalTuple(slot);
        let st = shm_mq_send(arg.cast(), (*t).t_len as usize, t.cast(), false, false);
        pfree(t.cast());
        st == shm_mq_result::SHM_MQ_SUCCESS
    };
    member_of_group_body(arg: *mut RawVoid, slot: *mut TupleTableSlot) -> bool => {
        let (buf, mut m) = (&mut *arg.cast::<GmBuf>(), 0i64);
        if sift_pg_f1::conn::pg::fill::sift_conn_slot_word(&mut *slot.cast(), buf.member, &mut m) {
            if buf.n == buf.space {
                buf.space = 64u32.max(buf.space * 2);
                let bytes = (buf.space as usize) * size_of::<i64>();
                buf.m = if buf.m.is_null() { palloc(bytes) } else { repalloc_huge(buf.m.cast(), bytes) }.cast();
            }
            counted_mut(buf.m, buf.space)[buf.n as usize] = m;
            buf.n += 1;
        }
        !buf.over
    };
    journal_gone_body(arg: *mut RawVoid) -> () => { crate::f2::scope::store::sibling::sift_rs_f2b_pending_journal_forget((*arg.cast::<PendingJournal>()).index); };
}

sift_pg_base::sys::c_pg_callbacks! {
    pub [export] sift_scope_journal_worker(seg: *mut dsm_segment, toc: *mut shm_toc) -> () => { journal_worker_body(seg, toc); };
    #[cfg(feature = "testing")]
    pub [export] sift_scope_journals_probe(index: Relation, scope: c_int, fail_at: c_int, failed: *mut bool) -> c_int => { journals_probe_body(index, scope, fail_at, failed) };
    pub(super) [c] groups_fill_cb(t: *mut SiftConnTagsC, arg: *mut RawVoid) -> () => { groups_fill_body(t, arg); };
    [unwind] collect_tid(tid: ItemPointer, arg: *mut RawVoid) -> bool => { collect_tid_body(tid, arg) };
    [c] fill_row_cb(slot: *mut TupleTableSlot, arg: *mut RawVoid) -> bool => { fill_row_impl(slot, arg.cast()) };
    [c] send_row_cb(slot: *mut TupleTableSlot, arg: *mut RawVoid) -> bool => { send_row_body(slot, arg) };
    pub(super) [c] member_of_group_cb(arg: *mut RawVoid, slot: *mut RawVoid) -> bool => { member_of_group_body(arg, slot.cast()) };
    pub(super) [unwind] jphase_ctx_cb(arg: *mut RawVoid) -> () => { jphase_ctx_body(arg); };
    pub(super) [unwind] journal_gone_cb(arg: *mut RawVoid) -> () => { journal_gone_body(arg); };
    pub(super) [c] btree_memo_inval(_a: Datum, _c: c_int, h: u32) -> () => { crate::f2::scope::store::build_cur::sift_rs_f2b_btree_memo_inval(h); };
    [c] groups_oldest_cb(_a: *mut RawVoid) -> u64 => { sift_pg_col::scope::journal::sift_rs_sj_groups_oldest() };
    [c] groups_evict_one_cb(_a: *mut RawVoid) -> bool => { sift_pg_col::scope::journal::sift_rs_sj_groups_evict_one() };
    [c] groups_evict_all_cb(_a: *mut RawVoid) -> () => { sift_pg_col::scope::journal::sift_rs_sj_groups_evict_all(); };
    pub(super) [c] journal_subxact(ev: c_int, sub: u32, par: u32, _arg: *mut RawVoid) -> () => {
        if ev == SUBXACT_EVENT_ABORT_SUB || ev == SUBXACT_EVENT_COMMIT_SUB {
            crate::f2::scope::store::sibling::sift_rs_f2b_pending_journal_subxact(ev == SUBXACT_EVENT_ABORT_SUB, sub, par);
        }
    };
}

static GROUPS_KIND: SyncCacheKind = SyncCacheKind(CCacheKind {
    name: c"col_scope_groups".as_ptr(),
    oldest: Some(groups_oldest_cb),
    evict_one: Some(groups_evict_one_cb),
    evict_all: Some(groups_evict_all_cb),
    counts: ptr::null_mut(),
    bytes: None,
    ctx: ptr::null_mut(),
});
