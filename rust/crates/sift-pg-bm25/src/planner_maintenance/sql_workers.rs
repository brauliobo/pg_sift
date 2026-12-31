use super::host;
use super::seg_verify::{HeapDumpCtx, check_heap_doc};
#[cfg(feature = "testing")]
use crate::bm25::sift_store_meta_upgrade_bm25_f21;
use crate::bm25::{
    maint_lock_mode, sift_check_maintain, sift_col_is_index, sift_dir_read, sift_inspect_expect, sift_job_name,
    sift_lane_extents, sift_lane_flag_sealed, sift_maint_inputs, sift_maint_worker_options, sift_mem_allocset_create,
    sift_mem_budget_bytes, sift_mem_maint_kb, sift_mem_trim_if_free, sift_meta_peek_format, sift_par_worker_end,
    sift_store_free_stats, sift_try_open_index, sift_wt_charge, sift_wt_expect, sift_wt_pace_worker,
};
use crate::dispatch::live::pg_dir_segs;
use crate::host::pg_mcxt_current;
use crate::index_access::build::ranges::ranges_worker_impl;
use crate::index_access::document::KeyColumns;
use crate::index_access::host::system::{Bm25aIndexInfo, bm25a_ereport_try, bm25a_index_info};
use crate::planner_maintenance::exports_plan::sift_maintenance_busy;
use crate::planner_maintenance::pg_syms::{
    ACCESS_SHARE_LOCK, AllocSetContextCreateInternal, BuildIndexInfo, ConditionalLockPage, EXCLUSIVE_LOCK,
    GetAccessStrategy, GetCurrentTimestamp, InitMaterializedSRF, MemoryContextDelete, ROW_EXCLUSIVE_LOCK,
    RecoveryInProgress, RelationGetNumberOfBlocksInFork, SIFT_SEG_WBUF_SEALED, bm25_pg_start_xact_cmd, get_rel_name,
    index_close, index_open, pg_try, relation_close, sift_rel_must_exist, sift_vacuum_delay_point, table_close,
    table_open, try_relation_open, unpack_sql_state,
};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::abi::consts::{RELKIND_INDEX, SIFT_BUDGET_MAINT_MEM, SIFT_FORMAT_MAJOR};
use sift_pg_base::abi::engine::CSiftMaintInputs;
use sift_pg_base::pg::McxtRef;
use sift_pg_sys::pg::{CommitTransactionCommand, IndexGetRelation, pg_verifymbstr};
const ALLOCSET_SMALL_MIN: usize = 0;
const ALLOCSET_SMALL_INIT: usize = 1024;
const ALLOCSET_SMALL_MAX: usize = 8192;
const BAS_BULKREAD: c_int = 1;
unsafe fn open_bm25_rel_rs(relid: u32, col_fn: *const c_char) -> Result<*mut sift_abi::HostRel, SiftError> {
    let mut info = Bm25aIndexInfo::default();
    let idx = pg_try(|| unsafe {
        crate::bm25::require_inspect_access(sift_rel_must_exist(relid));
        index_open(relid, ACCESS_SHARE_LOCK)
    })?;
    unsafe { bm25a_index_info(idx, &mut info) };
    if info.is_sift_am {
        pg_try(|| unsafe {
            crate::bm25::sift_inspect_require_ready(idx);
            crate::bm25::sift_check_inspect(relid);
        })?;
        return Ok(idx);
    }
    let is_col = pg_try(|| unsafe {
        let ic = sift_col_is_index(idx);
        index_close(idx, ACCESS_SHARE_LOCK);
        ic
    })?;
    let rname = pg_try(|| unsafe { get_rel_name(relid) })?;
    let name_s = if rname.is_null() { "?" } else { unsafe { CStr::from_ptr(rname) }.to_str().unwrap_or("?") };
    if is_col {
        let hint = (!col_fn.is_null()).then(|| {
            let cfn = unsafe { CStr::from_ptr(col_fn) }.to_string_lossy();
            std::ffi::CString::new(format!("Use sift.{cfn}.")).unwrap_or_default()
        });
        let msg = std::ffi::CString::new(format!("\"{name_s}\" is a sift_col index")).unwrap_or_default();
        unsafe {
            host_status!(
                bm25a_ereport_try,
                6,
                msg.as_ptr(),
                ptr::null(),
                hint.as_ref().map_or(ptr::null(), |h| h.as_ptr())
            )
        }?;
    } else {
        let msg = std::ffi::CString::new(format!("\"{name_s}\" is not a sift index")).unwrap_or_default();
        unsafe { host_status!(bm25a_ereport_try, 6, msg.as_ptr(), ptr::null(), ptr::null()) }?;
    }
    Ok(ptr::null_mut())
}
#[inline]
pub(crate) fn rel_name_or(rname: *const c_char, fallback: &'static str) -> &'static str {
    if rname.is_null() { fallback } else { unsafe { CStr::from_ptr(rname) }.to_str().unwrap_or(fallback) }
}
fn ereport_bad_rel(rname: *const c_char, suffix: &str) -> Result<(), SiftError> {
    let name_s = rel_name_or(rname, "?");
    let msg = std::ffi::CString::new(format!("\"{name_s}\" {suffix}")).unwrap_or_default();
    unsafe { host_status!(bm25a_ereport_try, 6, msg.as_ptr(), ptr::null(), ptr::null()) }
}
fn worker_open_rs(relid: u32) -> Result<*mut sift_abi::HostRel, SiftError> {
    unsafe {
        let idx = pg_try(|| {
            sift_inspect_expect(relid, ptr::null(), ptr::null());
            try_relation_open(relid, ACCESS_SHARE_LOCK)
        })?;
        if idx.is_null() {
            return Ok(ptr::null_mut());
        }
        let mut info = Bm25aIndexInfo::default();
        bm25a_index_info(idx, &mut info);
        let is_ok = if info.relkind == RELKIND_INDEX as u8 {
            info.is_sift_am || pg_try(|| sift_col_is_index(idx))?
        } else {
            pg_try(|| sift_pg_base::pg::externs::sift_tbl_is_table(idx))?
        };
        if !is_ok {
            let rname = pg_try(|| {
                relation_close(idx, ACCESS_SHARE_LOCK);
                get_rel_name(relid)
            })?;
            ereport_bad_rel(rname, "is not a sift index")?;
        }
        Ok(idx)
    }
}
pub unsafe extern "C" fn sift_rs_bm25_merge_worker(seg: *mut sift_abi::handles::DsmSegment, toc: *mut c_void) {
    crate::index_access::pg_call(ptr::null_mut(), || {
        let mut w = [0usize; 16];
        let wp = w.as_mut_ptr().cast();
        let (shared, index) = pg_try(|| {
            let info = host::worker_begin(wp, toc, seg.cast());
            #[cfg(feature = "testing")]
            unsafe {
                let cx = AllocSetContextCreateInternal(
                    pg_mcxt_current().cast(),
                    c"sift merge worker".as_ptr(),
                    ALLOCSET_SMALL_MIN,
                    ALLOCSET_SMALL_INIT,
                    ALLOCSET_SMALL_MAX,
                );
                host::watch_memory(cx);
            }
            (info.shared, info.index)
        })?;
        ranges_worker_impl(shared, ptr::null_mut(), index, seg.cast())?;
        pg_try(|| unsafe { sift_par_worker_end(wp.cast()) })
    });
}
pub(super) struct BeginStep {
    pub locked: bool,
    pub bm25: bool,
    pub start: i64,
    pub context: *mut sift_abi::HostMemCtx,
    pub guard: crate::dispatch::PgMcxtGuard,
    pub tracker: *mut sift_abi::HostMemTracker,
    pub index: *mut sift_abi::HostRel,
}
pub(super) fn begin_step(oid: u64, block: u64) -> Result<BeginStep, SiftError> {
    pg_try(|| unsafe {
        let oid = oid as u32;
        let blk = block as u32;
        bm25_pg_start_xact_cmd();
        let cx = sift_mem_allocset_create(pg_mcxt_current(), c"sift maintenance step".as_ptr());
        let guard = crate::dispatch::PgMcxtGuard::switch(cx.cast());
        let bud = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1);
        let mt = host::worker_tracker(cx.cast(), bud as u64);
        let idx = sift_try_open_index(oid, ROW_EXCLUSIVE_LOCK);
        let mut is_bm = false;
        if !idx.is_null() {
            let mut info = Bm25aIndexInfo::default();
            bm25a_index_info(idx, &mut info);
            is_bm = info.is_sift_am;
        }
        let ok = is_bm
            && sift_maint_worker_options(idx)
            && ConditionalLockPage(idx, blk, EXCLUSIVE_LOCK)
            && maint_lock_mode(idx, false, ROW_EXCLUSIVE_LOCK);
        BeginStep {
            context: cx.cast(),
            guard,
            tracker: mt,
            index: idx,
            start: GetCurrentTimestamp(),
            locked: ok,
            bm25: is_bm,
        }
    })
}
pub(super) struct OpenStep {
    pub valid: bool,
    pub index: *mut sift_abi::HostRel,
}
pub(super) fn open_step(oid: u64) -> Result<OpenStep, SiftError> {
    pg_try(|| unsafe {
        bm25_pg_start_xact_cmd();
        let idx = sift_try_open_index(oid as u32, ROW_EXCLUSIVE_LOCK);
        let mut ok = false;
        if !idx.is_null() {
            let mut info = Bm25aIndexInfo::default();
            bm25a_index_info(idx, &mut info);
            ok = info.is_sift_am && sift_maint_worker_options(idx);
        }
        OpenStep { index: idx, valid: ok }
    })
}
pub(super) fn report_failure(error: *mut sift_abi::PgErrorData, oid: u64) -> Result<(), SiftError> {
    pg_try(|| unsafe {
        let oid = oid as u32;
        bm25_pg_start_xact_cmd();
        let idx = sift_try_open_index(oid, ROW_EXCLUSIVE_LOCK);
        if !idx.is_null() {
            if sift_meta_peek_format(idx).major == SIFT_FORMAT_MAJOR {
                host::record_failure(idx, error);
            }
            index_close(idx, ROW_EXCLUSIVE_LOCK);
        }
        CommitTransactionCommand();
    })
}
pub(super) fn finish_context(
    context: *mut sift_abi::HostMemCtx,
    guard: crate::dispatch::PgMcxtGuard,
    _tracker: *mut sift_abi::HostMemTracker,
    budget: u64,
) -> Result<(), SiftError> {
    let mut guard = Some(guard);
    pg_try(|| unsafe {
        #[cfg(feature = "testing")]
        crate::bm25::sift_mem_assert_within(_tracker);
        guard = None;
        MemoryContextDelete(context);
        sift_mem_trim_if_free(budget as usize);
    })
}
pub(super) struct MergeContext {
    pub context: *mut sift_abi::HostMemCtx,
    pub guard: crate::dispatch::PgMcxtGuard,
    pub tracker: *mut sift_abi::HostMemTracker,
    pub strategy: *mut sift_pg_base::sys::pg::BufferAccessStrategyData,
    pub budget: u64,
}
pub(super) fn merge_context(bulk: bool) -> Result<MergeContext, SiftError> {
    pg_try(|| unsafe {
        let cx = if bulk {
            AllocSetContextCreateInternal(
                pg_mcxt_current().cast(),
                c"sift segment merge".as_ptr(),
                ALLOCSET_SMALL_MIN,
                ALLOCSET_SMALL_INIT,
                ALLOCSET_SMALL_MAX,
            )
        } else {
            sift_mem_allocset_create(pg_mcxt_current(), c"sift segment stream merge".as_ptr()).cast()
        };
        let guard = crate::dispatch::PgMcxtGuard::switch(cx);
        let bud = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1);
        let mt = host::inner_tracker(cx.cast(), bud as u64);
        let strat = if bulk { GetAccessStrategy(BAS_BULKREAD) } else { ptr::null_mut() };
        MergeContext { context: cx, guard, tracker: mt, strategy: strat.cast(), budget: bud as u64 }
    })
}
#[derive(Default)]
pub(super) struct SegmentContext {
    pub context: *mut sift_abi::HostMemCtx,
    pub strategy: *mut sift_pg_base::sys::pg::BufferAccessStrategyData,
}
pub(super) fn segment_context() -> Result<SegmentContext, SiftError> {
    let mut result: SegmentContext = Default::default();
    pg_try(|| unsafe {
        let cx = AllocSetContextCreateInternal(
            pg_mcxt_current().cast(),
            c"sift segment merge".as_ptr(),
            ALLOCSET_SMALL_MIN,
            ALLOCSET_SMALL_INIT,
            ALLOCSET_SMALL_MAX,
        );
        #[cfg(feature = "testing")]
        host::watch_memory(cx);
        let _old_mcxt = crate::dispatch::PgMcxtGuard::switch(cx);
        result.strategy = GetAccessStrategy(BAS_BULKREAD).cast();
        drop(_old_mcxt);
        result.context = cx;
    })?;
    Ok(result)
}
pub(super) struct BeginPromotion {
    pub positions: bool,
    pub count: i64,
    pub start: i64,
    pub temp_limit: i64,
    pub context: *mut sift_abi::HostMemCtx,
    pub guard: crate::dispatch::PgMcxtGuard,
    pub tracker: *mut sift_abi::HostMemTracker,
    pub pages: *mut c_void,
    pub bytes: u64,
    pub budget: u64,
}
pub(super) fn begin_promotion(
    index: *mut sift_abi::HostRel,
    writer: *mut sift_abi::HostWriteTarget,
    entry: *mut c_void,
) -> Result<BeginPromotion, SiftError> {
    pg_try(|| unsafe {
        let cx = sift_mem_allocset_create(pg_mcxt_current(), c"sift promote".as_ptr());
        let guard = crate::dispatch::PgMcxtGuard::switch(cx.cast());
        let bud = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1);
        let aux = host::promote_tracker(cx.cast(), bud as u64);
        sift_vacuum_delay_point();
        sift_lane_flag_sealed(index, entry.cast());
        let mut npages: c_int = 0;
        let pages = sift_lane_extents(index, entry.cast(), &mut npages);
        let mut bytes = 0u64;
        for i in 0..(npages.max(0) as usize) {
            bytes += u64::from((*pages.add(i)).nblocks) * 8192;
        }
        sift_wt_expect(writer, bytes);
        BeginPromotion {
            context: cx.cast(),
            guard,
            tracker: aux.tracker,
            pages: pages.cast(),
            count: i64::from(npages),
            start: GetCurrentTimestamp(),
            temp_limit: aux.temp_limit,
            bytes,
            budget: (sift_mem_maint_kb() as u64) * 1024,
            positions: aux.positions,
        }
    })
}
pub(super) struct BeginMerge {
    pub k1: f64,
    pub b: f64,
    pub start: i64,
    pub context: *mut sift_abi::HostMemCtx,
    pub guard: crate::dispatch::PgMcxtGuard,
    pub tracker: *mut sift_abi::HostMemTracker,
    pub inputs: *mut c_void,
}
pub(super) fn begin_merge(
    index: *mut sift_abi::HostRel,
    writer: *mut sift_abi::HostWriteTarget,
    entries: *mut c_void,
    count: i64,
) -> Result<BeginMerge, SiftError> {
    pg_try(|| unsafe {
        let (idx, wt, in_segs, n) = (index, writer, entries, count as c_int);
        let cx = sift_mem_allocset_create(pg_mcxt_current(), c"sift merge".as_ptr());
        let guard = crate::dispatch::PgMcxtGuard::switch(cx.cast());
        let bud = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1);
        let aux = host::merge_tracker(idx, cx.cast(), bud as u64);
        let mi_ptr = aux.inputs.cast::<CSiftMaintInputs>();
        *mi_ptr = sift_maint_inputs(idx, in_segs.cast(), n);
        sift_wt_expect(wt, (*mi_ptr).bytes);
        sift_wt_pace_worker(wt);
        let segs = in_segs.cast::<crate::SiftSegEntry>();
        for i in 0..(n.max(0) as usize) {
            sift_vacuum_delay_point();
            sift_wt_charge(wt, (*segs.add(i)).bytes / 8192);
        }
        BeginMerge {
            context: cx.cast(),
            guard,
            tracker: aux.tracker,
            inputs: mi_ptr.cast(),
            start: GetCurrentTimestamp(),
            k1: aux.k1,
            b: aux.b,
        }
    })
}
pub(super) struct SqlOpen {
    pub recovery: bool,
    pub index: *mut sift_abi::HostRel,
    pub snap: *mut sift_pg_base::abi::engine::CSiftDirSnapshot,
    pub context: *mut sift_abi::HostMemCtx,
    pub minor: u64,
    pub blocks: u64,
    pub high_water: u64,
    pub free_blocks: u64,
    pub reusable: u64,
    pub records: u64,
    pub docs: u64,
    pub length: u64,
}
pub(super) fn sql_open(
    fcinfo: *mut sift_abi::HostCallInfo,
    column: *mut c_void,
    init: bool,
    free: bool,
) -> Result<SqlOpen, SiftError> {
    unsafe {
        let (fcinfo, col_fn, init_srf, want_free) = (fcinfo, column.cast::<c_char>(), init, free);
        if init_srf {
            pg_try(|| InitMaterializedSRF(fcinfo, 0))?;
        }
        let relid = host::first_arg(fcinfo) as u32;
        let idx = open_bm25_rel_rs(relid, col_fn)?;
        pg_try(|| {
            let snap = sift_dir_read(idx);
            let fs = if want_free { sift_store_free_stats(idx) } else { sift_pg_base::zero::FromZeros::new_zeroed() };
            let meta = host::metadata(snap);
            let nblks = if want_free { u64::from(RelationGetNumberOfBlocksInFork(idx, 0)) } else { 0 };
            let cx = sift_mem_allocset_create(pg_mcxt_current(), c"sift sql".as_ptr());
            SqlOpen {
                index: idx,
                snap,
                context: cx.cast(),
                minor: meta.minor,
                blocks: nblks,
                high_water: meta.high_water,
                free_blocks: fs.blocks as u64,
                reusable: fs.reusable as u64,
                records: fs.records as u64,
                docs: meta.docs,
                length: meta.length,
                recovery: want_free && RecoveryInProgress(),
            }
        })
    }
}
#[derive(Default)]
pub(super) struct WorkerDirSql {
    pub missing: bool,
    pub recovery: bool,
    pub busy: bool,
    pub start: i64,
    pub timestamp: i64,
    pub retry: i64,
    pub state: *mut c_void,
    pub message: *mut c_void,
    pub segments: u64,
    pub sealed: u64,
    pub failures: u64,
}
pub(super) fn worker_dir_sql(fcinfo: *mut sift_abi::HostCallInfo, history: bool) -> Result<WorkerDirSql, SiftError> {
    unsafe {
        let mut result: WorkerDirSql = Default::default();
        let oid = host::first_arg(fcinfo) as u32;
        let idx = worker_open_rs(oid)?;
        if idx.is_null() {
            result.missing = true;
            return Ok(result);
        }
        let mut info = Bm25aIndexInfo::default();
        bm25a_index_info(idx, &mut info);
        if history {
            if info.relkind != RELKIND_INDEX as u8 {
                pg_try(|| relation_close(idx, ACCESS_SHARE_LOCK))?;
                result.recovery = true;
                return Ok(result);
            }
            pg_try(|| {
                let snap = sift_dir_read(idx);
                let m = host::worker_history(snap, true);
                let jname = sift_job_name(m.retry as i32);
                relation_close(idx, ACCESS_SHARE_LOCK);
                result.state = if jname.is_null() { c"".as_ptr() } else { jname }.cast_mut().cast();
                result.start = m.code;
                result.timestamp = m.timestamp;
                result.segments = m.failures;
            })?;
            return Ok(result);
        }
        pg_try(|| {
            let in_rec = RecoveryInProgress();
            let busy = !in_rec && sift_maintenance_busy(idx);
            let snap = sift_dir_read(idx);
            let mut nsegs: c_int = 0;
            let segs = pg_dir_segs(snap, &mut nsegs);
            let mut sealed = 0u64;
            for i in 0..(nsegs.max(0) as usize) {
                if (*segs.add(i)).kind == SIFT_SEG_WBUF_SEALED {
                    sealed += 1;
                }
            }
            let m = host::worker_history(snap, false);
            let sqlst = unpack_sql_state(m.code as c_int);
            let msg_p = m.message.cast::<c_char>();
            let ok_utf8 =
                !msg_p.is_null() && pg_verifymbstr(msg_p, CStr::from_ptr(msg_p).to_bytes().len() as c_int, true);
            relation_close(idx, ACCESS_SHARE_LOCK);
            result.state = sqlst.cast();
            result.message = if ok_utf8 { msg_p } else { c"(unreadable)".as_ptr() }.cast_mut().cast();
            result.timestamp = m.timestamp;
            result.retry = m.retry;
            result.segments = nsegs as u64;
            result.sealed = sealed;
            result.failures = m.failures;
            result.recovery = in_rec;
            result.busy = busy;
        })?;
        Ok(result)
    }
}
pub(super) fn verify_run(
    check: *mut c_void,
    context: *mut sift_abi::HostMemCtx,
    oid: u64,
    heap: bool,
) -> Result<(), SiftError> {
    let (chk, rs_vctx, oid, heap) = (check, context, oid as u32, heap);
    pg_try(|| unsafe {
        sift_inspect_expect(sift_rel_must_exist(oid), c"sift".as_ptr(), ptr::null());
        sift_check_maintain(oid);
    })?;
    let idx = unsafe { open_bm25_rel_rs(oid, ptr::null())? };
    pg_try(|| unsafe {
        sift_check_maintain(oid);
        host::verify(chk, idx, rs_vctx.cast(), heap);
        index_close(idx, ACCESS_SHARE_LOCK);
    })
}
pub(super) fn verify_heap(
    index: *mut sift_abi::HostRel,
    snapshot: *mut sift_abi::HostSnap,
    row_context: *mut sift_abi::HostMemCtx,
    docs: &mut HeapDumpCtx,
) -> Result<(), SiftError> {
    // SAFETY: the caller holds the index open, and the context lives until the check has ended.
    let keys = unsafe { KeyColumns::open(index, McxtRef::from_raw(row_context)) }?;
    pg_try(|| unsafe {
        let mut info = Bm25aIndexInfo::default();
        bm25a_index_info(index, &mut info);
        let heap = table_open(IndexGetRelation(info.relid, false), ACCESS_SHARE_LOCK);
        let ii = BuildIndexInfo(index);
        let row = sift_mem_allocset_create(row_context, c"sift verify heap row".as_ptr());
        let mut check = HeapCheck { keys, row, docs: &raw mut *docs };
        host::heap_check(index, heap, ii.cast(), snapshot, heap_check_cb, (&raw mut check).cast());
        MemoryContextDelete(row.cast());
        table_close(heap, ACCESS_SHARE_LOCK);
    })
}
struct HeapCheck<'a> {
    keys: KeyColumns<'a>,
    row: *mut sift_abi::HostMemCtx,
    docs: *mut HeapDumpCtx,
}
unsafe extern "C" fn heap_check_cb(
    _index: *mut sift_abi::HostRel,
    tid: *mut c_void,
    values: *mut usize,
    isnull: *mut bool,
    alive: bool,
    state: *mut c_void,
) {
    if !alive {
        return;
    }
    crate::index_access::pg_call(ptr::null_mut(), || {
        // SAFETY: the scan passes the state of `verify_heap` and a value for each column of the index.
        unsafe {
            let check = &*state.cast::<HeapCheck<'_>>();
            crate::dispatch::pg_mcxt_reset(check.row);
            let row = check.keys.row(values, isnull);
            if let Some(document) = row.document(McxtRef::from_raw(check.row))? {
                check_heap_doc(&mut *check.docs, crate::inv_api::tid_to_key(tid.cast()), document.bytes());
            }
        }
        Ok(())
    });
}
#[cfg(feature = "testing")]
pub(super) struct TestUpgrade {
    pub upgraded: bool,
    pub index: *mut sift_abi::HostRel,
}
#[cfg(feature = "testing")]
pub(super) fn test_upgrade(fcinfo: *mut sift_abi::HostCallInfo) -> Result<TestUpgrade, SiftError> {
    unsafe {
        let oid = host::first_arg(fcinfo) as u32;
        let idx = pg_try(|| index_open(sift_rel_must_exist(oid), ROW_EXCLUSIVE_LOCK))?;
        let mut info = Bm25aIndexInfo::default();
        bm25a_index_info(idx, &mut info);
        if !info.is_sift_am {
            let rname = pg_try(|| {
                let rn = get_rel_name(oid);
                index_close(idx, ROW_EXCLUSIVE_LOCK);
                rn
            })?;
            ereport_bad_rel(rname, "is not a sift BM25 index")?;
        }
        pg_try(|| {
            let upgraded = sift_store_meta_upgrade_bm25_f21(idx);
            TestUpgrade { index: idx, upgraded }
        })
    }
}
