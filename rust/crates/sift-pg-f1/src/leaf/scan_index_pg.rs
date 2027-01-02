//! Direct PostgreSQL scan, planner, and sort leaves ported from `postgres/exec/scan/index.c`.

use crate::amscan::ColScanOpaqueC;
use crate::build::pg::ops::{sift_rs_f1a1_cb, sift_rs_f1a1_cb_try};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};
use sift_abi::ffi::CSiftColDef;
use sift_abi::handles::SiftColPred;
use sift_abi::{
    HostColSource, HostIndexScan, HostMemCtx, HostRel, HostSlot, HostSnap, PgTupleDesc, SiftErrBuf, SiftStatus,
};
use sift_host::SiftError;
use sift_pg_base::abi::shared_types::{CCacheKind, SyncCacheKind};
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::pg_try_call;
use sift_pg_sys::pg::{
    ALLOCSET_DEFAULT_INITSIZE, ALLOCSET_DEFAULT_MAXSIZE, ALLOCSET_DEFAULT_MINSIZE, AllocSetContextCreateInternal,
    CurrentMemoryContext, Datum, INDEX_NULL_MASK, INDEX_SIZE_MASK, INT8OID, IndexScanDesc, IndexTupleData,
    Int8LessOperator, InvalidOid, MakeSingleTupleTableSlot, Oid, PlannerInfo, RangeTblEntry, RelOptInfo, Relation,
    ScanKeyData, SnapshotType, TTSOpsMinimalTuple, TTSOpsVirtual, TUPLESORT_NONE, TupleDesc, TupleDescAttr,
    TupleDescInitEntry, TupleTableSlot, Tuplesortstate, cpu_index_tuple_cost, cpu_operator_cost, cpu_tuple_cost,
    cstring_to_text_with_len, datumCopy, index_form_tuple as pg_index_form_tuple, palloc0,
    pgstat_count_index_scan as pg_count_index_scan, seq_page_cost, set_rel_pathlist_hook, set_rel_pathlist_hook_type,
    slot_getsomeattrs, tuple_desc, tuplesort_begin_heap, tuplesort_gettupleslot, tuplesort_puttupleslot, work_mem,
};
use sift_pg_sys::version::{RelInfoCallback, RelInfoHookFn, index_scan_count_search, install_rel_info_hook};

#[unsafe(no_mangle)]
pub static mut sift_enable_col_scan: bool = true;

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static mut sift_col_key_sorts: i64 = 0;

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static mut sift_test_no_log_hide: bool = false;

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static mut sift_test_col_log_hidden_count: u64 = 0;

static mut PREV_PATHLIST_HOOK: set_rel_pathlist_hook_type = None;
static mut PREV_REL_INFO_HOOK: RelInfoHookFn = None;

#[repr(C)]
struct ColKeysC {
    defs: *const CSiftColDef,
    ndefs: c_int,
    first: *const c_int,
    idesc: TupleDesc,
    recheck: bool,
}

unsafe extern "C" {
    static sift_enable_agg: AtomicBool;
    static sift_catalog_state: c_int;
    #[cfg(feature = "testing")]
    static sift_test_col_gorder_noskip: bool;
    #[cfg(feature = "testing")]
    static mut sift_col_gdead_stat: [u64; 3];
    #[cfg(feature = "testing")]
    static sift_test_build_gate: bool;
    fn sift_col_ioss_take(index: Relation, ordered: *mut bool, ordpair: *mut bool, want: *mut *mut c_void) -> bool;
}

const SIFT_CATALOG_UNKNOWN: c_int = 0;
const INT8_GREATER_OPERATOR: Oid = 413;
#[cfg(feature = "testing")]
const SIFT_TEST_PHASE_COL_BUILD_WRITE: i32 = 3;

pub(super) unsafe fn f1a1_cb_call(id: u32, a: *mut c_void, b: *mut c_void) -> u64 {
    let mut out = 0u64;
    let mut eb = SiftErrBuf::default();
    let st = sift_rs_f1a1_cb_try(
        id,
        // SAFETY: forwarded from PostgreSQL planner/read-stream callback.
        unsafe { PgRef::from_raw(a) },
        // SAFETY: forwarded from PostgreSQL planner/read-stream callback.
        unsafe { PgRef::from_raw(b) },
        None,
        None,
        0,
        Some(&mut out),
        &mut eb,
    );
    if st != SiftStatus::Ok {
        // SAFETY: raises PostgreSQL `ereport` from the non-OK error buffer.
        unsafe { sift_pg_base::pg::externs::sift_pg_raise_status(ptr::null_mut(), st, &eb) };
    }
    out
}

