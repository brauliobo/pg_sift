use crate::host;
use crate::leaf::ops_vtables::sift_maint_col_ops;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::ffi::{CSiftColDef, CSiftExtent};
use sift_abi::handles::{SiftDirSnapshot, SiftMergePolicy, SiftMetaPageData, SiftSegEntry};
use sift_abi::{HostMaintOps, HostMemCtx, HostRel, HostWriteTarget, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::{McxtOps, RelFields};
use sift_pg_base::sys as pg_sys;
use sift_pg_sys::pg::{self, ErrorContextCallback, IndexBulkDeleteResult, IndexVacuumInfo};

const SIFT_WK_COL_TRACK: u32 = 4;
const MK_TRACK_SEAL: u32 = 9;
const ENQ_COALESCED: u32 = 1;
const ENQ_UNAVAILABLE: u32 = 5;
const SIFT_STAT_MAINT_ASKS: u32 = 12;
const SIFT_TEST_PHASE_COL_FILL: c_int = 5;
const SIFT_TEST_PHASE_COL_DELETE: c_int = 45;
#[cfg(feature = "testing")]
const MERGE_PANIC_MSG: &core::ffi::CStr = c"sift test: the merge stops before the segments replace the old ones";

#[repr(C)]
struct CMaintReq {
    db: u32,
    rel: u32,
    kind: u32,
    tier: c_int,
    generation: u64,
    _extra: [u64; 2],
}

#[repr(C)]
struct SiftMergePolicyC {
    tier_base: u64,
    fanin: c_int,
    mostly_dead: Option<unsafe extern "C" fn(*mut HostRel, *const SiftSegEntry) -> bool>,
    dead_pct: c_int,
    max_merge_bytes: u64,
    subtier_ratio: bool,
}

#[repr(C)]
struct R3RootsCtx {
    index: *mut HostRel,
    heap: *mut HostRel,
    found: bool,
}

#[repr(C)]
struct R3HeapDead {
    scan: *mut pg::IndexFetchTableData,
    slot: *mut pg::TupleTableSlot,
    nblocks: u32,
}

unsafe extern "C" {
    static autovacuum_vac_thresh: c_int;
    static autovacuum_vac_scale: f64;
    fn JsonbExtractScalar(jbc: *mut pg::JsonbContainer, res: *mut pg::JsonbValue) -> bool;
    fn sift_run_in_subxact(
        cb: unsafe extern "C" fn(*mut c_void),
        arg: *mut c_void,
        cx: *mut HostMemCtx,
        name: *const c_char,
        flags: c_int,
    ) -> *mut pg::ErrorData;
    #[cfg(feature = "testing")]
    static sift_test_col_merge_workers: c_int;
    #[cfg(feature = "testing")]
    static sift_test_col_merge_panic: bool;
    #[cfg(feature = "testing")]
    static sift_test_col_rollup_panic_armed: bool;
    #[cfg(feature = "testing")]
    static sift_test_col_merge_error: c_int;
    #[cfg(feature = "testing")]
    static sift_test_col_refresh_sleep_ms: c_int;
    #[cfg(feature = "testing")]
    static sift_test_col_refresh_sleep_armed: c_int;
    #[cfg(feature = "testing")]
    static sift_test_drop_gate: bool;
    #[cfg(feature = "testing")]
    static sift_test_mutant: c_int;
}

thread_local! {
    static MADE_RING: core::cell::Cell<u32> = const { core::cell::Cell::new(0) };
}

extern "C" fn made_ring_slot() -> u32 {
    let slot = MADE_RING.get();
    MADE_RING.set(slot.wrapping_add(1));
    slot & 7
}

#[inline]
fn col_ops_ref() -> &'static HostMaintOps {
    // SAFETY: `sift_maint_col_ops` is the static Format 1 maintenance ops vtable.
    unsafe { &*(&raw const sift_maint_col_ops).cast::<HostMaintOps>() }
}

fn full_xid_from_allowable_at(next: u64, xid: u32) -> u64 {
    if xid < 3 {
        return u64::from(xid);
    }
    let next_xid = next as u32;
    let mut epoch = next >> 32;
    if xid > next_xid {
        epoch = epoch.wrapping_sub(1);
    }
    (epoch << 32) | u64::from(xid)
}

unsafe extern "C" fn worker_step_cb(idx: u32, _start: i64, lock: bool) -> c_int {
    let mut out: c_int = 0;
    // SAFETY: called by `sift_maint_worker_stay` inside a PG backend.
    unsafe {
        sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || {
            sift_pg_base::guard::call_host(|eb| crate::maint::ops::sift_rs_maint_worker_step(idx, lock, &mut out, eb))
        });
    }
    out
}

