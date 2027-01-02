//! PostgreSQL tracking and granule error/append helpers ported from `postgres/buf/page/track.c`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Mutex;

use sift_abi::ffi::CItemPointerData;
use sift_abi::handles::{
    SiftAuxBudget, SiftColRel, SiftErrCtx, SiftF2DiffEnv, SiftKeyRange, SiftL0Bounds, SiftTxnStage,
};
use sift_abi::{
    HostCallInfo, HostMemCtx, HostRel, HostSlot, PgExecutorState, PgIndexInfo, PgTupleDesc, SiftErrBuf, SiftStatus,
};
use sift_host::SiftError;
use sift_host::pg_consts::{SIFT_SKIP_WRITE, SUBXACT_EVENT_ABORT_SUB};
use sift_pg_base::abi::shared_types::CSiftColSchema;
use sift_pg_base::abi::sift_types::{CSiftCell, SiftColDef};
use sift_pg_base::pg::guard;
use sift_pg_core::sys::runtime::arena::{
    SIFT_ERR_CORRUPT, SIFT_ERR_INVALID_PARAM, SIFT_ERR_LIMIT, SIFT_ERR_UNSUPPORTED, sift_util_scope_get,
    sift_util_scope_longjmp,
};
use sift_pg_core::sys::shm::col_track::CColTrackEntry;
use sift_pg_sys::pg;

use crate::f2::storage::abi::consts::SIFT_AUX_SKIP_AGG_CAP;
use crate::f2::storage::build::stream::SIFT_AUX_EXPLICIT_SKIP_CAP;
use crate::f2::storage::col_delta::srv_stage::{sift_cdi_flush_remapped_delete, sift_cdi_stage_update};
use crate::f2::storage::l0::ops::CL0Bounds;
use crate::f2::storage::l0::ops::stage_exports::sift_stage_epoch;
use crate::f2::storage::meta::aux_budget::sift_aux_skip_budget;
use crate::f2::storage::root::journal::identity::sift_f2_journal_key;
use crate::f2::storage::root::journal::ops::sift_f2_journal_on;
use crate::f2::storage::root::leaf::{
    RootBeginMemo, RootChainTid, RootCopyTarget, RootExtractKey, RootFlushDelete, RootLiveTarget, RootNoteTid,
    RootPrepareTrack, RootRecursiveTrack, RootStageOpen, RootTakeTid, RootTrackTarget, RootTrigger,
};
use crate::f2::storage::root::rel::rel::{
    sift_f2_href_row_bounds, sift_f2_href_tuple_bounds, sift_f2_key_of, sift_f2_rel,
};

const SIFT_SKIP_MAX_OFF: u64 = u32::MAX as u64;
const INDEX_KEYS_CAP: usize = pg::INDEX_MAX_KEYS as usize;
const SIFT_CHAIN_ROOTS_SIZE: usize = 20 + (pg::MaxHeapTuplesPerPage as usize) * size_of::<pg::OffsetNumber>();

static TRK_XACT_CB: Mutex<Option<unsafe extern "C" fn()>> = Mutex::new(None);
static TRK_SUBXACT_CB: Mutex<Option<unsafe extern "C" fn(u32)>> = Mutex::new(None);

static TRK_MEMO_GEN: AtomicU64 = AtomicU64::new(0);
static TRK_MEMO_INVAL: AtomicU64 = AtomicU64::new(0);
static TRK_MEMO_XID: AtomicU32 = AtomicU32::new(0);
static TRK_MEMO_SUB: AtomicU32 = AtomicU32::new(0);
static TRK_MEMO_CID: AtomicU32 = AtomicU32::new(0);

#[repr(C)]
struct CF2DiffEnv {
    range: *const SiftKeyRange,
    heap: pg::Relation,
    index: pg::Relation,
    f: *mut crate::f2::storage::abi::structs::CSiftF2Rel,
    direct: bool,
    info: *mut pg::IndexInfo,
    estate: *mut pg::EState,
    slot: *mut pg::TupleTableSlot,
    pred: *mut pg::ExprState,
    cx: pg::MemoryContext,
}

unsafe extern "C" {
    #[cfg(feature = "testing")]
    static sift_test_no_track: bool;
    #[cfg(feature = "testing")]
    static sift_test_no_chain_root: bool;
    fn sift_cf_cc_stats_note(tag: u8, handled: bool);
}