unsafe extern "C" fn f1a1_gbuf_oldest(_ctx: *mut c_void) -> u64 {
    sift_rs_f1a1_cb(0, None, None, None, None, 0)
}

unsafe extern "C" fn f1a1_gbuf_evict(_ctx: *mut c_void) -> bool {
    sift_rs_f1a1_cb(2, None, None, None, None, 0) != 0
}

static F1A1_GBUF_KIND: SyncCacheKind = SyncCacheKind(CCacheKind {
    name: c"agg_cursors".as_ptr(),
    oldest: Some(f1a1_gbuf_oldest),
    evict_one: Some(f1a1_gbuf_evict),
    evict_all: None,
    counts: ptr::null_mut(),
    bytes: None,
    ctx: ptr::null_mut(),
});

struct ColScanRelInfoHook;

impl RelInfoCallback for ColScanRelInfoHook {
    fn prev() -> RelInfoHookFn {
        // SAFETY: installed once during backend startup on the single PostgreSQL backend thread.
        unsafe { PREV_REL_INFO_HOOK }
    }

    fn on_rel(root: Option<&PlannerInfo>, rel: Option<&RelOptInfo>) {
        let root_p = root.map_or(ptr::null_mut(), |r| ptr::from_ref(r).cast_mut().cast());
        let rel_p = rel.map_or(ptr::null_mut(), |r| ptr::from_ref(r).cast_mut().cast());
        // SAFETY: `root_p` and `rel_p` come directly from PostgreSQL's planner hook.
        unsafe {
            let _ = f1a1_cb_call(1, root_p, rel_p);
        }
    }
}

unsafe extern "C-unwind" fn f1a1_set_rel_pathlist(
    root: *mut PlannerInfo,
    rel: *mut RelOptInfo,
    rti: u32,
    rte: *mut RangeTblEntry,
) {
    // SAFETY: single-threaded PostgreSQL backend hook chain.
    unsafe {
        if let Some(prev) = PREV_PATHLIST_HOOK {
            prev(root, rel, rti, rte);
        }
        if (&raw const sift_enable_col_scan).read() {
            let _ = f1a1_cb_call(13, root.cast(), rel.cast());
        }
    }
}

pub(crate) fn scan_cache_register() {
    // SAFETY: `F1A1_GBUF_KIND` is a `'static` cache descriptor.
    unsafe {
        crate::host::sift_cache_register(&F1A1_GBUF_KIND.0);
    }
}

pub(crate) fn col_scan_install() {
    // SAFETY: installed once on the single PostgreSQL backend thread.
    unsafe {
        PREV_REL_INFO_HOOK = install_rel_info_hook::<ColScanRelInfoHook>();
        PREV_PATHLIST_HOOK = set_rel_pathlist_hook;
        set_rel_pathlist_hook = Some(f1a1_set_rel_pathlist);
    }
}

pub(crate) fn scan_phase_visit() {
    #[cfg(feature = "testing")]
    {
        use core::ffi::CStr;
        use std::sync::OnceLock;
        static ID: OnceLock<usize> = OnceLock::new();
        let id = *ID.get_or_init(|| {
            let phases = sift_pg_base::pg::bounds::phases();
            let resources = sift_pg_base::pg::bounds::resources();
            resources
                .iter()
                .enumerate()
                .find_map(|(i, res)| {
                    let rid = res.id.get().map(CStr::to_bytes)?;
                    let p = phases.get(res.phase as usize)?.id.get().map(CStr::to_bytes)?;
                    (p == b"col.ordered.spill" && rid == b"ord_spill.visits").then_some(i)
                })
                .unwrap_or(usize::MAX)
        });
        if id < 4096 {
            // SAFETY: single-backend visit counter array.
            unsafe {
                sift_pg_base::pg::bounds::sift_backend_visits[id] =
                    sift_pg_base::pg::bounds::sift_backend_visits[id].wrapping_add(1);
            }
        }
    }
}