unsafe extern "C" fn net_write_cb(idx: *mut HostRel, wt: *mut HostWriteTarget, arg: *mut c_void) {
    // SAFETY: called by `bm25_run_step` with live relation, write target, and step context.
    unsafe {
        crate::leaf::maintenance_callbacks::sift_rs_b2_cb_void(
            1,
            PgRef::from_raw(idx.cast()),
            PgRef::from_raw(wt.cast()),
            PgRef::from_raw(arg),
            0,
            0,
        );
    }
}

unsafe extern "C" fn mrg_mostly_dead(idx: *mut HostRel, e: *const SiftSegEntry) -> bool {
    // SAFETY: called by `sift_merge_pick*` with live index and segment entry.
    unsafe {
        crate::leaf::maintenance_callbacks::sift_rs_b2_cb_u64(
            0,
            PgRef::from_raw(idx.cast()),
            PgRef::from_raw(e.cast_mut().cast()),
            0,
            0,
            None,
        ) != 0
    }
}

unsafe extern "C" fn reads_wbuf_due(idx: *mut c_void) -> bool {
    // SAFETY: called by `sift_reads_flush` with live index.
    unsafe { crate::leaf::maintenance_callbacks::sift_rs_b2_cb_u64(1, PgRef::from_raw(idx), None, 0, 0, None) != 0 }
}

unsafe extern "C" fn reads_fold_due(idx: *mut c_void) -> bool {
    // SAFETY: called by `sift_reads_flush` with live index.
    unsafe { crate::leaf::maintenance_callbacks::sift_rs_b2_cb_u64(2, PgRef::from_raw(idx), None, 0, 0, None) != 0 }
}

unsafe extern "C" fn heap_dead_cb(tid: *const pg::ItemPointerData, arg: *mut c_void) -> bool {
    // SAFETY: called by tombstone bulkdelete with valid `tid` and `R3HeapDead` context.
    unsafe {
        let h = &*arg.cast::<R3HeapDead>();
        let mut t = *tid;
        let blk = (u32::from(t.ip_blkid.bi_hi) << 16) | u32::from(t.ip_blkid.bi_lo);
        if blk >= h.nblocks {
            return true;
        }
        let mut ag = false;
        let mut ad = false;
        let _ = pg::table_index_fetch_tuple(h.scan, &mut t, &raw mut pg::SnapshotAnyData, h.slot, &mut ag, &mut ad);
        ad
    }
}

unsafe extern "C" fn str_root_cb(arg: *mut c_void) {
    // SAFETY: called inside `sift_run_in_subxact` with valid `R3RootsCtx`.
    unsafe {
        let c = &mut *arg.cast::<R3RootsCtx>();
        let info = pg::BuildIndexInfo(c.index.cast());
        let es = pg::CreateExecutorState();
        let sl = pg::table_slot_create(c.heap.cast(), ptr::null_mut());
        let sc = pg::table_beginscan(c.heap.cast(), &raw mut pg::SnapshotAnyData, 0, ptr::null_mut());
        let mut mt = core::mem::MaybeUninit::<crate::abi::bm::SiftMemTrackerC>::uninit();
        let budget = host::sift_mem_budget_bytes(sift_pg_base::pg::BudgetKind::MAINT_MEM.as_raw(), 1, 1);
        host::sift_mem_init_sub(
            &mut mt,
            c"col_roots_verify",
            sift_pg_base::pg::externs::CurrentMemoryContext,
            false,
            budget,
        );
        let mt_ptr = mt.as_mut_ptr();
        let ecxt = if (*es).es_per_tuple_exprcontext.is_null() {
            pg::MakePerTupleExprContext(es)
        } else {
            (*es).es_per_tuple_exprcontext
        };
        (*ecxt).ecxt_scantuple = sl;
        let mut found = false;
        let mut n = 0u64;
        while !found && pg::table_scan_getnextslot(sc, pg::ScanDirection::ForwardScanDirection, sl) {
            let mut vals = [0usize; 32];
            let mut nulls = [false; 32];
            n = n.wrapping_add(1);
            if (n & 255) == 0 {
                #[cfg(feature = "testing")]
                host::sift_mem_assert_within(mt_ptr.cast());
                #[cfg(not(feature = "testing"))]
                let _ = mt_ptr;
            }
            if (n & 1023) == 0 {
                pg::vacuum_delay();
            }
            pg::FormIndexDatum(info, sl, es, vals.as_mut_ptr(), nulls.as_mut_ptr());
            let natts = (*info).ii_NumIndexAttrs as usize;
            let idx_ref = &*c.index;
            for i in 0..natts {
                if found {
                    break;
                }
                if idx_ref.column(i).is_some_and(|col| col.type_id == sift_abi::pg::JSONBOID) && !nulls[i] {
                    found =
                        sift_pg_base::pg::mcxt::McxtRef::from_raw((*ecxt).ecxt_per_tuple_memory.cast()).switch(|| {
                            let jb = pg::pg_detoast_datum(vals[i] as *mut pg::varlena).cast::<pg::Jsonb>();
                            let mut v = core::mem::MaybeUninit::<pg::JsonbValue>::uninit();
                            JsonbExtractScalar(&raw mut (*jb).root, v.as_mut_ptr())
                                && (*v.as_ptr()).type_ == pg::jbvType(1)
                        });
                }
            }
            pg::MemoryContextReset((*ecxt).ecxt_per_tuple_memory);
        }
        pg::table_endscan(sc);
        pg::ExecDropSingleTupleTableSlot(sl);
        pg::FreeExecutorState(es);
        c.found = found;
    }
}

