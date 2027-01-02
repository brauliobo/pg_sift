//! Direct PostgreSQL build, read-stream, btree, and executor leaves ported from `postgres/exec/scan/index.c`.

use super::scan_index_pg::f1a1_cb_call;
use crate::abi::bm::{SIFT_SCOPE_MAX, SiftMemTrackerC};
use crate::abi::consts::{SIFT_BUDGET_MAINT_MEM, SIFT_SEG_SCOPE};
use crate::build::pg::ops::sift_rs_f1a1_cb;
use crate::consts::SIFT_COL_META_FLAG;
use crate::core::batch::SiftColRowRefC;
use crate::core::batch_copy::sift_rs_cbatch_add_scoped_rows;
use crate::store::ops::CSiftDirChange;
use crate::store::types::CSiftF1DirHeader;
use crate::table::col::dict_ser::{SiftCcScanSumC, sift_cenc_scan_hook};
use crate::table::col::live::SiftSegEntryC;
use core::ffi::{c_char, c_int, c_ulong, c_void};
use core::mem::offset_of;
use core::ptr::{self, NonNull};
use core::sync::atomic::{AtomicBool, Ordering};
use sift_abi::handles::{ColScanAcc, SiftColBatch, SiftDirectoryData, SiftMetaPageData, SiftScopeSpecs, SiftSegEntry};
use sift_abi::{HostMemCtx, HostMemTracker, HostReadStream, HostRel, HostSnap, HostWriteTarget, PgIndexInfo};
use sift_f1_store::store_abi_types::CSiftF1MetaPage;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::build_scan::IndexBuildCallback;
use sift_pg_base::pg::pg_try_call;
use sift_pg_sys::pg::{
    BufferAccessStrategyData, BufferAccessStrategyType, BufferGetBlockNumber, BufferGetPage, BufferLockMode,
    FirstOffsetNumber, ForkNumber, FreeAccessStrategy, GetAccessStrategy, GetHeapamTableAmRoutine, GetLatestSnapshot,
    GetTempTablespaces, GetTransactionSnapshot, IndexBuildResult, IndexInfo, InvalidOid, InvalidSubTransactionId,
    ItemIdData, ItemPointerData, LP_NORMAL, LockBuffer, MAXPGPATH, MaxAllocSize, MemoryContextData,
    MemoryContextMemAllocated, NBuffers, PROGRESS_CREATEIDX_TUPLES_TOTAL, PageGetItemId, PageHeaderData,
    PrepareTempTablespaces, PushActiveSnapshot, READ_STREAM_MAINTENANCE, ReadBuffer, ReadStream, RegisterSnapshot,
    Relation, RelationData, ReleaseBuffer, SpinLockAcquire, SpinLockRelease, TableScanDescData, TempTablespacePath,
    UnlockReleaseBuffer, errfinish, errmsg_internal, errstart, heap_setscanlimits, maintenance_work_mem,
    min_parallel_table_scan_size, palloc0, pg_global_prng_state, pg_prng_uint64_range, pgBufferUsage,
    pgstat_progress_update_param, read_stream_begin_relation, read_stream_end as pg_read_stream_end,
    read_stream_next_buffer as pg_read_stream_next_buffer, slock_t, table_beginscan_strat as pg_table_beginscan_strat,
    table_relation_estimate_size, temp_file_limit,
};

const SIFT_COL_SCAN_LEAVES: usize = 64;
const SIFT_SCAN_KINDS: usize = 2;

#[repr(C)]
struct ColScanAccC {
    mutex: slock_t,
    sum: [[[SiftCcScanSumC; 2]; SIFT_COL_SCAN_LEAVES]; SIFT_SCAN_KINDS],
}

#[repr(C)]
struct F1A1Publish {
    segs: *const SiftSegEntryC,
    nsegs: i32,
}

#[repr(C)]
struct SiftScopeSpecLayoutC {
    key_name: *mut c_char,
    fk: *mut c_char,
    rel_ptrs: [usize; 5],
    joined: *mut c_void,
    via: *mut c_void,
    cols: *mut c_void,
    max_multiplicity: f64,
    text: *mut c_char,
}