pub(crate) fn col_am_oid() -> Result<(u64, f64, f64, f64, f64, bool, bool, u32), SiftError> {
    // SAFETY: reads PostgreSQL planner GUCs and catalog state on the backend thread.
    unsafe {
        let wm = work_mem as i64 as u64;
        let spc = seq_page_cost;
        let ctc = cpu_tuple_cost;
        let citc = cpu_index_tuple_cost;
        let coc = cpu_operator_cost;
        let en_scan = (&raw const sift_enable_col_scan).read();
        let en_agg = sift_enable_agg.load(Ordering::Relaxed);
        let oid = if sift_catalog_state != SIFT_CATALOG_UNKNOWN {
            sift_pg_col::am::index_api::sift_col_am_oid()
        } else {
            pg_try_call(|| sift_pg_col::am::index_api::sift_col_am_oid())?
        };
        Ok((wm, spc, ctc, citc, coc, en_scan, en_agg, oid))
    }
}

pub(crate) fn no_skip() -> bool {
    #[cfg(feature = "testing")]
    // SAFETY: single-backend testing GUC flag.
    unsafe {
        return sift_test_col_gorder_noskip;
    }
    #[cfg(not(feature = "testing"))]
    false
}

pub(crate) fn count_dead(value: u64) -> bool {
    #[cfg(feature = "testing")]
    // SAFETY: single-backend testing counter.
    unsafe {
        sift_col_gdead_stat[2] = sift_col_gdead_stat[2].wrapping_add(value);
    }
    #[cfg(not(feature = "testing"))]
    let _ = value;
    false
}

pub(crate) fn no_hide() -> bool {
    #[cfg(feature = "testing")]
    // SAFETY: single-backend testing GUC flag.
    unsafe {
        return (&raw const sift_test_no_log_hide).read();
    }
    #[cfg(not(feature = "testing"))]
    false
}

pub(crate) fn count_hidden() -> bool {
    #[cfg(feature = "testing")]
    // SAFETY: single-backend testing counter.
    unsafe {
        sift_test_col_log_hidden_count = sift_test_col_log_hidden_count.wrapping_add(1);
    }
    false
}

pub(crate) fn count_sorts() -> bool {
    #[cfg(feature = "testing")]
    // SAFETY: single-backend testing counter.
    unsafe {
        sift_col_key_sorts = sift_col_key_sorts.wrapping_add(1);
    }
    false
}

pub(crate) fn invalidate(idx: &HostRel) -> Result<bool, SiftError> {
    #[cfg(feature = "testing")]
    // SAFETY: `idx` is a live PostgreSQL relation handle.
    unsafe {
        pg_try_call(|| sift_pg_col::pg_prim::sift_col_test_inval(idx))?;
    }
    #[cfg(not(feature = "testing"))]
    let _ = idx;
    Ok(false)
}

pub(crate) fn wait_phase(phase: i32) -> Result<bool, SiftError> {
    #[cfg(feature = "testing")]
    // SAFETY: testing build-gate and phase wait hooks on the backend thread.
    unsafe {
        pg_try_call(|| {
            if (&raw const sift_test_build_gate).read() && phase == SIFT_TEST_PHASE_COL_BUILD_WRITE {
                sift_pg_bm25::pg_am::sift_test_wait(8);
            }
            sift_pg_base::pg::externs::sift_test_phase_wait_id(phase);
        })?;
    }
    #[cfg(not(feature = "testing"))]
    let _ = phase;
    Ok(false)
}