fn col_merge_policy(idx: &HostRel) -> SiftMergePolicyC {
    let wbl = sift_pg_col::am::relation_access::sift_col_options_c(idx).write_buffer_limit;
    SiftMergePolicyC {
        tier_base: (wbl as u64) * 1024,
        fanin: crate::consts::SIFT_MERGE_FANIN as c_int,
        mostly_dead: Some(mrg_mostly_dead),
        dead_pct: 0,
        max_merge_bytes: 0,
        subtier_ratio: false,
    }
}

pub(crate) fn wal_snapshot_conflict(ptr: &HostRel, newest: u64) -> Result<u64, SiftError> {
    // SAFETY: `ptr` is an open relation; calls PG ReadNextFullTransactionId and conflict check.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let next = pg::ReadNextFullTransactionId().value;
            let fxid = full_xid_from_allowable_at(next, newest as u32);
            u64::from(host::sift_wal_snapshot_conflict(ptr.as_ptr(), u32::MAX, fxid))
        })
    }
}

pub(crate) unsafe fn maint_promote_n(
    ps: *mut HostRel,
    value: u64,
    value2: u64,
    ptr: *const SiftSegEntry,
    num: i64,
    pages: *mut CSiftExtent,
    npages: i64,
    num2: i64,
    value3: u64,
) -> Result<(), SiftError> {
    // SAFETY: caller passes an open relation and valid segment/extent arrays.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            host::sift_maint_promote_n(
                ps,
                value,
                value2 as u32,
                ptr.cast(),
                num as c_int,
                pages.cast(),
                npages as c_int,
                c"promoted a sealed column segment of".as_ptr(),
                num2,
                value3 as i64,
            );
        })
    }
}

pub(crate) unsafe fn maint_inputs_read(
    ptr: *mut c_void,
    ptr2: *const c_void,
    num: i64,
) -> Result<(u64, *mut c_void, *mut c_void, i64), SiftError> {
    // SAFETY: caller passes an open relation and `num` segment entries.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let segs_ptr: *const sift_pg_base::abi::engine::CSiftSegEntry = ptr2.cast();
            let segs = sift_pg_base::guard::opt_slice(segs_ptr, num.max(0) as usize);
            let mi = host::sift_maint_inputs(&*ptr.cast::<HostRel>(), segs);
            (mi.bytes, mi.gens.cast(), mi.release.cast(), i64::from(mi.nrelease))
        })
    }
}

pub(crate) fn maint_request_worker(ptr: &HostRel, work_kind: i64) -> Result<u64, SiftError> {
    // SAFETY: `ptr` is an open index relation.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| u64::from(host::sift_maint_request_worker(ptr.as_ptr(), work_kind as u32)))
    }
}

pub(crate) fn maint_register_worker(ptr: &HostRel, num: i64) -> Result<u64, SiftError> {
    // SAFETY: `ptr` is an open index relation.
    unsafe { sift_pg_base::pg::pg_try_call(|| u64::from(host::sift_maint_register_worker(Some(ptr), num as u32))) }
}

pub(crate) fn maint_worker_connect(value: u64, errctx: &mut ErrorContextCallback) -> Result<u64, SiftError> {
    // SAFETY: `errctx` is a valid ErrorContextCallback; `MaybeUninit<T>` has identical layout to `T`.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let slot = ptr::from_mut(errctx).cast::<core::mem::MaybeUninit<ErrorContextCallback>>().as_mut();
            u64::from(host::sift_maint_worker_connect(value as usize, slot))
        })
    }
}

pub(crate) fn maint_stay_begin(indexoid: u64, num: i64) -> Result<u64, SiftError> {
    sift_pg_base::pg::pg_try_call(|| u64::from(host::sift_maint_stay_begin(indexoid as u32, num as u32)))
}

pub(crate) fn maint_worker_stay(indexoid: u64, start: i64) -> Result<(), SiftError> {
    // SAFETY: `worker_step_cb` has the exact C ABI expected by `sift_maint_worker_stay`.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            host::sift_maint_worker_stay(indexoid as u32, start, (worker_step_cb as *const u8).cast());
        })
    }
}