#[inline]
const fn trigger_fired_for_row(event: u32) -> bool {
    (event & pg::TRIGGER_EVENT_ROW) != 0
}

#[inline]
const fn trigger_fired_by_update(event: u32) -> bool {
    (event & pg::TRIGGER_EVENT_OPMASK) == pg::TRIGGER_EVENT_UPDATE
}

#[inline]
unsafe fn heap_tuple_header_is_heap_only(tup: pg::HeapTupleHeader) -> bool {
    // SAFETY: caller guarantees `tup` is a live `HeapTupleHeader`.
    unsafe { ((*tup).t_infomask2 & pg::HEAP_ONLY_TUPLE) != 0 }
}

#[inline]
unsafe fn reset_expr_context(econtext: *mut pg::ExprContext) {
    // SAFETY: mirrors PostgreSQL's `ResetExprContext` macro.
    unsafe { pg::MemoryContextReset((*econtext).ecxt_per_tuple_memory) }
}

#[inline]
fn pack_tid(tid: &CItemPointerData) -> u64 {
    (u64::from(tid.block()) << 16) | u64::from(tid.ip_posid)
}

fn catmemo_gen() -> u64 {
    let xid = pg::GetTopTransactionIdIfAny();
    let own = xid != 0;
    // SAFETY: PostgreSQL backend-local transaction state and invalidation counter.
    let (sub, cid, inval) = unsafe {
        let sub = if own { pg::GetCurrentSubTransactionId() } else { 0 };
        let cid = if own { pg::GetCurrentCommandId(false) } else { u32::MAX };
        let inval = (&raw const pg::SharedInvalidMessageCounter).read();
        (sub, cid, inval)
    };
    if TRK_MEMO_INVAL.load(Ordering::Relaxed) == inval
        && TRK_MEMO_XID.load(Ordering::Relaxed) == xid
        && TRK_MEMO_SUB.load(Ordering::Relaxed) == sub
        && TRK_MEMO_CID.load(Ordering::Relaxed) == cid
    {
        return TRK_MEMO_GEN.load(Ordering::Relaxed) + 1;
    }
    let next_gen = TRK_MEMO_GEN.fetch_add(1, Ordering::Relaxed) + 1;
    TRK_MEMO_INVAL.store(inval, Ordering::Relaxed);
    TRK_MEMO_XID.store(xid, Ordering::Relaxed);
    TRK_MEMO_SUB.store(sub, Ordering::Relaxed);
    TRK_MEMO_CID.store(cid, Ordering::Relaxed);
    next_gen + 1
}

unsafe extern "C" fn trk_xact_hook(_event: i32, _arg: *mut c_void) {
    let cb = TRK_XACT_CB.lock().ok().and_then(|g| *g);
    if let Some(cb) = cb {
        // SAFETY: invoking the registered xact cleanup callback on the backend thread.
        unsafe { cb() };
    }
}

unsafe extern "C" fn trk_subxact_hook(event: i32, sub: u32, _parent: u32, _arg: *mut c_void) {
    if event == SUBXACT_EVENT_ABORT_SUB {
        let cb = TRK_SUBXACT_CB.lock().ok().and_then(|g| *g);
        if let Some(cb) = cb {
            // SAFETY: invoking the registered subxact abort callback on the backend thread.
            unsafe { cb(sub) };
        }
    }
}