#[repr(C)]
struct SiftScopeSpecsLayoutC {
    n: c_int,
    s: [*const SiftScopeSpecLayoutC; SIFT_SCOPE_MAX],
}

#[cfg(target_os = "linux")]
type FsBlkCnt = u64;
#[cfg(target_os = "macos")]
type FsBlkCnt = u32;

#[repr(C)]
struct Statvfs {
    f_bsize: c_ulong,
    f_frsize: c_ulong,
    f_blocks: FsBlkCnt,
    f_bfree: FsBlkCnt,
    f_bavail: FsBlkCnt,
    f_files: FsBlkCnt,
    f_ffree: FsBlkCnt,
    f_favail: FsBlkCnt,
    f_fsid: c_ulong,
    f_flag: c_ulong,
    f_namemax: c_ulong,
    #[cfg(target_os = "linux")]
    __f_spare: [c_int; 6],
}

static mut F1A1_SCAN_ACC: *mut ColScanAccC = ptr::null_mut();

unsafe extern "C" {
    static mut sift_col_building: u32;
    static sift_col_journal_empty: AtomicBool;
    fn statvfs(path: *const c_char, buf: *mut Statvfs) -> c_int;
    fn sift_mem_init_sub(
        t: *mut HostMemTracker,
        name: *const c_char,
        cx: *mut HostMemCtx,
        owns_cx: bool,
        budget: usize,
    );
}

unsafe extern "C-unwind" fn f1a1_probe_next(_s: *mut ReadStream, d: *mut c_void, pb: *mut c_void) -> u32 {
    // SAFETY: `d` and `pb` come directly from PostgreSQL's `read_stream_next_buffer`.
    unsafe { sift_rs_f1a1_cb(6, PgRef::from_raw(d), PgRef::from_raw(pb), None, None, 0) as u32 }
}

unsafe extern "C-unwind" fn f1a1_feed_next(_s: *mut ReadStream, d: *mut c_void, pb: *mut c_void) -> u32 {
    // SAFETY: `d` and `pb` come directly from PostgreSQL's `read_stream_next_buffer`.
    unsafe { f1a1_cb_call(7, PgRef::from_raw(d), PgRef::from_raw(pb)) as u32 }
}

unsafe extern "C" fn f1a1_scan_add(
    leaf: c_int,
    kind: c_int,
    chosen: *const SiftCcScanSumC,
    kept: *const SiftCcScanSumC,
) {
    if leaf < 0 || (leaf as usize) >= SIFT_COL_SCAN_LEAVES || kind < 0 || (kind as usize) >= SIFT_SCAN_KINDS {
        return;
    }
    // SAFETY: `F1A1_SCAN_ACC` is installed while scanning and protected by `acc.mutex`.
    unsafe {
        let acc = F1A1_SCAN_ACC;
        if acc.is_null() {
            return;
        }
        SpinLockAcquire(&raw mut (*acc).mutex);
        for (i, fr) in [(0usize, &*chosen), (1usize, &*kept)] {
            let to = &mut (*acc).sum[kind as usize][leaf as usize][i];
            to.n = to.n.wrapping_add(fr.n);
            to.raw += fr.raw;
            to.z += fr.z;
            to.l += fr.l;
        }
        SpinLockRelease(&raw mut (*acc).mutex);
    }
}