pub(crate) fn col_options(rel: &HostRel) -> Result<u64, SiftError> {
    if sift_pg_col::am::relation_access::sift_col_options_c(rel).vacuum_truncate {
        let blocks = rel.blocks()?;
        // SAFETY: `rel` is an open index relation; `sift_maint_space_rounds` may `ereport(ERROR)`.
        unsafe {
            sift_pg_base::pg::pg_try_call(|| {
                crate::store::entry::sift_maint_space_rounds(
                    rel.as_ptr().cast(),
                    pg::DEBUG1,
                    u64::from(blocks) * (sift_abi::pg::BLCKSZ as u64),
                );
            })?;
        }
    }
    Ok(0)
}

pub(crate) fn worker_ok(ptr: &HostRel, num: i64, start: i64) -> Result<(), SiftError> {
    // SAFETY: `ptr` is an open index relation.
    unsafe { sift_pg_base::pg::pg_try_call(|| host::sift_worker_ok(ptr.as_ptr(), num as c_int, start)) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn maint_inputs(
    ptr: &HostRel,
    ptr2: *const SiftSegEntry,
    num: i64,
    ptr3: *const SiftSegEntry,
    num2: i64,
    num3: i64,
    value: u64,
    num4: i64,
    num5: i64,
    ptr4: *const c_void,
) -> Result<(), SiftError> {
    // SAFETY: caller passes an open index, valid input/output segment slices, and partition metadata.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let segs_ptr: *const sift_pg_base::abi::engine::CSiftSegEntry = ptr2.cast();
            let segs = sift_pg_base::guard::opt_slice(segs_ptr, num.max(0) as usize);
            let mi = host::sift_maint_inputs(ptr, segs);
            let what = sift_pg_base::cstr::cstring_lossy(std::format!(
                "merged {} column segments into {} of",
                num as c_int,
                num2 as c_int
            ));
            host::sift_maint_replace_partitions(
                ptr.as_ptr(),
                mi.gens,
                num as c_int,
                ptr3.cast(),
                num2 as c_int,
                mi.release,
                mi.nrelease,
                what.as_ptr(),
                num3,
                value as i64,
                num4 as c_int,
                num5 as c_int,
                ptr4,
            );
        })
    }
}

pub(crate) fn try_open_index(oid: u64, lockmode: i64) -> Result<*mut HostRel, SiftError> {
    sift_pg_base::pg::pg_try_call(|| host::sift_try_open_index(oid as u32, lockmode as c_int))
}

pub(crate) unsafe fn inspect_expect(relid: u64, bm25_use: *const c_char) -> Result<*mut HostRel, SiftError> {
    // SAFETY: validates relation and opens it with AccessShareLock.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            host::sift_inspect_expect(relid as u32, c"sift_col".as_ptr(), bm25_use);
            let idx = host::sift_mops_open(Some(col_ops_ref()), relid as u32, 1).cast::<HostRel>();
            host::sift_check_inspect((&*idx).oid());
            idx
        })
    }
}

pub(crate) unsafe fn require_writable(ptr: *const c_char) -> Result<(), SiftError> {
    // SAFETY: caller passes a valid C function name string.
    unsafe { sift_pg_base::pg::pg_try_call(|| host::sift_require_writable(ptr)) }
}

pub(crate) unsafe fn merge_pick(
    ptr: &HostRel,
    ptr2: &mut SiftDirSnapshot,
    flag: bool,
    ptr3: *mut SiftSegEntry,
) -> Result<u64, SiftError> {
    // SAFETY: caller passes an open index, directory snapshot, and output segment buffer.
    unsafe { merge_pick_common(ptr, ptr2, Some(flag), ptr3) }
}

pub(crate) unsafe fn merge_pick_dead(
    ptr: &HostRel,
    ptr2: &mut SiftDirSnapshot,
    ptr3: *mut SiftSegEntry,
) -> Result<u64, SiftError> {
    // SAFETY: caller passes an open index, directory snapshot, and output segment buffer.
    unsafe { merge_pick_common(ptr, ptr2, None, ptr3) }
}

unsafe fn merge_pick_common(
    ptr: &HostRel,
    ptr2: &mut SiftDirSnapshot,
    force: Option<bool>,
    ptr3: *mut SiftSegEntry,
) -> Result<u64, SiftError> {
    // SAFETY: caller passes an open index, directory snapshot, and output segment buffer.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let pol = col_merge_policy(ptr);
            let n = match force {
                Some(flag) => host::sift_merge_pick(
                    ptr.as_ptr(),
                    (&raw const pol).cast(),
                    ptr::from_mut(ptr2).cast(),
                    flag,
                    ptr3.cast(),
                ),
                None => host::sift_merge_pick_dead(
                    ptr.as_ptr(),
                    (&raw const pol).cast(),
                    ptr::from_mut(ptr2).cast(),
                    ptr3.cast(),
                ),
            };
            n as u64
        })
    }
}