pub(crate) unsafe fn scan_begin(ptr: *mut c_void, nkeys: i32, norderbys: i32) -> Result<*mut HostIndexScan, SiftError> {
    // SAFETY: `ptr` is a valid PostgreSQL `Relation` handle passed by `ambeginscan`.
    unsafe {
        pg_try_call(|| {
            let idx: Relation = ptr.cast();
            let so = palloc0(size_of::<ColScanOpaqueC>()).cast::<ColScanOpaqueC>();
            let sc = sift_pg_sys::pg::RelationGetIndexScan(idx, nkeys, norderbys);
            (*so).hdr_ops = (&raw const crate::leaf::ops_vtables::sift_col_f1_ops).cast();
            let cxt = AllocSetContextCreateInternal(
                CurrentMemoryContext,
                c"sift_col scan".as_ptr(),
                ALLOCSET_DEFAULT_MINSIZE as usize,
                ALLOCSET_DEFAULT_INITSIZE as usize,
                ALLOCSET_DEFAULT_MAXSIZE as usize,
            );
            let scx = AllocSetContextCreateInternal(
                CurrentMemoryContext,
                c"sift_col scan source".as_ptr(),
                ALLOCSET_DEFAULT_MINSIZE as usize,
                ALLOCSET_DEFAULT_INITSIZE as usize,
                ALLOCSET_DEFAULT_MAXSIZE as usize,
            );
            let batch = AllocSetContextCreateInternal(
                cxt,
                c"sift_col scan batch".as_ptr(),
                ALLOCSET_DEFAULT_MINSIZE as usize,
                ALLOCSET_DEFAULT_INITSIZE as usize,
                ALLOCSET_DEFAULT_MAXSIZE as usize,
            );
            (*so).cxt = cxt.cast();
            (*so).scx = scx.cast();
            (*so).batch = batch.cast();
            (*sc).opaque = so.cast();
            (*sc).xs_itupdesc = (*idx).rd_att;
            (*so).project = sift_col_ioss_take(idx, &mut (*so).ordered, &mut (*so).ordpair, &mut (*so).want);
            sc.cast()
        })
    }
}

pub(crate) fn scan_fields(
    scan: &HostIndexScan,
) -> (*mut c_void, *mut HostRel, *mut HostSnap, *mut PgTupleDesc, *mut ScanKeyData, i32, bool, bool) {
    // SAFETY: `scan` is a live `IndexScanDesc`.
    unsafe {
        let sc: IndexScanDesc = ptr::from_ref(scan).cast_mut().cast();
        let snap = (*sc).xs_snapshot;
        let mvcc = !snap.is_null() && (*snap).snapshot_type == SnapshotType::SNAPSHOT_MVCC;
        (
            (*sc).opaque,
            (*sc).indexRelation.cast(),
            snap.cast(),
            (*sc).xs_itupdesc.cast(),
            (*sc).keyData,
            (*sc).numberOfKeys,
            (*sc).xs_want_itup,
            mvcc,
        )
    }
}

pub(crate) unsafe fn scan_keys(scan: *mut HostIndexScan, keys: *mut c_void) {
    // SAFETY: caller passes a valid `IndexScanDesc` and `keyData` source matching `numberOfKeys`.
    unsafe {
        let sc: IndexScanDesc = scan.cast();
        if !keys.is_null() && (*sc).numberOfKeys > 0 {
            ptr::copy_nonoverlapping(keys.cast::<ScanKeyData>(), (*sc).keyData, (*sc).numberOfKeys as usize);
        }
    }
}

pub(crate) fn scan_tuple(
    scan: &HostIndexScan,
    blk: u32,
    tid: u32,
    flag: bool,
    want_itup: bool,
    itup_ptr: Option<&mut IndexTupleData>,
) {
    // SAFETY: `scan` is a live `IndexScanDesc` owned by the current scan.
    unsafe {
        let sc: IndexScanDesc = ptr::from_ref(scan).cast_mut().cast();
        (*sc).xs_heaptid.ip_blkid.bi_hi = (blk >> 16) as u16;
        (*sc).xs_heaptid.ip_blkid.bi_lo = (blk & 0xFFFF) as u16;
        (*sc).xs_heaptid.ip_posid = tid as u16;
        (*sc).xs_recheck = flag;
        if want_itup && let Some(itup) = itup_ptr {
            itup.t_tid = (*sc).xs_heaptid;
            (*sc).xs_itup = ptr::from_mut(itup);
        }
    }
}

pub(crate) unsafe fn index_form_tuple(
    desc: *const PgTupleDesc,
    vals: *const u64,
    nulls: *const bool,
) -> Result<(*mut IndexTupleData, u64, u64), SiftError> {
    // SAFETY: caller passes a valid `TupleDesc` and arrays matching `desc->natts`.
    unsafe {
        pg_try_call(|| {
            let t = pg_index_form_tuple(desc.cast_mut().cast(), vals.cast_mut().cast(), nulls.cast_mut());
            let info = (*t).t_info;
            let data_off = if (info & INDEX_NULL_MASK as u16) == 0 {
                const { size_of::<IndexTupleData>().next_multiple_of(8) }
            } else {
                // `IndexInfoFindDataOffset` stores MAXALIGN(sizeof(IndexTupleData) + sizeof(IndexAttributeBitMapData))
                // directly in the `t_info` offset? No: `IndexInfoFindDataOffset` computes:
                // `(t_info & INDEX_NULL_MASK) == 0 ? MAXALIGN(sizeof(IndexTupleData)) : MAXALIGN(sizeof(IndexTupleData) + sizeof(IndexAttributeBitMapData))`.
                // `INDEX_MAX_KEYS` is 32 -> bitmap is 4 bytes -> sizeof(IndexTupleData) (8) + 4 = 12 -> MAXALIGN(12) = 16.
                const { (size_of::<IndexTupleData>() + 4).next_multiple_of(8) }
            };
            let size = u64::from(info & INDEX_SIZE_MASK as u16);
            (t, data_off as u64, size)
        })
    }
}