unsafe extern "C" fn f1a1_publish_cb(
    meta: *mut SiftMetaPageData,
    dir: *mut SiftDirectoryData,
    _extra: *mut c_void,
    arg: *mut c_void,
) {
    // SAFETY: called by `sift_dir_update` with live meta/dir pages and `F1A1Publish` arg.
    unsafe {
        let p = &*arg.cast::<F1A1Publish>();
        let m = &mut *meta.cast::<CSiftF1MetaPage>();
        let n = p.nsegs.max(0) as usize;
        let src = opt_slice(p.segs, n);
        let hdr_sz = size_of::<CSiftF1DirHeader>();
        let seg_bytes = n * size_of::<SiftSegEntryC>();
        let (hdr, dst) = opt_slice_mut(dir.cast::<u8>(), hdr_sz + seg_bytes).split_at_mut(hdr_sz);
        if n > 0 {
            dst.copy_from_slice(opt_slice(src.as_ptr().cast::<u8>(), seg_bytes));
        }
        (*hdr.as_mut_ptr().cast::<CSiftF1DirHeader>()).nsegs = n as u16;
        for s in src {
            if (s.flags & SIFT_SEG_SCOPE) == 0 {
                m.ndocs = m.ndocs.wrapping_add(s.ndocs);
            }
            m.next_gen = m.next_gen.max(s.r#gen.wrapping_add(1));
        }
    }
}

#[inline]
pub(super) fn tid_block(tid: &ItemPointerData) -> u32 {
    (u32::from(tid.ip_blkid.bi_hi) << 16) | u32::from(tid.ip_blkid.bi_lo)
}

#[inline]
pub(super) fn tid_key(tid: &ItemPointerData) -> u64 {
    (u64::from(tid_block(tid)) << 16) | u64::from(tid.ip_posid)
}

#[inline]
pub(super) fn item_id_flags(id: &ItemIdData) -> u32 {
    // Bitfield layout in `ItemIdData`: lp_off:15, lp_flags:2, lp_len:15 (little-endian).
    ((id._bitfield_1.get(0, 32) as u32) >> 15) & 0x3
}

#[inline]
pub(super) fn item_id_off(id: &ItemIdData) -> usize {
    ((id._bitfield_1.get(0, 32) as u32) & 0x7FFF) as usize
}

#[inline]
pub(super) fn page_max_offset(pg: &PageHeaderData) -> u16 {
    let lower = usize::from(pg.pd_lower);
    let hdr = offset_of!(PageHeaderData, pd_linp);
    if lower <= hdr { 0 } else { ((lower - hdr) / size_of::<ItemIdData>()) as u16 }
}

pub(crate) fn wt_begin(ptr2: &HostRel, mode: i32) -> Result<*mut HostWriteTarget, SiftError> {
    // SAFETY: `ptr2` is a live relation handle.
    unsafe { pg_try_call(|| sift_pg_col::pg_prim::sift_wt_begin(ptr2, mode)) }
}

pub(crate) fn scan_scope_specs(rel: &HostRel) -> Result<*mut SiftScopeSpecs, SiftError> {
    pg_try_call(|| crate::host::sift_scope_specs(rel))
}

pub(crate) fn wt_finish(wt: &HostWriteTarget) -> Result<(), SiftError> {
    // SAFETY: `wt` is a live write target.
    unsafe { pg_try_call(|| sift_pg_col::pg_prim::sift_wt_finish(ptr::from_ref(wt).cast_mut())) }
}

pub(crate) fn wt_release(wt: &HostWriteTarget, rel: Option<&HostRel>, nrel: i32) -> Result<(), SiftError> {
    // SAFETY: `wt` and optional extent array pointer are valid per caller contract.
    unsafe {
        pg_try_call(|| {
            crate::host::sift_wt_release(
                ptr::from_ref(wt).cast_mut(),
                rel.map_or(ptr::null_mut(), |r| r.as_ptr().cast()),
                nrel,
            );
        })
    }
}

pub(crate) fn store_init_meta_ex(wt: &HostWriteTarget, hash: u32) -> Result<(), SiftError> {
    // SAFETY: `wt` is a live write target.
    unsafe {
        pg_try_call(|| {
            crate::host::sift_store_init_meta_ex(ptr::from_ref(wt).cast_mut(), 0.0, 0.0, hash, SIFT_COL_META_FLAG);
        })
    }
}

pub(crate) unsafe fn cbatch_add_scoped(
    sb: *mut SiftColBatch,
    src: *const SiftColBatch,
    value: u32,
    num: i32,
    num2: i64,
    scols: *const bool,
) -> Result<(), SiftError> {
    let rref = SiftColRowRefC { b: src.cast(), row: value };
    // SAFETY: caller passes valid destination/source batches and column mask.
    sift_pg_base::guard::call_host(|eb| unsafe {
        sift_rs_cbatch_add_scoped_rows(sb.cast(), &rref, size_of::<SiftColRowRefC>(), 1, num, num2, scols, eb)
    })
}

pub(crate) fn list_lookup_format1(ptr: &HostRel) -> Result<(), SiftError> {
    // SAFETY: `ptr` is a live relation handle.
    unsafe { pg_try_call(|| crate::host::sift_list_lookup_format1(ptr.as_ptr())) }
}

pub(crate) unsafe fn publish_segments(segs: *mut SiftSegEntry, nsegs: i32, ptr: *mut HostRel) -> Result<(), SiftError> {
    // SAFETY: `segs` points to `nsegs` valid `SiftSegEntryC`s and `ptr` is a live relation.
    unsafe {
        pg_try_call(|| {
            let mut pub_arg = F1A1Publish { segs: segs.cast(), nsegs };
            let chg = CSiftDirChange {
                fn_cb: Some(f1a1_publish_cb),
                arg: NonNull::new(ptr::from_mut(&mut pub_arg).cast()),
                nadd: nsegs,
                extra: 0,
                ..CSiftDirChange::default()
            };
            crate::store::abi::sift_dir_update(ptr, &chg);
        })
    }
}

pub(crate) fn maint_budget(parts: i32, divisor: i32) -> Result<u64, SiftError> {
    pg_try_call(|| crate::host::sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, parts, divisor) as u64)
}