pub(crate) fn maint_enqueue_here(ptr: &HostRel) -> Result<(), SiftError> {
    // SAFETY: `ptr` is an open index relation; enqueues a track-seal maintenance request.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let req = CMaintReq {
                db: pg::MyDatabaseId,
                rel: ptr.oid(),
                kind: MK_TRACK_SEAL,
                tier: sift_host::pg_consts::SIFT_MAINT_TIER_DEFAULT,
                generation: 0,
                _extra: [0; 2],
            };
            let enq = host::sift_maint_enqueue_here((&raw const req).cast());
            if enq != ENQ_UNAVAILABLE {
                if enq != ENQ_COALESCED {
                    crate::store::host::sift_stat_add(SIFT_STAT_MAINT_ASKS, 1);
                }
            } else if host::sift_maint_register_worker(Some(ptr), SIFT_WK_COL_TRACK) {
                crate::store::host::sift_stat_add(SIFT_STAT_MAINT_ASKS, 1);
            }
        })
    }
}

pub(crate) fn mops_open_maintain(value: u64) -> Result<*mut HostRel, SiftError> {
    // SAFETY: opens index `value` for maintenance via `sift_maint_col_ops`.
    unsafe { sift_pg_base::pg::pg_try_call(|| host::sift_mops_open_maintain(Some(col_ops_ref()), value as u32).cast()) }
}

pub(crate) fn mops_after_seal(ptr: &HostRel) -> Result<(), SiftError> {
    host::sift_mops_after_seal(col_ops_ref(), ptr, true)
}

pub(crate) fn rs_f1_set_made_ring_fn() -> Result<(), SiftError> {
    crate::core::misc_state::sift_rs_f1_set_made_ring_fn(made_ring_slot);
    // SAFETY: registers static `sift_maint_col_ops` once at startup.
    unsafe { sift_pg_base::pg::pg_try_call(|| host::sift_mops_register(Some(col_ops_ref()))) }
}

pub(crate) unsafe fn mops_bulkdelete(
    info: *mut IndexVacuumInfo,
    stats: *mut IndexBulkDeleteResult,
    cb: *mut c_void,
    st: *mut c_void,
) -> Result<*mut IndexBulkDeleteResult, SiftError> {
    // SAFETY: caller passes valid PG vacuum info, stats, and bulkdelete callback.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            host::sift_mops_bulkdelete(ptr::from_ref(col_ops_ref()).cast(), info.as_mut(), stats, cb.cast_const(), st)
        })
    }
}

pub(crate) fn mops_vacuumcleanup(
    info: &mut IndexVacuumInfo,
    stats: Option<&mut IndexBulkDeleteResult>,
) -> Result<*mut IndexBulkDeleteResult, SiftError> {
    // SAFETY: `info` and `stats` are valid PG vacuum handles.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            host::sift_mops_vacuumcleanup(Some(col_ops_ref()), Some(info), stats.map_or(ptr::null_mut(), ptr::from_mut))
        })
    }
}

pub(crate) fn mops_promote(ptr: &HostRel) -> Result<u64, SiftError> {
    host::sift_mops_promote(col_ops_ref(), ptr, false, c_int::MAX).map(|n| n as u64)
}

pub(crate) fn mops_merge_step(idx: &HostRel) -> Result<u64, SiftError> {
    host::sift_mops_merge_step(col_ops_ref(), idx, false).map(u64::from)
}

pub(crate) fn mops_rewrite(rel: &HostRel) -> Result<u64, SiftError> {
    host::sift_mops_rewrite(col_ops_ref(), rel).map(|n| u64::from(n >= 0))
}

pub(crate) fn merge_transaction(workers: i64, rel: &HostRel) -> Result<u64, SiftError> {
    let mut w = workers as c_int;
    #[cfg(feature = "testing")]
    {
        // SAFETY: backend-local test GUC.
        let lim = unsafe { sift_test_col_merge_workers };
        if lim >= 0 {
            w = w.min(lim);
        }
    }
    struct ResetGuard;
    impl Drop for ResetGuard {
        fn drop(&mut self) {
            crate::maint::maint_merge_workers.store(0, core::sync::atomic::Ordering::Relaxed);
            crate::maint::maint_after_build.store(false, core::sync::atomic::Ordering::Relaxed);
        }
    }
    crate::maint::maint_merge_workers.store(w, core::sync::atomic::Ordering::Relaxed);
    crate::maint::maint_after_build.store(true, core::sync::atomic::Ordering::Relaxed);
    let _guard = ResetGuard;
    host::sift_mops_rewrite(col_ops_ref(), rel).map(|n| u64::from(n > 0))
}