pub(crate) fn att_align_nominal(desc: &PgTupleDesc, att_idx: i32, align_off: u64) -> (u32, i32, bool, u64) {
    // SAFETY: `desc` is a valid `TupleDesc` and `att_idx` is in bounds for its attributes.
    unsafe {
        let a = TupleDescAttr(ptr::from_ref(desc).cast_mut().cast(), att_idx as usize);
        let align = match (*a).attalign as u8 {
            b'i' => 4u64,
            b'c' => 1u64,
            b'd' => 8u64,
            b's' => 2u64,
            _ => 8u64,
        };
        let aligned = (align_off + (align - 1)) & !(align - 1);
        ((*a).atttypid, i32::from((*a).attlen), (*a).attbyval, aligned)
    }
}

pub(crate) fn sk_argument(scan: &HostIndexScan, num: i32) -> (i32, i32, i32, u64) {
    // SAFETY: `scan` is a live `IndexScanDesc` and `num` is within `0..numberOfKeys`.
    unsafe {
        let sc: IndexScanDesc = ptr::from_ref(scan).cast_mut().cast();
        let sk = &*(*sc).keyData.add(num as usize);
        (i32::from(sk.sk_attno), i32::from(sk.sk_strategy), sk.sk_flags, sk.sk_argument as u64)
    }
}

pub(crate) unsafe fn scan_preds(
    ptr: *mut CSiftColDef,
    ncols: i32,
    ptr2: *mut i32,
    idx: *mut HostRel,
    scan: *mut HostIndexScan,
    ptr3: *mut SiftColPred,
) -> Result<(bool, bool), SiftError> {
    // SAFETY: caller passes valid column defs, relation, scan, and predicate output buffer.
    unsafe {
        pg_try_call(|| {
            let mut ck = ColKeysC {
                defs: ptr,
                ndefs: ncols,
                first: ptr2,
                idesc: (*idx.cast::<sift_pg_sys::pg::RelationData>()).rd_att,
                recheck: false,
            };
            let ok = sift_pg_col::am::index_api::scan_preds(scan, ptr::from_mut(&mut ck).cast(), ptr3.cast());
            (ok, ck.recheck)
        })
    }
}

pub(crate) fn pgstat_count_index_scan(
    idx: &HostRel,
    ptr: &mut HostColSource,
    scan: &HostIndexScan,
) -> Result<(), SiftError> {
    // SAFETY: `idx`, `ptr`, and `scan` are live PostgreSQL/Sift scan objects.
    unsafe {
        pg_try_call(|| {
            pg_count_index_scan(idx.as_ptr().cast());
            crate::maint::maintenance_exports::sift_col_scan_note(
                idx,
                &mut *ptr::from_mut(ptr).cast::<crate::abi::src::SiftColSourceC>(),
            );
            index_scan_count_search(ptr::from_ref(scan).cast_mut().cast());
        })
    }
}

pub(crate) fn int_key(ki: u32, rg: u64) -> Result<i64, SiftError> {
    let v = match ki {
        sift_abi::pg::BOOLOID => i64::from((rg & 0xFF) != 0),
        sift_abi::pg::INT2OID => i64::from(rg as i16),
        sift_abi::pg::INT4OID | sift_abi::pg::DATEOID => i64::from(rg as i32),
        _ => rg as i64,
    };
    Ok(v)
}