/// # Safety
/// `err` must be valid or null.
pub(crate) unsafe fn f2r_register_track(
    xact: unsafe extern "C" fn(),
    subxact: unsafe extern "C" fn(u32),
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if let Ok(mut g) = TRK_XACT_CB.lock() {
        *g = Some(xact);
    }
    if let Ok(mut g) = TRK_SUBXACT_CB.lock() {
        *g = Some(subxact);
    }
    let res = guard(|| {
        let crt = &crate::host::bindings().crt;
        (crt.sift_xact_callback)(Some(trk_xact_hook), ptr::null_mut());
        (crt.sift_subxact_callback)(Some(trk_subxact_hook), ptr::null_mut());
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `rel`, `tid`, and `out` must be valid pointers; `err` valid or null.
pub(crate) unsafe fn f2r_note_tid(
    rel: *mut HostRel,
    tid: *const c_void,
    out: *mut RootNoteTid,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: caller guarantees valid `rel`, `tid`, and `out`.
        unsafe {
            let tracking = (crate::host::bindings().f1.sift_col_track_on)(rel);
            (*out).tracking = tracking;
            if tracking {
                (crate::host::bindings().crt.sift_xact_touch)();
                let pg_rel = &*rel.cast::<pg::RelationData>();
                (*out).spc_oid = pg_rel.rd_locator.spcOid;
                (*out).db_oid = pg_rel.rd_locator.dbOid;
                (*out).rel_number = pg_rel.rd_locator.relNumber;
                (*out).tid = pack_tid(&*tid.cast::<CItemPointerData>());
                (*out).subid = pg::GetCurrentSubTransactionId();
                (*out).cid = pg::GetCurrentCommandId(false);
                (*out).work_mem_kb = (&raw const pg::work_mem).read();
            }
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `rel`, `tid`, and `out` must be valid pointers.
pub(crate) unsafe fn f2r_take_tid(rel: *mut HostRel, tid: *const c_void, out: *mut RootTakeTid) {
    // SAFETY: caller guarantees valid `rel`, `tid`, and `out`.
    unsafe {
        let pg_rel = &*rel.cast::<pg::RelationData>();
        (*out).spc_oid = pg_rel.rd_locator.spcOid;
        (*out).db_oid = pg_rel.rd_locator.dbOid;
        (*out).rel_number = pg_rel.rd_locator.relNumber;
        (*out).tid = pack_tid(&*tid.cast::<CItemPointerData>());
        (*out).cid = pg::GetCurrentCommandId(false);
    }
}

/// # Safety
/// `rel`, `idx`, and `out` must be valid pointers.
pub(crate) unsafe fn f2r_begin_memo(rel: *mut HostRel, idx: *mut HostRel, out: *mut RootBeginMemo) {
    // SAFETY: caller guarantees valid `rel`, `idx`, and `out`.
    unsafe {
        (*out).heap_oid = (*rel.cast::<pg::RelationData>()).rd_id;
        (*out).index_oid = (*idx.cast::<pg::RelationData>()).rd_id;
        if pg::IsTransactionState() {
            pg::AcceptInvalidationMessages();
        }
        (*out).generation = catmemo_gen();
    }
}

pub(crate) fn f2r_memo_valid(generation: u64) -> bool {
    catmemo_gen() == generation
}

/// # Safety
/// `fcinfo` and `out` must be valid pointers; `err` valid or null.
pub(crate) unsafe fn f2r_trigger(fcinfo: *mut HostCallInfo, out: *mut RootTrigger, err: *mut SiftErrBuf) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: `fcinfo` is a PostgreSQL trigger call info with `TriggerData` in `context`.
        unsafe {
            let td = (*fcinfo.cast::<pg::FunctionCallInfoBaseData>()).context.cast::<pg::TriggerData>();
            let is_row = trigger_fired_for_row((*td).tg_event);
            (*out).is_row = is_row;
            if is_row {
                let tgoid = (*(*td).tg_trigger).tgoid;
                let e = sift_pg_col::am::connection_api::sift_col_track_entry(tgoid);
                (*out).td = td.cast();
                (*out).entry = e.cast();
                (*out).tg_rel = (*td).tg_relation.cast();
                (*out).trig_tup = (*td).tg_trigtuple;
                (*out).new_tup = (*td).tg_newtuple;
                (*out).entry_cx = (*e).cx;
                (*out).old_state = (*e).state;
                (*out).index_oid = (*e).index;
                (*out).generation = (*e).generation;
                (*out).cid = pg::GetCurrentCommandId(false);
                (*out).epoch = sift_stage_epoch();
                (*out).tgoid = tgoid;
                (*out).is_update = trigger_fired_by_update((*td).tg_event);
                #[cfg(feature = "testing")]
                {
                    (*out).test_no_track = (&raw const sift_test_no_track).read();
                    (*out).muted = (*e).muted;
                }
                #[cfg(not(feature = "testing"))]
                {
                    (*out).test_no_track = false;
                    (*out).muted = false;
                }
            }
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `cx`, `idx`, `heap`, `ia`, `ha`, and `out` must be valid pointers; `err` valid or null.
pub(crate) unsafe fn f2r_track_target(
    cx: *mut HostMemCtx,
    idx: *mut HostRel,
    heap: *mut HostRel,
    ia: *mut i16,
    ha: *mut i16,
    out: *mut RootTrackTarget,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: caller guarantees valid open relations, memory context, and output arrays.
        unsafe {
            let f = &*sift_f2_rel(idx);
            let pg_idx = idx.cast::<pg::RelationData>();
            let mut direct = pg::RelationGetIndexPredicate(pg_idx).is_null();
            (*out).index_oid = (*pg_idx).rd_id;
            (*out).spec = ptr::from_ref(&f.spec).cast_mut().cast();
            let cells_bytes = f.ncols().checked_mul(size_of::<CSiftCell>()).unwrap_or(usize::MAX);
            (*out).cells = pg::MemoryContextAllocZero(cx.cast(), cells_bytes);
            if sift_f2_journal_on(idx) {
                let _ = sift_f2_journal_key(&*heap, &*idx, &mut (*out).journal_att);
            }
            let col_rel =
                sift_pg_col::am::index_api::sift_col_rel(idx).cast::<sift_pg_col::am::index_options::CSiftColRel>();
            let schema = &*(*col_rel).schema.cast::<CSiftColSchema<SiftColDef>>();
            let cols = schema.cols();
            let indkey = (*(*pg_idx).rd_index).indkey.values.as_ptr();
            for (k, &key_col) in f.key_cols().iter().enumerate() {
                let attno = cols[usize::from(key_col)].attno;
                *ia.add(k) = attno;
                let hat = *indkey.add((attno - 1) as usize);
                *ha.add(k) = hat;
                direct &= hat != 0;
            }
            (*out).direct = direct;
            (*out).plain = direct && pg::RelationGetIndexExpressions(pg_idx).is_null();
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `cx`, `idx`, `heap`, and `out` must be valid pointers; `err` valid or null.
pub(crate) unsafe fn f2r_prepare_track(
    cx: *mut HostMemCtx,
    idx: *mut HostRel,
    heap: *mut HostRel,
    out: *mut RootPrepareTrack,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: allocates index/executor state inside `cx`, restoring `CurrentMemoryContext` on completion.
        unsafe {
            let old = pg::CurrentMemoryContext;
            pg::CurrentMemoryContext = cx.cast();
            let info = pg::BuildIndexInfo(idx.cast());
            let estate = pg::CreateExecutorState();
            let tupdesc = pg::CreateTupleDescCopy((*heap.cast::<pg::RelationData>()).rd_att);
            let slot = pg::MakeSingleTupleTableSlot(tupdesc, &raw const pg::TTSOpsHeapTuple);
            let pred = if !(*info).ii_Predicate.is_null() {
                pg::ExecPrepareQual((*info).ii_Predicate, estate)
            } else {
                ptr::null_mut()
            };
            pg::CurrentMemoryContext = old;
            (*out).info = info.cast();
            (*out).estate = estate.cast();
            (*out).slot = slot.cast();
            (*out).pred = pred;
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// All non-null pointers must be valid for the trigger key extraction; `err` valid or null.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn f2r_extract_key(
    td: *mut PgTupleDesc,
    tid: *const c_void,
    idx: *mut HostRel,
    cells: *mut c_void,
    key: *mut u8,
    info: *mut PgIndexInfo,
    estate: *mut PgExecutorState,
    slot: *mut HostSlot,
    pred: *mut c_void,
    iatt: *const i16,
    hatt: *const i16,
    bounds: *mut CL0Bounds,
    direct: bool,
    is_new: bool,
    out: *mut RootExtractKey,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: extracts key columns and optional bounds from `td` (`TriggerData`).
        unsafe {
            let td = &*td.cast::<pg::TriggerData>();
            let tup = if is_new { td.tg_newtuple } else { td.tg_trigtuple };
            let heap = td.tg_relation;
            let f = sift_f2_rel(idx);
            let col_rel = sift_pg_col::am::index_api::sift_col_rel(idx).cast::<SiftColRel>();
            let mut values = [0u64; INDEX_KEYS_CAP];
            let mut isnull = [false; INDEX_KEYS_CAP];
            if direct {
                let nkey = (*f).nkey();
                let descr = (*heap).rd_att;
                for k in 0..nkey {
                    let pos = (*iatt.add(k) - 1) as usize;
                    values[pos] = pg::heap_getattr(tup, c_int::from(*hatt.add(k)), descr, &mut isnull[pos]) as u64;
                }
                sift_f2_key_of(col_rel, f, cells.cast(), tid.cast(), values.as_ptr(), isnull.as_ptr(), key);
                if !bounds.is_null() {
                    sift_f2_href_tuple_bounds(
                        &*idx,
                        &*heap.cast::<HostRel>(),
                        &mut *tup,
                        &*key.cast::<[u8; sift_abi::format::SIFT_BOUND_BYTES]>(),
                        &mut *bounds.cast::<SiftL0Bounds>(),
                    );
                }
                (*out).held = true;
            } else {
                let ec = pg::GetPerTupleExprContext(estate.cast());
                (*ec).ecxt_scantuple = pg::ExecStoreHeapTuple(tup, slot.cast(), false);
                let held = pred.is_null() || pg::ExecQual(pred.cast(), ec);
                (*out).held = held;
                if held {
                    pg::FormIndexDatum(
                        info.cast(),
                        slot.cast(),
                        estate.cast(),
                        values.as_mut_ptr().cast(),
                        isnull.as_mut_ptr(),
                    );
                    sift_f2_key_of(col_rel, f, cells.cast(), tid.cast(), values.as_ptr(), isnull.as_ptr(), key);
                    if !bounds.is_null() {
                        sift_f2_href_row_bounds(
                            idx,
                            values.as_ptr(),
                            isnull.as_ptr(),
                            key,
                            bounds.cast::<SiftL0Bounds>(),
                        );
                    }
                }
                pg::ExecClearTuple(slot.cast());
                reset_expr_context(ec);
            }
            (*out).has_bounds = !bounds.is_null() && (*bounds).flags != 0;
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `rel` must be an open index relation and `entry` a valid `CColTrackEntry`.
pub(crate) unsafe fn f2r_mute_track(rel: *mut HostRel, entry: *mut c_void) {
    // SAFETY: closes the index without releasing locks and mutes tracking in testing builds.
    unsafe {
        pg::index_close(rel.cast(), sift_pg_base::abi::consts::NO_LOCK);
        #[cfg(feature = "testing")]
        {
            (*entry.cast::<CColTrackEntry>()).muted = true;
        }
        #[cfg(not(feature = "testing"))]
        let _ = entry;
    }
}

/// # Safety
/// `out` must be a valid pointer; `err` valid or null.
pub(crate) unsafe fn f2r_recursive_track(out: *mut RootRecursiveTrack, err: *mut SiftErrBuf) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: creates a small AllocSet child context and allocates zeroed `SiftChainRoots`.
        unsafe {
            let old = pg::CurrentMemoryContext;
            let cx = pg::AllocSetContextCreateInternal(
                old,
                c"sift_col track recursive".as_ptr(),
                pg::ALLOCSET_SMALL_MINSIZE as usize,
                pg::ALLOCSET_SMALL_INITSIZE as usize,
                pg::ALLOCSET_SMALL_MAXSIZE as usize,
            );
            (*out).old = old.cast();
            (*out).cx = cx.cast();
            (*out).hot = pg::MemoryContextAllocZero(cx, SIFT_CHAIN_ROOTS_SIZE);
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `entry` and `out` must be valid pointers; `err` valid or null.
pub(crate) unsafe fn f2r_reset_track(entry: *mut c_void, out: *mut *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: clears tracking entry state, resets its context, and allocates zeroed `SiftChainRoots`.
        unsafe {
            let e = &mut *entry.cast::<CColTrackEntry>();
            e.state = ptr::null_mut();
            e.release = None;
            pg::MemoryContextReset(e.cx.cast());
            *out = pg::MemoryContextAllocZero(e.cx.cast(), SIFT_CHAIN_ROOTS_SIZE);
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `entry` must be a valid `CColTrackEntry`.
pub(crate) unsafe fn f2r_publish_track(
    entry: *mut c_void,
    state: *mut c_void,
    release: unsafe extern "C" fn(*mut c_void),
) {
    // SAFETY: caller guarantees `entry` is valid.
    unsafe {
        let e = &mut *entry.cast::<CColTrackEntry>();
        e.state = state;
        e.release = Some(release);
    }
}

/// # Safety
/// `out` must be a valid pointer; `err` valid or null.
pub(crate) unsafe fn f2r_live_target(oid: u32, out: *mut RootLiveTarget, err: *mut SiftErrBuf) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: opens live index target with `RowExclusiveLock` and checks readiness.
        unsafe {
            if oid == 0 {
                (crate::host::bindings().f1.sift_col_track_orphan_fired)();
            } else if sift_pg_col::am::connection_api::sift_col_track_index_live(oid) {
                let idx = pg::index_open(oid, sift_pg_base::abi::consts::ROW_EXCLUSIVE_LOCK);
                let idx_rel = idx.cast::<HostRel>();
                (*out).live = true;
                (*out).idx = idx_rel;
                (*out).ready = (*(*idx).rd_index).indisready
                    && !(crate::host::bindings().maint.sift_quarantine_skips)(idx_rel, SIFT_SKIP_WRITE)
                    && sift_pg_col::am::index_api::sift_col_ops_tracks_addresses(&*idx_rel);
            }
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `out` must be a valid pointer; `err` valid or null.
pub(crate) unsafe fn f2r_copy_target(oid: u32, out: *mut RootCopyTarget, err: *mut SiftErrBuf) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: checks whether `oid` is a live columnar index copy and opens it with `RowExclusiveLock`.
        unsafe {
            let col_am = (*sift_pg_base::pg::externs::sift_catalog()).col_am;
            if pg::get_rel_relam(oid) == col_am && sift_pg_col::am::connection_api::sift_col_track_index_live(oid) {
                let cr = pg::try_relation_open(oid, sift_pg_base::abi::consts::ROW_EXCLUSIVE_LOCK);
                if !cr.is_null() {
                    let cr_rel = cr.cast::<HostRel>();
                    (*out).idx = cr_rel;
                    (*out).copy = (*(*cr).rd_index).indislive && (*(*cr).rd_index).indisready;
                    (*out).skip = (crate::host::bindings().maint.sift_quarantine_skips)(cr_rel, SIFT_SKIP_WRITE);
                }
            }
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `cx`, `idx`, and `out` must be valid pointers; `err` valid or null.
pub(crate) unsafe fn f2r_diff_context(
    cx: *mut HostMemCtx,
    idx: *mut HostRel,
    live: bool,
    out: *mut *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: creates a child AllocSet when `live` and closes `idx` with `NoLock`.
        unsafe {
            if live {
                *out = (crate::host::bindings().crt.sift_mem_allocset_create)(cx, c"sift_col track diff".as_ptr());
            }
            pg::index_close(idx.cast(), sift_pg_base::abi::consts::NO_LOCK);
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `td`, `roots`, and `out` must be valid pointers; `err` valid or null.
pub(crate) unsafe fn f2r_chain_tid(
    td: *mut PgTupleDesc,
    roots: *mut c_void,
    out: *mut RootChainTid,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: resolves HOT chain root TID from trigger data and memoized roots.
        unsafe {
            let td = &*td.cast::<pg::TriggerData>();
            let heap_only =
                trigger_fired_by_update(td.tg_event) && heap_tuple_header_is_heap_only((*td.tg_newtuple).t_data);
            (*out).heap_only = heap_only;
            if !heap_only {
                let mut tid = (*td.tg_trigtuple).t_self;
                #[cfg(feature = "testing")]
                let no_root = (&raw const sift_test_no_chain_root).read();
                #[cfg(not(feature = "testing"))]
                let no_root = false;
                if heap_tuple_header_is_heap_only((*td.tg_trigtuple).t_data) && !no_root {
                    let root_off = sift_pg_col::am::connection_api::sift_chain_root(
                        roots.cast::<sift_pg_col::am::tramps::CChainRootsPrefix>().as_mut(),
                        td.tg_relation.cast::<HostRel>().as_ref(),
                        (&raw const tid).cast::<CItemPointerData>().as_ref(),
                    );
                    tid.ip_posid = root_off;
                }
                (*out).hi = tid.ip_blkid.bi_hi;
                (*out).lo = tid.ip_blkid.bi_lo;
                (*out).offset = tid.ip_posid;
            }
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `td`, `ctx`, `tid`, and `out` must be valid pointers; `err` valid or null.
pub(crate) unsafe fn f2r_stage_open(
    td: *mut PgTupleDesc,
    ctx: *mut c_void,
    tid: *const c_void,
    oid: u32,
    out: *mut RootStageOpen,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: opens index `oid` with `NoLock` and reads trigger tuple metadata.
        unsafe {
            let td = &*td.cast::<pg::TriggerData>();
            let idx = pg::index_open(oid, sift_pg_base::abi::consts::NO_LOCK).cast::<HostRel>();
            (*out).idx = idx;
            (*out).spec = ptr::from_ref(&(*sift_f2_rel(idx)).spec).cast_mut().cast();
            (*out).tid = pack_tid(&*tid.cast::<CItemPointerData>());
            if !td.tg_newtuple.is_null() {
                let next_tid = &raw mut (*td.tg_newtuple).t_self;
                (*out).next_tid = next_tid.cast();
                (*out).next_id = pack_tid(&*next_tid.cast::<CItemPointerData>());
            }
            (*out).cmax = pg::HeapTupleHeaderGetCmax((*td.tg_trigtuple).t_data);
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    let status = super::write_status(unsafe { err.as_mut() }, res);
    if status == SiftStatus::Ok {
        // SAFETY: error context stack push after successful open.
        unsafe { (crate::host::bindings().crt.sift_errctx_push)(ctx.cast(), oid) };
    }
    status
}

/// # Safety
/// `rel` and `ctx` must be valid pointers.
pub(crate) unsafe fn f2r_stage_close(rel: *mut HostRel, ctx: *mut SiftErrCtx) {
    // SAFETY: closes index with `NoLock` and pops the error context pushed by `f2r_stage_open`.
    unsafe {
        pg::index_close(rel.cast(), sift_pg_base::abi::consts::NO_LOCK);
        (crate::host::bindings().crt.sift_errctx_pop)(ctx.cast());
    }
}

/// # Safety
/// `rel`, `stage`, and `out` must be valid pointers; `err` valid or null.
pub(crate) unsafe fn f2r_flush_delete(
    rel: *mut HostRel,
    stage: *mut SiftTxnStage,
    tid: u64,
    out: *mut RootFlushDelete,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: flushes a remapped delete and records current transaction/subtransaction IDs.
        unsafe {
            sift_cdi_flush_remapped_delete(rel.as_ref(), stage.cast::<sift_pg_table::types::CTxnStage>().as_mut(), tid);
            (*out).xid = pg::GetCurrentTransactionId();
            (*out).subid = pg::GetCurrentSubTransactionId();
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `td`, `idx`, `stage`, `out` and non-null executor pointers must be valid; `err` valid or null.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn f2r_stage_update(
    td: *mut PgTupleDesc,
    idx: *mut HostRel,
    stage: *mut SiftTxnStage,
    range: *mut c_void,
    cx: *mut HostMemCtx,
    info: *mut PgIndexInfo,
    estate: *mut PgExecutorState,
    slot: *mut HostSlot,
    pred: *mut c_void,
    tid: u64,
    queued: bool,
    direct: bool,
    kept: bool,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: constructs `SiftF2DiffEnv` on stack and stages the update via `sift_cdi_stage_update`.
        unsafe {
            let td = &*td.cast::<pg::TriggerData>();
            let env = CF2DiffEnv {
                range: range.cast(),
                heap: td.tg_relation,
                index: idx.cast(),
                f: sift_f2_rel(idx),
                direct,
                info: info.cast(),
                estate: estate.cast(),
                slot: slot.cast(),
                pred: pred.cast(),
                cx: cx.cast(),
            };
            *out = sift_cdi_stage_update(
                queued,
                ptr::from_ref(&env).cast::<SiftF2DiffEnv>().as_ref(),
                stage.cast::<sift_pg_table::types::CTxnStage>().as_mut(),
                td.tg_trigtuple.as_mut(),
                td.tg_newtuple.as_mut(),
                tid,
                kept,
            );
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `slot` may be null or valid; `cx` must be a valid `MemoryContext`.
pub(crate) unsafe fn f2r_reset_diff(slot: *mut HostSlot, cx: *mut HostMemCtx) {
    // SAFETY: clears optional tuple slot and resets `cx`.
    unsafe {
        if !slot.is_null() {
            pg::ExecClearTuple(slot.cast());
        }
        pg::MemoryContextReset(cx.cast());
    }
}

/// # Safety
/// `eb` must be valid or null. Never returns.
pub(crate) unsafe fn f2e_granule_raise(st: SiftStatus, eb: *const SiftErrBuf) -> ! {
    // SAFETY: raises either into the active scoped arena or via `sift_pg_raise_status`.
    unsafe {
        if sift_pg_col::gran::host::sift_r3_arena_scoped() {
            let scope = sift_util_scope_get();
            if !scope.is_null() && !(*scope).err.is_null() {
                let code = match st {
                    SiftStatus::ErrUnsupported => SIFT_ERR_UNSUPPORTED,
                    SiftStatus::ErrLimit => SIFT_ERR_LIMIT,
                    SiftStatus::ErrInvalidParam => SIFT_ERR_INVALID_PARAM,
                    _ => SIFT_ERR_CORRUPT,
                };
                let [msg_pre, _, hint_pre] =
                    if let Some(eb_ref) = eb.as_ref() { eb_ref.text_prefixes() } else { [&[][..], &[][..], &[][..]] };
                let hint: *const c_char = if code == SIFT_ERR_UNSUPPORTED || code == SIFT_ERR_LIMIT {
                    if !hint_pre.is_empty() { hint_pre.as_ptr().cast() } else { c"REINDEX the index.".as_ptr() }
                } else {
                    ptr::null()
                };
                let err = &mut *(*scope).err;
                *err = sift_pg_base::zero::FromZeros::new_zeroed();
                err.code = code;
                err.hint = hint;
                let msg_bytes = if !msg_pre.is_empty() {
                    sift_pg_base::guard::opt_slice(msg_pre.as_ptr().cast::<u8>(), msg_pre.len())
                } else {
                    b"granule codec error"
                };
                let n = msg_bytes.len().min(err.msg.len() - 1);
                err.msg[..n].copy_from_slice(&msg_bytes[..n]);
                err.msg[n] = 0;
                sift_util_scope_longjmp(scope);
            }
        }
        crate::f2::storage::abi::sift_pg_raise_status(ptr::null_mut(), st, eb);
    }
}

pub(crate) fn f2e_filter_note(tag: u8, handled: bool) {
    // SAFETY: increments backend thread-local `sift_cf_cc_stats`.
    unsafe { sift_cf_cc_stats_note(tag, handled) };
}

/// # Safety
/// `dst`, `data` (when `len > 0`), and `err` (or null) must be valid pointers.
pub(crate) unsafe fn f2e_append_chunk(
    dst: *mut u8,
    data: *const u8,
    len: usize,
    pad: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to `sift_f2d_gran_sb_append` and optional `sift_f2d_gran_sb_pad8`.
    unsafe {
        if len != 0 {
            let st = sift_pg_col::gran::host::sift_f2d_gran_sb_append(dst.cast(), data, len, err);
            if st != SiftStatus::Ok {
                return st;
            }
        }
        if pad { sift_pg_col::gran::host::sift_f2d_gran_sb_pad8(dst.cast(), err) } else { SiftStatus::Ok }
    }
}

/// # Safety
/// `dst`, `data`, and `err` (or null) must be valid pointers.
pub(crate) unsafe fn f2e_append_string(dst: *mut u8, data: *const u8, len: usize, err: *mut SiftErrBuf) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: calls PostgreSQL's `appendBinaryStringInfo`.
        unsafe { pg::appendBinaryStringInfo(dst.cast(), data.cast(), len as c_int) };
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `dst`, `data`, and `err` (or null) must be valid pointers.
pub(crate) unsafe fn f2e_append_part(dst: *mut u8, data: *const u8, len: usize, err: &mut SiftErrBuf) -> SiftStatus {
    // SAFETY: delegates to `sift_r3_part_buf_append` with a valid slice and error buffer.
    unsafe {
        let slice = sift_pg_base::guard::opt_slice(data, len);
        sift_pg_col::gran::host::sift_r3_part_buf_append(&mut *dst.cast(), slice, err)
    }
}

/// # Safety
/// `aux` may be null or valid; `auto_cap`, `explicit_cap`, `off_max` must be valid pointers.
pub(crate) unsafe fn f2e_skip_caps(
    aux: *mut SiftAuxBudget,
    auto_cap: *mut u64,
    explicit_cap: *mut u64,
    off_max: *mut u64,
) {
    // SAFETY: reads `skip_off_max` limit and computes auto/explicit skip caps.
    unsafe {
        let max_off = crate::c::sift_host_limit_get(c"skip_off_max".as_ptr(), SIFT_SKIP_MAX_OFF as i64) as u64;
        *off_max = max_off;
        let budget =
            if let Some(aux_ref) = aux.cast::<sift_f2_part::meta_aux_budget_wire_types::SiftAuxBudget>().as_ref() {
                sift_aux_skip_budget(Some(aux_ref))
            } else {
                u64::from(u32::MAX)
            };
        let agg_cap = max_off.min(SIFT_AUX_SKIP_AGG_CAP);
        let auto = budget.min(agg_cap);
        *auto_cap = auto;
        *explicit_cap = budget.max(SIFT_AUX_EXPLICIT_SKIP_CAP).min(agg_cap).max(auto);
    }
}