pub(crate) unsafe fn worker_transaction(
    indexoid: u64,
    ptr: *mut HostMemCtx,
    name: *mut c_char,
    ws: *mut c_void,
    kind: i64,
) -> Result<u64, SiftError> {
    // SAFETY: caller passes valid worker state, memory context, and name slot pointer.
    let res = unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            crate::leaf::maintenance_callbacks::sift_rs_b2_cb_void(
                2,
                PgRef::from_raw(ws),
                PgRef::from_raw(ptr.cast()),
                PgRef::from_raw(name.cast()),
                indexoid,
                kind as u64,
            );
        })
    };
    match res {
        Ok(()) => Ok(0),
        Err(err) => {
            // SAFETY: `name` points to a `*const c_char` slot holding the worker job name.
            let nm = unsafe {
                let p = *name.cast::<*const c_char>();
                if p.is_null() { c"maintenance" } else { core::ffi::CStr::from_ptr(p) }
            };
            unsafe { host::sift_maint_worker_failed_err(c"sift_col", indexoid as u32, nm, ptr, &err) };
            Ok(1)
        }
    }
}

pub(crate) unsafe fn wt_publish(
    ptr: *const u64,
    fresh: *mut SiftSegEntry,
    wt: *mut HostWriteTarget,
    rel_p: *mut CSiftExtent,
    nrel: i64,
) -> Result<(), SiftError> {
    // SAFETY: caller passes valid old generation pointer, new segment entry, write target, and release extents.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let mut swd = crate::store::space_relocation::SiftMaintSwitch::one(
                &*ptr,
                fresh.cast::<crate::store::types::CSiftSegEntry>().as_ref(),
            );
            let chg = crate::store::ops::CSiftDirChange {
                fn_cb: Some(crate::store::space_relocation::sift_maint_switch_segments),
                arg: ptr::NonNull::new((&raw mut swd).cast()),
                release: ptr::NonNull::new(rel_p.cast()),
                nrelease: nrel as c_int,
                nadd: 1,
                ..Default::default()
            };
            host::sift_wt_publish(wt, (&raw const chg).cast());
        })
    }
}

pub(crate) fn wt_pace_worker(ptr: &HostWriteTarget) -> Result<(), SiftError> {
    // SAFETY: `ptr` is a live write target.
    unsafe { sift_pg_base::pg::pg_try_call(|| host::sift_wt_pace_worker(ptr::from_ref(ptr).cast_mut())) }
}

pub(crate) fn store_free_stats(ptr: &HostRel) -> Result<(u64, i64, i64, i64, i64), SiftError> {
    // SAFETY: `ptr` is an open index relation.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let fs = crate::store::directory_exports::sift_store_free_stats(ptr.as_ptr());
            let ncols = (*sift_pg_col::am::index_api::sift_col_index_defs(ptr.as_ptr())).ncols;
            let simd = sift_pg_base::cpu::sift_simd_level_name(sift_pg_base::cpu::active());
            (simd.addr() as u64, fs.blocks, fs.reusable, fs.records, i64::from(ncols))
        })
    }
}

pub(crate) unsafe fn store_extent_map(ptr: *mut HostRel, flag: bool, rs: *mut c_void) -> Result<(), SiftError> {
    // SAFETY: caller passes an open index relation and callback state pointer.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let cb = if flag {
                crate::leaf::maintenance_callbacks::sift_rs_b2_tally_cb
            } else {
                crate::leaf::maintenance_callbacks::sift_rs_b2_ext_cb
            };
            host::sift_store_extent_map(ptr, Some(cb), rs);
        })
    }
}

pub(crate) fn col_leaf_path(ptr2: &HostRel, ptr3: &CSiftColDef) -> Result<(*mut c_char, *mut c_char), SiftError> {
    // SAFETY: `ptr2` is an open index relation and `ptr3` is a valid column definition.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let desc = (*ptr2.as_ptr().cast::<pg::RelationData>()).rd_att.cast::<sift_abi::PgTupleDesc>().as_ref();
            let def = ptr::from_ref(ptr3).cast::<sift_pg_base::abi::sift_types::SiftColDef>().as_ref();
            (host::sift_col_leaf_path(desc, def), host::sift_col_leaf_type(desc, def))
        })
    }
}

pub(crate) fn merge_policy(ptr: &HostRel) -> Result<*mut SiftMergePolicy, SiftError> {
    // SAFETY: allocates a `SiftMergePolicyC` in CurrentMemoryContext via `palloc`.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let hp = pg::palloc(size_of::<SiftMergePolicyC>()).cast::<SiftMergePolicyC>();
            hp.write(col_merge_policy(ptr));
            hp.cast()
        })
    }
}

pub(crate) fn scans_paid(ptr: &HostRel, ptr2: &SiftMetaPageData) -> Result<u64, SiftError> {
    // SAFETY: `ptr` is an open index relation and `ptr2` is live meta page bytes.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            host::sift_scans_paid(ptr, &*ptr::from_ref(ptr2).cast::<[u8; sift_pg_base::abi::engine::SIFT_META_SIZE]>())
        })
    }
}