pub(crate) unsafe fn f4_datum(
    rg: u64,
    flag: bool,
    value: f64,
    flag2: bool,
    rt: *const c_char,
    slen: u32,
    byval: bool,
    attlen: i32,
) -> Result<u64, SiftError> {
    // SAFETY: `rt` (when `flag2`) or `rg` (when copying datum) is valid per caller contract.
    unsafe {
        pg_try_call(|| {
            if flag {
                sift_pg_base::pg::float4::datum(value) as u64
            } else if flag2 {
                cstring_to_text_with_len(rt, slen as c_int).addr() as u64
            } else {
                datumCopy(rg as Datum, byval, c_int::from(attlen as i16)) as u64
            }
        })
    }
}

pub(crate) fn ord_sort_create(
    desc: bool,
    pair: bool,
    cxt: &HostMemCtx,
    mem_kb: u64,
) -> Result<(*mut HostSlot, *mut HostSlot, *mut Tuplesortstate), SiftError> {
    // SAFETY: `cxt` is a live PostgreSQL memory context.
    unsafe {
        pg_try_call(|| {
            let td = tuple_desc(3, |d| {
                for i in 1..=3 {
                    TupleDescInitEntry(d, i, c"c".as_ptr(), INT8OID, -1, 0);
                }
            });
            let mut att: [i16; 3] = [1, 2, 3];
            let opid = if desc { INT8_GREATER_OPERATOR } else { Int8LessOperator };
            let mut ops: [Oid; 3] = [opid, opid, opid];
            let mut coll: [Oid; 3] = [InvalidOid, InvalidOid, InvalidOid];
            let mut nf: [bool; 3] = [desc, desc, desc];
            let sk = usize::from(!pair);
            let old = CurrentMemoryContext;
            CurrentMemoryContext = cxt.as_ptr().cast();
            let sput = MakeSingleTupleTableSlot(td, &raw const TTSOpsVirtual);
            let sget = MakeSingleTupleTableSlot(td, &raw const TTSOpsMinimalTuple);
            let sort = tuplesort_begin_heap(
                td,
                (3 - sk) as c_int,
                att.as_mut_ptr().add(sk),
                ops.as_mut_ptr().add(sk),
                coll.as_mut_ptr().add(sk),
                nf.as_mut_ptr().add(sk),
                mem_kb as c_int,
                ptr::null_mut(),
                TUPLESORT_NONE as c_int,
            );
            CurrentMemoryContext = old;
            (sput.cast(), sget.cast(), sort)
        })
    }
}

pub(crate) fn ord_sort_put(
    sput: &HostSlot,
    num: i64,
    num2: i64,
    tid: u64,
    knull: bool,
    sort: &mut Tuplesortstate,
) -> Result<(), SiftError> {
    // SAFETY: `sput` is a 3-column virtual slot and `sort` is an open `Tuplesortstate`.
    unsafe {
        pg_try_call(|| {
            let sl: *mut TupleTableSlot = ptr::from_ref(sput).cast_mut().cast();
            sift_pg_sys::pg::ExecClearTuple(sl);
            let vals = (*sl).tts_values;
            let nulls = (*sl).tts_isnull;
            *vals.add(0) = num as Datum;
            *vals.add(1) = num2 as Datum;
            *vals.add(2) = tid as Datum;
            *nulls.add(0) = false;
            *nulls.add(1) = knull;
            *nulls.add(2) = false;
            sift_pg_sys::pg::ExecStoreVirtualTuple(sl);
            tuplesort_puttupleslot(sort, sl);
        })
    }
}

pub(crate) fn ord_sort_next(
    sget: &HostSlot,
    sort: &mut Tuplesortstate,
) -> Result<(bool, i64, bool, i64, u64), SiftError> {
    // SAFETY: `sget` is a 3-column minimal tuple slot and `sort` is a sorted `Tuplesortstate`.
    unsafe {
        pg_try_call(|| {
            let sl: *mut TupleTableSlot = ptr::from_ref(sget).cast_mut().cast();
            let ok = tuplesort_gettupleslot(sort, true, false, sl, ptr::null_mut());
            if !ok {
                return (false, 0, false, 0, 0);
            }
            slot_getsomeattrs(sl, (*(*sl).tts_tupleDescriptor).natts);
            let vals = (*sl).tts_values;
            let nulls = (*sl).tts_isnull;
            let num = *vals.add(0) as i64;
            let is_null = *nulls.add(1);
            let num2 = if is_null { 0 } else { *vals.add(1) as i64 };
            let val = *vals.add(2) as u64;
            (true, num, is_null, num2, val)
        })
    }
}