pub(crate) fn scope_multiplicity(ptr: &HostRel, num: i32) -> Result<(*mut SiftScopeSpecs, f64), SiftError> {
    // SAFETY: `ptr` is a live relation handle.
    unsafe {
        pg_try_call(|| {
            let sp = crate::host::sift_scope_specs(ptr);
            let mult = if !sp.is_null() {
                let layout = &*sp.cast::<SiftScopeSpecsLayoutC>();
                if num >= 0 && num < layout.n { (*layout.s[num as usize]).max_multiplicity } else { 0.0 }
            } else {
                0.0
            };
            (sp, mult)
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn index_build_scan(
    heap: *mut HostRel,
    idx: *mut HostRel,
    info: *mut PgIndexInfo,
    callback: IndexBuildCallback,
    state: *mut c_void,
    scan: *mut TableScanDescData,
    first: u32,
    count: u32,
    allow_sync: bool,
    progress: bool,
) -> Result<f64, SiftError> {
    // SAFETY: caller passes live heap/index relations, index info, and callback state.
    unsafe {
        pg_try_call(|| {
            let h: Relation = heap.cast();
            let f = (*(*h).rd_tableam).index_build_range_scan.expect("index_build_range_scan");
            let cb: sift_pg_sys::pg::IndexBuildCallback = core::mem::transmute(callback);
            f(h, idx.cast(), info.cast(), allow_sync, false, progress, first, count, cb, state, scan)
        })
    }
}

pub(crate) fn table_beginscan_strat(
    heap: &HostRel,
    snapshot: &HostSnap,
    st: u32,
    cnt: u32,
) -> Result<*mut TableScanDescData, SiftError> {
    // SAFETY: `heap` and `snapshot` are live PostgreSQL handles.
    unsafe {
        pg_try_call(|| {
            let sc = pg_table_beginscan_strat(
                heap.as_ptr().cast(),
                snapshot.as_ptr().cast(),
                0,
                ptr::null_mut(),
                true,
                false,
            );
            heap_setscanlimits(sc, st, cnt);
            sc
        })
    }
}

pub(crate) fn scan_table_relation_estimate_size(heap: &HostRel) -> Result<(u32, f64, f64), SiftError> {
    // SAFETY: `heap` is a live relation handle.
    unsafe {
        pg_try_call(|| {
            let (mut pages, mut tuples, mut allvis) = (0u32, 0.0f64, 0.0f64);
            table_relation_estimate_size(heap.as_ptr().cast(), &mut pages, &mut tuples, &mut allvis);
            (pages, tuples, allvis)
        })
    }
}

pub(crate) fn scan_read_buffer(heap: &HostRel, blk: u32) -> Result<u64, SiftError> {
    // SAFETY: `heap` is a live relation handle.
    unsafe {
        pg_try_call(|| {
            let buf = ReadBuffer(heap.as_ptr().cast(), blk);
            LockBuffer(buf, BufferLockMode::BUFFER_LOCK_SHARE);
            let pg = BufferGetPage(buf);
            let last = page_max_offset(&*pg.cast::<PageHeaderData>());
            let mut cnt = 0u64;
            for off in FirstOffsetNumber as u16..=last {
                let id = &*PageGetItemId(pg, off);
                if item_id_flags(id) == LP_NORMAL as u32 {
                    cnt += 1;
                }
            }
            UnlockReleaseBuffer(buf);
            cnt
        })
    }
}

pub(crate) fn build_heap_total(heap: &HostRel) -> Result<(), SiftError> {
    // SAFETY: `heap` is a live relation handle.
    unsafe {
        pg_try_call(|| {
            let reltuples = (*(*heap.as_ptr().cast::<RelationData>()).rd_rel).reltuples;
            if reltuples > 0.0 {
                pgstat_progress_update_param(PROGRESS_CREATEIDX_TUPLES_TOTAL as c_int, reltuples as i64);
            }
        })
    }
}

pub(crate) fn push_latest() -> Result<(), SiftError> {
    // SAFETY: PostgreSQL snapshot management on the backend thread.
    unsafe { pg_try_call(|| PushActiveSnapshot(GetLatestSnapshot())) }
}

pub(crate) fn scan_register_snapshot(transaction: bool) -> Result<*mut HostSnap, SiftError> {
    // SAFETY: PostgreSQL snapshot management on the backend thread.
    unsafe {
        pg_try_call(|| {
            let snap = if transaction { GetTransactionSnapshot() } else { GetLatestSnapshot() };
            RegisterSnapshot(snap).cast()
        })
    }
}

pub(crate) unsafe fn build_log(flag: bool, cm: *const c_char) -> Result<(), SiftError> {
    // SAFETY: `cm` is a NUL-terminated C string.
    unsafe {
        pg_try_call(|| {
            let level = if flag { sift_pg_sys::pg::LOG } else { sift_pg_sys::pg::DEBUG1 };
            if errstart(level, ptr::null()) {
                let _ = errmsg_internal(c"%s".as_ptr(), cm);
                errfinish(c"scan_build_pg.rs".as_ptr(), line!() as c_int, c"build_log".as_ptr());
            }
        })
    }
}

pub(crate) fn prepare_temp_tablespaces() -> Result<(f64, i32, i32), SiftError> {
    // SAFETY: queries PostgreSQL temp tablespaces and calls POSIX `statvfs`.
    unsafe {
        pg_try_call(|| {
            let mut ts = [InvalidOid; 8];
            PrepareTempTablespaces();
            let n = GetTempTablespaces(ts.as_mut_ptr(), ts.len() as c_int);
            let mut room = -1.0f64;
            for i in 0..n.max(1) as usize {
                let mut path = [0 as c_char; MAXPGPATH as usize];
                TempTablespacePath(path.as_mut_ptr(), if n > 0 { ts[i] } else { InvalidOid });
                let mut sv: Statvfs = core::mem::zeroed();
                let mut ok = statvfs(path.as_ptr(), &mut sv) == 0;
                if !ok {
                    let nul = path.iter().position(|&b| b == 0).unwrap_or(path.len());
                    if let Some(sl) = path[..nul].iter().rposition(|&b| b == b'/' as c_char) {
                        path[sl] = 0;
                        ok = statvfs(path.as_ptr(), &mut sv) == 0;
                    }
                }
                if ok {
                    let avail = (sv.f_bavail as f64) * (sv.f_frsize as f64);
                    room = if room < 0.0 { avail } else { room.min(avail) };
                }
            }
            (room, n, temp_file_limit)
        })
    }
}

pub(crate) fn build_env_info() -> (i32, i32, i32, bool, u32, u64, u64, *mut c_void) {
    // SAFETY: reads PostgreSQL GUCs and static build state on the backend thread.
    unsafe {
        (
            maintenance_work_mem,
            NBuffers,
            min_parallel_table_scan_size,
            sift_col_journal_empty.load(Ordering::Relaxed),
            (&raw const sift_col_building).read(),
            MaxAllocSize as u64,
            offset_of!(ColScanAccC, sum) as u64,
            ptr::null_mut(),
        )
    }
}

pub(crate) fn col_ambuild(rmeta: u32) {
    // SAFETY: single-backend build marker global.
    unsafe {
        (&raw mut sift_col_building).write(rmeta);
    }
}

pub(crate) fn colb_scan_watch(acc: Option<&mut ColScanAcc>) {
    // SAFETY: installs/clears the single-backend column-encoding scan hook.
    unsafe {
        let p = acc.map_or(ptr::null_mut(), |a| ptr::from_mut(a).cast::<ColScanAccC>());
        F1A1_SCAN_ACC = p;
        let hook = if p.is_null() { ptr::null_mut() } else { f1a1_scan_add as *mut c_void };
        sift_cenc_scan_hook.store(hook, Ordering::Relaxed);
    }
}

pub(crate) unsafe fn scan_mem_init_sub(
    mt: *mut HostMemTracker,
    name: *const c_char,
    cx: &HostMemCtx,
    budget: u64,
) -> Result<(), SiftError> {
    // SAFETY: caller passes valid tracker storage, static C name, and live memory context.
    unsafe { pg_try_call(|| sift_mem_init_sub(mt, name, cx.as_ptr(), false, budget as usize)) }
}

pub(crate) fn scan_mem_assert_within(mt: &mut SiftMemTrackerC) -> Result<(), SiftError> {
    // SAFETY: `mt` is an initialized memory tracker.
    unsafe { pg_try_call(|| crate::host::sift_mem_assert_within(ptr::from_mut(mt).cast())) }
}

#[cfg(feature = "testing")]
pub(crate) fn memory_context_mem_allocated(
    cx: Option<&HostMemCtx>,
) -> (*mut c_char, *mut HostMemCtx, *mut HostMemCtx, u64) {
    let Some(cx) = cx else {
        return (ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), 0);
    };
    // SAFETY: `cx` is a live PostgreSQL `MemoryContext`.
    unsafe {
        let c = cx.as_ptr().cast::<MemoryContextData>();
        (
            (*c).name.cast_mut(),
            (*c).firstchild.cast(),
            (*c).nextchild.cast(),
            MemoryContextMemAllocated(c, false) as u64,
        )
    }
}

pub(crate) fn ii_broken_hot_chain(info: &PgIndexInfo, flag3: bool, flag4: bool) -> (bool, bool, i32) {
    // SAFETY: `info` is a live `IndexInfo` owned by the index build.
    unsafe {
        let ii = ptr::from_ref(info).cast_mut().cast::<IndexInfo>();
        let out = ((*ii).ii_Concurrent, !(*ii).ii_Predicate.is_null(), (*ii).ii_ParallelWorkers);
        if flag3 {
            (*ii).ii_ParallelWorkers = 0;
        }
        if flag4 {
            (*ii).ii_BrokenHotChain = true;
        }
        out
    }
}

pub(crate) fn build_alloc(value: f64, value2: f64) -> Result<*mut IndexBuildResult, SiftError> {
    // SAFETY: allocates `IndexBuildResult` in `CurrentMemoryContext`.
    unsafe {
        pg_try_call(|| {
            let res = palloc0(size_of::<IndexBuildResult>()).cast::<IndexBuildResult>();
            (*res).heap_tuples = value;
            (*res).index_tuples = value2;
            res
        })
    }
}

pub(crate) fn get_heapam_table_am_routine(heap: &HostRel) -> (i64, bool, bool, f64, u32) {
    // SAFETY: `heap` is a live `Relation`.
    unsafe {
        let h = heap.as_ptr().cast::<RelationData>();
        let fetched = if (*h).pgstat_info.is_null() { 0 } else { (*(*h).pgstat_info).counts.blocks_fetched };
        let is_heap = (*h).rd_tableam == GetHeapamTableAmRoutine();
        let no_sub =
            (*h).rd_createSubid == InvalidSubTransactionId && (*h).rd_newRelfilelocatorSubid == InvalidSubTransactionId;
        (fetched, is_heap, no_sub, f64::from((*(*h).rd_rel).reltuples), (*h).rd_locator.relNumber)
    }
}

pub(crate) unsafe fn scan_get_access_strategy(
    flag: bool,
    rel: *mut HostRel,
    flag2: bool,
    feed: *mut c_void,
    btrun_sz: u64,
) -> Result<(*mut BufferAccessStrategyData, *mut HostReadStream), SiftError> {
    // SAFETY: `rel` is a live relation and `feed` matches the read-stream callback.
    unsafe {
        pg_try_call(|| {
            let strat = if flag { GetAccessStrategy(BufferAccessStrategyType::BAS_BULKREAD) } else { ptr::null_mut() };
            let cb = if flag2 { f1a1_feed_next } else { f1a1_probe_next };
            let st = read_stream_begin_relation(
                READ_STREAM_MAINTENANCE as c_int,
                strat,
                rel.cast(),
                ForkNumber::MAIN_FORKNUM,
                Some(cb),
                feed,
                btrun_sz as usize,
            );
            (strat, st.cast())
        })
    }
}

pub(crate) fn read_stream_next_buffer(
    st: &mut HostReadStream,
    flag: bool,
) -> Result<(i32, bool, *mut c_void, u32), SiftError> {
    // SAFETY: `st` is an active `ReadStream`.
    unsafe {
        pg_try_call(|| {
            let mut pb: *mut c_void = ptr::null_mut();
            let buf =
                pg_read_stream_next_buffer(ptr::from_mut(st).cast(), if flag { &mut pb } else { ptr::null_mut() });
            let valid = buf != 0;
            let blk = if valid { BufferGetBlockNumber(buf) } else { 0 };
            (buf, valid, pb, blk)
        })
    }
}

pub(crate) fn read_stream_end(
    flag: bool,
    flag2: bool,
    rn: i32,
    st: Option<&mut HostReadStream>,
    strat: Option<&mut BufferAccessStrategyData>,
) -> Result<(), SiftError> {
    // SAFETY: caller passes valid buffer or stream/strategy handles.
    unsafe {
        pg_try_call(|| {
            if flag {
                ReleaseBuffer(rn);
            } else if flag2 {
                UnlockReleaseBuffer(rn);
            } else {
                if let Some(s) = st {
                    pg_read_stream_end(ptr::from_mut(s).cast());
                }
                if let Some(a) = strat {
                    FreeAccessStrategy(a);
                }
            }
        })
    }
}

pub(crate) fn instr_time_set_current(lo: u64, flag: bool, hi: u64) -> (u64, f64, u64) {
    // SAFETY: reads process clock, `pgBufferUsage`, and `pg_global_prng_state` on the backend thread.
    unsafe {
        #[repr(C)]
        struct Timespec {
            tv_sec: i64,
            tv_nsec: i64,
        }
        let mut ts = sift_pg_sys::pg::instr_time { ticks: 0 };
        let mut raw = Timespec { tv_sec: 0, tv_nsec: 0 };
        unsafe extern "C" {
            fn clock_gettime(clk_id: c_int, tp: *mut Timespec) -> c_int;
        }
        const CLOCK_MONOTONIC: c_int = if cfg!(target_os = "macos") { 6 } else { 1 };
        if clock_gettime(CLOCK_MONOTONIC, &mut raw) == 0 {
            ts.ticks = raw.tv_sec.wrapping_mul(1_000_000_000).wrapping_add(raw.tv_nsec);
        }
        let shared_read = pgBufferUsage.shared_blks_read as u64;
        let us = (ts.ticks as f64) / 1000.0;
        let rnd = if flag { pg_prng_uint64_range(&raw mut pg_global_prng_state, lo, hi) } else { 0 };
        (shared_read, us, rnd)
    }
}