pub(crate) fn scans_note(ptr: &HostRel, src: &mut sift_abi::HostColSource) -> Result<(), SiftError> {
    // SAFETY: `ptr` is an open index and `src` is a live `SiftColSourceC`.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let meta = crate::scan::source::ops::sift_col_source_meta(&*ptr::from_mut(src).cast());
            host::sift_scans_note(Some(ptr), meta.as_ref());
        })
    }
}

pub(crate) fn reads_flush(ptr: &HostRel) -> Result<(), SiftError> {
    // SAFETY: `ptr` is an open index relation.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            host::sift_reads_flush(Some(ptr), Some(reads_wbuf_due), Some(reads_fold_due));
        })
    }
}

pub(crate) fn run_in_subxact(ptr: &HostRel, heap: &HostRel) -> Result<u64, SiftError> {
    // SAFETY: `ptr` and `heap` are open index and heap relations.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let mut ctx = R3RootsCtx { index: ptr.as_ptr(), heap: heap.as_ptr(), found: true };
            let e = sift_run_in_subxact(str_root_cb, (&raw mut ctx).cast(), ptr::null_mut(), ptr::null(), 0);
            if !e.is_null() {
                if pg::errstart(pg::LOG, ptr::null()) {
                    let msg = sift_pg_base::cstr::cstring_lossy(std::format!(
                        "sift_col index \"{}\": the string roots of its documents could not be looked for: {}",
                        ptr.name(),
                        sift_pg_base::cstr::cstr_lossy((*e).message),
                    ));
                    pg::errmsg_internal(c"%s".as_ptr(), msg.as_ptr());
                    pg::errfinish(ptr::null(), 0, ptr::null());
                }
                pg::FreeErrorData(e);
                1
            } else {
                u64::from(ctx.found)
            }
        })
    }
}

pub(crate) fn table_index_fetch_begin(heap: &HostRel) -> Result<(u64, *mut c_void), SiftError> {
    // SAFETY: `heap` is an open heap relation.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let fetch = pg::table_index_fetch_begin(heap.as_ptr().cast());
            (fetch.addr() as u64, (heap_dead_cb as *const u8).cast_mut().cast())
        })
    }
}

pub(crate) fn fill_wait() -> Result<(), SiftError> {
    #[cfg(feature = "testing")]
    sift_pg_base::pg::phase_test::test_phase_wait(SIFT_TEST_PHASE_COL_FILL).map_err(SiftError::from)?;
    Ok(())
}

#[cfg(feature = "testing")]
unsafe fn emit_merge_panic() {
    // SAFETY: test hook intentionally raises PostgreSQL PANIC.
    unsafe {
        if pg::errstart(pg::PANIC, ptr::null()) {
            pg::errmsg_internal(MERGE_PANIC_MSG.as_ptr());
            pg::errfinish(ptr::null(), 0, ptr::null());
        }
    }
}

#[cfg(feature = "testing")]
pub(crate) fn merge_panic() -> Result<(), SiftError> {
    // SAFETY: test hook that intentionally triggers PostgreSQL PANIC.
    unsafe { sift_pg_base::pg::pg_try_call(|| emit_merge_panic()) }
}

#[cfg(feature = "testing")]
pub(crate) fn refresh_gate(flag: bool) -> Result<(), SiftError> {
    // SAFETY: reads backend-local test GUCs and sleeps/checks interrupts.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            if sift_test_col_merge_panic && flag {
                emit_merge_panic();
            } else if sift_test_col_refresh_sleep_ms > 0 {
                pg::pg_usleep(i64::from(sift_test_col_refresh_sleep_ms) * 1000);
                if pg::InterruptPending != 0 {
                    pg::ProcessInterrupts();
                }
            }
        })
    }
}

#[cfg(feature = "testing")]
pub(crate) fn rollup_gate() -> Result<(), SiftError> {
    // SAFETY: reads backend-local test GUCs and triggers test panic/error/sleep.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            if sift_test_col_rollup_panic_armed || sift_test_col_merge_panic {
                emit_merge_panic();
            } else {
                if sift_test_col_merge_error != 0 && pg::errstart(pg::ERROR, ptr::null()) {
                    let code = if sift_test_col_merge_error == 2 {
                        crate::store::host::make_sqlstate(*b"57P01")
                    } else {
                        crate::store::host::make_sqlstate(*b"54000")
                    };
                    pg::errcode(code as c_int);
                    pg::errmsg_internal(
                        c"sift test: the merge stops before the new segment replaces the old ones".as_ptr(),
                    );
                    pg::errfinish(ptr::null(), 0, ptr::null());
                }
                if sift_test_col_refresh_sleep_armed > 0 {
                    pg::pg_usleep(i64::from(sift_test_col_refresh_sleep_armed) * 1000);
                }
            }
        })
    }
}

pub(crate) fn clear_point() -> Result<(), SiftError> {
    #[cfg(feature = "testing")]
    crate::store::upd::sift_store_clear_test_point();
    Ok(())
}

pub(crate) fn track_gate(gate_kind: i64) -> Result<(), SiftError> {
    #[cfg(feature = "testing")]
    {
        let gate = if gate_kind == 0 {
            sift_pg_col::test::gucs::sift_test_col_track_gate.load(core::sync::atomic::Ordering::Relaxed)
        } else {
            sift_pg_col::test::gucs::sift_test_col_track_decided_gate.load(core::sync::atomic::Ordering::Relaxed)
        };
        sift_pg_base::pg::phase_test::test_hold(i64::from(gate)).map_err(SiftError::from)?;
    }
    #[cfg(not(feature = "testing"))]
    let _ = gate_kind;
    Ok(())
}

pub(crate) fn delete_wait() -> Result<(), SiftError> {
    #[cfg(feature = "testing")]
    sift_pg_base::pg::phase_test::test_phase_wait(SIFT_TEST_PHASE_COL_DELETE).map_err(SiftError::from)?;
    Ok(())
}

pub(crate) fn orphan_gate() -> Result<u64, SiftError> {
    #[cfg(feature = "testing")]
    // SAFETY: reads backend-local test GUCs and waits on test gate if enabled.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            if sift_test_drop_gate {
                crate::store::upd::sift_test_wait(9);
            }
            u64::from(sift_test_mutant == 2)
        })
    }
    #[cfg(not(feature = "testing"))]
    Ok(0)
}

pub(crate) mod raw {
    use super::*;

    pub(crate) unsafe fn mops_cut_free_end(idx: *mut HostRel, err: *mut SiftErrBuf) -> (SiftStatus, ()) {
        // SAFETY: caller passes an open index relation.
        let st = unsafe {
            sift_pg_base::pg::pg_try_eb(err, || host::sift_mops_cut_free_end(Some(col_ops_ref()), idx.as_ref()))
        };
        (st, ())
    }

    pub(crate) unsafe fn pgstat_fetch_stat_tabentry(
        ptr: *mut HostRel,
        err: *mut SiftErrBuf,
    ) -> (SiftStatus, (u64, i64, i64, i64)) {
        // SAFETY: caller passes an open heap relation.
        unsafe {
            sift_pg_base::pg::pg_try_eb_or(err, (0, 0, 0, 0), || {
                let rel = ptr.cast::<pg::RelationData>();
                let tab = pg::pgstat_fetch_stat_tabentry((*rel).rd_id);
                if tab.is_null() {
                    return (0, 0, 0, 0);
                }
                let rd_rel = (*rel).rd_rel;
                let opt = if (*rd_rel).relkind == b'r' as c_char && (*rd_rel).relam == 2 {
                    (*rel).rd_options.cast::<u8>()
                } else {
                    ptr::null()
                };
                let layout = pg_sys::pg_layout();
                let opt_thresh =
                    if opt.is_null() { -1 } else { opt.add(layout.stdrd_vac_thresh).cast::<c_int>().read_unaligned() };
                let opt_scale =
                    if opt.is_null() { -1.0 } else { opt.add(layout.stdrd_vac_scale).cast::<f64>().read_unaligned() };
                let base = if opt_thresh >= 0 { opt_thresh } else { autovacuum_vac_thresh };
                let sc = if opt_scale >= 0.0 { opt_scale } else { autovacuum_vac_scale };
                let tb = tab.cast::<u8>();
                let last_vac = tb
                    .add(layout.pgstat_last_vac)
                    .cast::<i64>()
                    .read_unaligned()
                    .max(tb.add(layout.pgstat_last_autovac).cast::<i64>().read_unaligned());
                let dirty = tb.add(layout.pgstat_dead_tuples).cast::<i64>().read_unaligned().max(0)
                    + tb.add(layout.pgstat_ins_since_vac).cast::<i64>().read_unaligned().max(0);
                let live = tb.add(layout.pgstat_live_tuples).cast::<i64>().read_unaligned().max(0);
                let thresh = (f64::from(base) + sc * (live as f64)) as i64;
                (1, last_vac, dirty, thresh)
            })
        }
    }

    pub(crate) unsafe fn cwbuf_decoded(
        idx: *mut HostRel,
        meta: *const SiftMetaPageData,
        seg_gen: u64,
        err: *mut SiftErrBuf,
    ) -> (SiftStatus, u64) {
        // SAFETY: caller passes an open index and live metadata pointer.
        unsafe {
            sift_pg_base::pg::pg_try_eb_or(err, 0, || sift_pg_col::host::sys::sift_cwbuf_decoded(idx, meta, seg_gen))
        }
    }

    pub(crate) unsafe fn run_step(idx: *mut HostRel, step: *mut c_void, err: *mut SiftErrBuf) -> (SiftStatus, u64) {
        // SAFETY: caller passes an open index and maintenance step state pointer.
        unsafe {
            sift_pg_base::pg::pg_try_eb_or(err, 0, || host::bm25_run_step(&*idx, false, net_write_cb, step) as u64)
        }
    }
}
