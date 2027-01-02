pub(crate) use crate::abi::consts::{
    SIFT_MEM_MIN_MAINT_BYTES, SIFT_SEG_SCOPE, SIFT_WRITE_BULK, SIFT_WRITE_INIT, SIFT_WRITE_SHARED,
};
pub(crate) use crate::abi::consts_shared::{SIFT_JOURNAL_DEFER, SIFT_JOURNAL_EMPTY, SIFT_JOURNAL_PLAIN};
use crate::abi::pg_req::{ParallelWorker, RootDescriptor, RootFormat, RootOptions, RootVerify};
use crate::amscan::ord_merge::{sift_rs_gbuf_evict, sift_rs_gbuf_oldest};
use crate::amscan::pg::status_from_res;
use crate::amscan::pg_ord_hooks::{adjust_indexes_impl, set_rel_pathlist_impl};
use crate::bm25::SiftSegEntry;
use crate::build::choices::sift_rs_scope_refuse;
use crate::build::choices_orch::{ScanSums, scan_report};
use crate::build::open_orch::ColOpenRs;
use crate::build::pg::btree::{btree_feed_next_cb, btree_old_pgclass_cb, btree_probe_next_cb};
use crate::build::pg::choices_par::sift_colb_peak_note;
use crate::build::run::sift_rs_col_ambuildphasename;
pub(crate) use crate::build::{SIFT_COL_PHASE_SCAN, SIFT_COL_PHASE_WRITE};
use crate::core::SiftColBatchC;
use crate::core::batch::SiftColRowC;
use crate::dml::c_prims::ChildCtx;
use crate::leaf::pg;
pub(crate) use crate::maint::merge::exec::{SIFT_SB_PAGES, SIFT_SEG_ROOTS};
use crate::pagg::types::SiftCPaggSpecC;
use crate::root::pg_callbacks::{rel_meta_info, xid_op};
use crate::scope::fill::SiftScopeFillHeadC;
pub(crate) use crate::seg::SIFT_SB_SHIFT;
use crate::seg_write::begin::SegWriter;
use crate::table::col::api::SiftColSchema;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_abi::handles::SiftColRel;
pub(crate) use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg::McxtRef;
pub(crate) use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::build_scan::{BuildRows, BuildScan};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg_leaf;
use sift_pg_base::sys::pg::IndexBuildResult;
pub(crate) type BuildResult = NonNull<IndexBuildResult>;
pub(crate) const SIFT_DIR_WIDE_MAX_I32: i32 = crate::consts::SIFT_DIR_WIDE_MAX as i32;
pub(crate) use sift_f1_store::build_pg_ops_records::{
    BuildEnvInfo, F1_PROGRESS_SUBPHASE, F1_PROGRESS_TUPLES_DONE, F1_ROWFILE_BLOCK_MAX, F1_ROWFILE_BLOCK_MIN,
    PROGRESS_SCAN_BLOCKS_DONE, PROGRESS_SCAN_BLOCKS_TOTAL, SCOPE_ROWS_FACTOR, SIFT_COL_BUILD_RUNS,
    SIFT_TEST_PHASE_COL_BUILD_SCAN, SIFT_TEST_PHASE_COL_BUILD_WRITE, SIFT_TEST_PHASE_COL_TAIL,
};
pub(crate) fn build_env_info() -> BuildEnvInfo {
    let r = pg::build_env_info();
    let (maintenance_work_mem, nbuffers, min_parallel_table_scan_size, ..) = r;
    BuildEnvInfo {
        maintenance_work_mem,
        nbuffers,
        min_parallel_table_scan_size,
        journal_empty: r.3,
        col_building: r.4,
        max_alloc_size: r.5 as usize,
        scan_sum_off: r.6 as usize,
    }
}
#[derive(Copy, Clone)]
pub(crate) struct ColRelInfo {
    pub cr: NonNull<SiftColRel>,
    pub schema: NonNull<SiftColSchema>,
    pub pagg: NonNull<SiftCPaggSpecC>,
    pub cut: NonNull<c_int>,
    pub ncut_ptr: NonNull<c_int>,
    pub policy: Option<NonNull<crate::table::col::dict_ser::SiftCcPolicyC>>,
    pub scope_leaf: NonNull<[c_int]>,
    pub scope_cols: NonNull<[[bool; crate::pagg::types::SIFT_COL_MAX_COLS]]>,
    pub nscope: c_int,
    pub ncols: c_int,
    pub ncut: c_int,
    pub nconn: c_int,
    pub track: bool,
    pub key_cut: bool,
}
impl ColRelInfo {
    pub(crate) fn schema(&self) -> &SiftColSchema {
        unsafe { self.schema.as_ref() }
    }
    pub(crate) fn preagg(&self) -> &SiftCPaggSpecC {
        unsafe { self.pagg.as_ref() }
    }
    pub(crate) fn scope_leaf(&self, scope: usize) -> c_int {
        unsafe { self.scope_leaf.as_ref()[scope] }
    }
    pub(crate) fn policy(&self) -> Option<&[crate::table::col::dict_ser::SiftCcPolicyC]> {
        self.policy.map(|p| unsafe { crate::guard::opt_slice(p.as_ptr(), self.schema().ncols()) })
    }
    pub(crate) fn cut(&self) -> &[c_int] {
        unsafe { sift_pg_base::guard::opt_slice(self.cut.as_ptr(), self.ncut.max(0) as usize) }
    }
}
pub(crate) fn col_rel_info(index: &HostRel, private_cx: Option<McxtRef<'_>>) -> Result<ColRelInfo, SiftError> {
    let cx_p = private_cx.map_or(ptr::null_mut(), |m| m.as_ptr());
    let mut r = pg_leaf!(RootOptions; i32s_0: 2, p0: index.as_ptr(), p1: cx_p, b0: private_cx.is_some());
    unsafe {
        r.try_call()?;
        Ok(ColRelInfo {
            cr: NonNull::new(r.p2.cast()).ok_or_else(|| SiftError::invariant("missing column relation"))?,
            schema: NonNull::new(r.p3.cast()).ok_or_else(|| SiftError::invariant("missing column schema"))?,
            pagg: NonNull::new(r.p4.cast()).ok_or_else(|| SiftError::invariant("missing Format 1 preaggregation"))?,
            cut: NonNull::new(r.p5.cast()).ok_or_else(|| SiftError::invariant("missing Format 1 cut"))?,
            ncut_ptr: NonNull::new(r.p6.cast()).ok_or_else(|| SiftError::invariant("missing Format 1 cut count"))?,
            policy: NonNull::new(r.p11.cast()),
            scope_leaf: NonNull::from(sift_pg_base::guard::opt_slice(r.p9.cast(), r.i32s_3 as usize)),
            scope_cols: NonNull::from(sift_pg_base::guard::opt_slice(r.p10.cast(), r.i32s_3 as usize)),
            nscope: r.i32s_3,
            ncols: r.i32s_5,
            ncut: r.u32s_0 as i32,
            nconn: r.u32s_1 as i32,
            track: r.b2,
            key_cut: r.b5,
        })
    }
}
pub(crate) fn run_worker_leaf(op: ParallelWorker) -> Result<ParallelWorker, SiftError> {
    unsafe { op.try_run() }
}
pub(crate) fn run_root_format(op: RootFormat) -> Result<RootFormat, SiftError> {
    unsafe { op.try_run() }
}
pub(crate) fn run_root_desc(op: RootDescriptor) -> Result<RootDescriptor, SiftError> {
    unsafe { op.try_run() }
}
pub(crate) fn run_root_arg(
    op: crate::abi::pg_req::RootArgument,
) -> Result<crate::abi::pg_req::RootArgument, SiftError> {
    unsafe { op.try_run() }
}
pub(crate) fn pg_make_row(
    col_rel: &SiftColRel,
    tid: &CItemPointerData,
    values: &[usize],
    nulls: &[bool],
    row: &mut SiftColRowC,
    mcxt: &HostMemCtx,
) -> Result<(), SiftError> {
    let mut r = pg_leaf!(RootVerify; i32s_0: 6, p1: col_rel.as_ptr(), p2: ptr::from_ref(tid).cast_mut(), p3: values.as_ptr().cast_mut(), p4: nulls.as_ptr().cast_mut(), p5: ptr::from_mut(row), p6: mcxt.as_ptr());
    unsafe { r.try_call() }
}
pub(crate) fn pg_test_phase_wait(phase: i32) -> Result<(), SiftError> {
    pg::wait_phase(phase).map(drop)
}
pub(crate) fn pg_progress_update(param: i32, val: i64) -> Result<(), SiftError> {
    unsafe { pg::progress_update(param, val) }
}
pub(crate) fn pg_progress_incr(param: i32, delta: i64) -> Result<(), SiftError> {
    unsafe { pg::progress_increment(param, delta) }
}
pub(crate) use pg::build_heap_total as pg_build_heap_total;
pub(crate) fn pg_wt_begin(index: &HostRel, mode: i32) -> Result<&sift_abi::HostWriteTarget, SiftError> {
    unsafe {
        pg::wt_begin(index.as_ptr().cast(), mode)?
            .cast::<sift_abi::HostWriteTarget>()
            .as_ref()
            .ok_or_else(|| SiftError::invariant("missing build write target"))
    }
}
pub(crate) use pg::wt_finish as pg_wt_finish;
pub(crate) fn pg_mem_budget(parts: i32) -> Result<usize, SiftError> {
    Ok(pg::maint_budget(parts, 1)? as usize)
}
pub(crate) use crate::leaf::segment_callbacks::{pg_mem_assert_within, pg_mem_init_sub};
pub(crate) fn pg_rel_nblocks(rel: &HostRel) -> Result<u32, SiftError> {
    let r = run_root_format(pg_leaf!(RootFormat; i32s_0: 14, p0: rel.as_ptr()))?;
    Ok(r.u32s_1)
}
use crate::root::chunk_spool::{SiftChunkPlanRs, SiftChunkSpoolRs};
use crate::root::rowfile::PackedRowFile;
use core::ptr::NonNull;
pub(crate) enum SpillStorage {
    Chunks { plan: Box<SiftChunkPlanRs>, chunks: Vec<Option<NonNull<SiftChunkSpoolRs>>> },
    Files(Vec<NonNull<PackedRowFile<'static>>>),
}
pub(crate) struct ColSpill {
    pub g: crate::build::ColRangesC,
    pub storage: SpillStorage,
    pub rows: Vec<u64>,
    pub cx: sift_pg_base::pg::PgMemCtx<'static>,
}
pub(crate) struct ColBuild<'i> {
    pub index: &'i HostRel,
    pub r: ColRelInfo,
    pub pagecxt: ChildCtx<'static>,
    pub tmpcxt: ChildCtx<'static>,
    pub heldcxt: Option<ChildCtx<'static>>,
    pub wt: &'i sift_abi::HostWriteTarget,
    pub(crate) w: Option<SegWriter<'static>>,
    pub fill: Option<NonNull<crate::abi::bm::SiftColFillC>>,
    pub sfill: Option<NonNull<SiftScopeFillHeadC>>,
    pub batch: NonNull<SiftColBatchC>,
    pub held: Vec<NonNull<SiftColBatchC>>,
    pub held_rows: u64,
    pub trimmed: usize,
    pub rows: Vec<SiftColRowC>,
    pub page: u32,
    pub pages_seen: u64,
    pub indexed: f64,
    pub reported: f64,
    pub segs: Vec<SiftSegEntry>,
    pub segcap: usize,
    pub shared: bool,
    pub metagen: bool,
    pub budget: usize,
    pub run_cap: usize,
    pub maxruns: c_int,
    pub lvl: Vec<u8>,
    pub total_rows: u64,
    pub entries: u64,
    pub share: u64,
    pub heap_pages: u32,
    pub aim: u32,
    pub unit_base: u32,
    pub spill_aim: u32,
    pub spill_run_rows: u64,
    pub spill_tried: bool,
    pub spill_final: bool,
    pub open: Option<Box<ColOpenRs>>,
    pub spill: Option<Box<ColSpill>>,
    pub ksample: Vec<i64>,
    pub btree: u32,
    pub scope_leaf: c_int,
    pub nscope: c_int,
    pub scopes: Vec<Box<ColBuild<'i>>>,
    pub cxt: sift_pg_base::pg::PgMemCtx<'static>,
}
impl ColBuild<'_> {
    pub(crate) fn replace_batch(&mut self) -> Result<(), SiftError> {
        self.batch = NonNull::new(unsafe {
            crate::core::batch::sift_cbatch_create(self.held_context()?.as_ptr(), self.r.schema.as_ptr())
        })
        .ok_or_else(|| SiftError::invariant("missing build batch"))?;
        Ok(())
    }

    pub(crate) fn held_context(&self) -> Result<McxtRef<'_>, SiftError> {
        self.heldcxt.as_ref().map(|cx| cx.mcxt()).ok_or_else(|| SiftError::invariant("missing held context"))
    }
}
pub(crate) fn sift_r3_bld_publish_dir(
    index: &HostRel,
    segs: &mut [SiftSegEntry],
    stamped: bool,
) -> Result<(), SiftError> {
    unsafe {
        let no_roots = crate::col::shred::abi::sift_test_no_roots;
        let roots_flag = if no_roots { 0 } else { SIFT_SEG_ROOTS };
        for s in segs.iter_mut() {
            s.flags |= roots_flag;
        }
        if stamped {
            let next = xid_op(3)?;
            for s in segs.iter_mut() {
                pg::seg_set_xstamp(ptr::from_mut(s).cast(), next)?;
            }
        }
        pg::publish_segments(segs.as_mut_ptr().cast(), segs.len() as c_int, index.as_ptr().cast())
    }
}
pub(crate) fn sift_r3_bld_init_meta(index: &HostRel, is_empty: bool) -> Result<(), SiftError> {
    let wt = pg_wt_begin(index, if is_empty { SIFT_WRITE_INIT } else { SIFT_WRITE_BULK })?;
    let cr = col_rel_info(index, None)?;
    unsafe {
        let hash = cr.schema().hash;
        pg::store_init_meta_ex(wt.as_ptr().cast(), hash)?;
        pg_wt_finish(wt.as_ptr().cast())
    }
}
pub(crate) fn sift_r3_bld_segs_bound(index: &HostRel, nsbs: u32) -> Result<c_int, SiftError> {
    let cr = col_rel_info(index, None)?;
    let base = if cr.key_cut { SIFT_COL_BUILD_RUNS } else { u64::from(nsbs) };
    let tot = base.saturating_add((cr.nscope as u64).saturating_mul(SIFT_COL_BUILD_RUNS));
    Ok(tot.min(SIFT_DIR_WIDE_MAX_I32 as u64) as i32)
}
pub(crate) fn colb_scan_watch(acc: Option<&sift_abi::handles::ColScanAcc>) {
    unsafe {
        let _ = pg::colb_scan_watch(acc.map_or(ptr::null_mut(), |a| a.as_ptr()).cast());
    };
}
pub(crate) fn colb_scan_report(index: &HostRel, acc: &sift_abi::handles::ColScanAcc) -> Result<(), SiftError> {
    unsafe {
        let env = build_env_info();
        let rtd = pg_leaf!(RootDescriptor; i32s_0: 0, p0: index.as_ptr()).try_run()?;
        let natts = rtd.i32s_2;
        let sums = &*acc.as_ptr().byte_add(env.scan_sum_off).cast::<ScanSums>();
        let Some((nlz4, nkept, det)) = scan_report(natts, sums, |leaf| {
            let mut r = pg_leaf!(RootDescriptor; i32s_0: leaf + 1, p0: index.as_ptr());
            r.try_call()?;
            let mut rq = pg_leaf!(ParallelWorker; i32s_0: 1, i32s_1: 0, i32s_2: 1, p0: r.p1);
            rq.try_call()?;
            Ok(sift_pg_base::guard::cstr_or_empty(rq.p1.cast()).to_owned())
        })?
        else {
            return Ok(());
        };
        let rm = rel_meta_info(index)?;
        let inm = rm.name.to_str().unwrap_or("");
        let tot = nlz4 + nkept;
        let pl = if tot == 1 { "" } else { "s" };
        let msg = format!(
            "sift_col index \"{inm}\": compression = 'auto' takes lz4 for {nlz4} and keeps zstd for {nkept} of the {tot} text column{pl}: {det}"
        );
        let cm = crate::root::pg_callbacks::cstr_of(&msg);

        pg::build_log(false, cm.as_ptr().cast())?;

        Ok(())
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f1a1_cb(
    id: u32,
    a: Option<PgRef<'_, c_void>>,
    b: Option<PgRef<'_, c_void>>,
    c: Option<PgRef<'_, c_void>>,
    d: Option<PgRef<'_, c_void>>,
    u: u64,
) -> u64 {
    let raw = |p: Option<PgRef<'_, c_void>>| p.map_or(ptr::null_mut(), PgRef::as_ptr);
    let (a, b, c, d) = (raw(a), raw(b), raw(c), raw(d));
    unsafe {
        match id {
            0 => sift_rs_gbuf_oldest(),
            2 => u64::from(sift_rs_gbuf_evict()),
            6 => u64::from(btree_probe_next_cb(&mut *a.cast())),
            8 => {
                sift_colb_peak_note();
                0
            }
            14 => {
                btree_old_pgclass_cb(&mut *a.cast(), b as usize as u32, c as usize as u32, d as usize as u64, u);
                0
            }
            _ => 0,
        }
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f1a1_cb_try(
    id: u32,
    a: Option<PgRef<'_, c_void>>,
    b: Option<PgRef<'_, c_void>>,
    _c: Option<PgRef<'_, c_void>>,
    _d: Option<PgRef<'_, c_void>>,
    _u: u64,
    out: Option<&mut u64>,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let (a, b, out) = (
        a.map_or(ptr::null_mut(), PgRef::as_ptr),
        b.map_or(ptr::null_mut(), PgRef::as_ptr),
        out.map_or(ptr::null_mut(), ptr::from_mut),
    );
    unsafe {
        let res = (|| -> Result<u64, SiftError> {
            match id {
                1 => adjust_indexes_impl(&*a.cast(), &*b.cast::<sift_abi::HostRel>()).map(|_| 0),
                7 => {
                    let feed = &mut *a.cast::<crate::build::pg::btree::BtFeed>();
                    let page = sift_pg_base::guard::opt_slice_mut(b.cast(), feed.page_len());
                    Ok(u64::from(btree_feed_next_cb(feed, page)?))
                }
                13 => {
                    set_rel_pathlist_impl(&*a.cast(), &*b.cast::<sift_abi::HostRel>())?;
                    Ok(0)
                }
                _ => Ok(0),
            }
        })();
        match res {
            Ok(v) => {
                sift_pg_base::guard::write_opt(out, v);
                SiftStatus::Ok
            }
            Err(e) => status_from_res(Err(e), &mut *err),
        }
    }
}
pub extern "C" fn sift_col_ambuildphasename(phase: i64) -> *mut c_char {
    sift_rs_col_ambuildphasename(phase).map_or(ptr::null_mut(), |name| name.as_ptr().cast_mut())
}
pub extern "C" fn sift_col_ambuild(
    heap: &HostRel,
    index: &HostRel,
    info: &sift_abi::PgIndexInfo,
) -> *mut IndexBuildResult {
    let mut out = ptr::null_mut();
    unsafe {
        let outer = build_env_info().col_building;
        pg_global::result(|| {
            use sift_pg_base::pg::RelFields;
            pg::col_ambuild(index.oid());
            let result =
                sift_pg_base::pg::pg_try_call(|| crate::build::driver::ambuild_impl(heap, index, info)).flatten();
            pg::col_ambuild(outer);
            out = result?.as_ptr();
            Ok(())
        });
    }
    out.cast()
}
pub extern "C" fn sift_col_ambuildempty(index: &HostRel) {
    crate::common::global_result(|| sift_r3_bld_init_meta(index, true));
}
pub extern "C" fn sift_scope_refuse(
    what: Option<PgRef<'_, c_char>>,
    limit: f64,
    entries: u64,
    rows: u64,
    estimated: bool,
    before: f64,
    added: f64,
) {
    crate::common::global_result(|| {
        let what = unsafe { sift_pg_base::guard::cstr_or_empty(what.map_or(ptr::null(), |p| p.as_ptr().cast_const())) };
        sift_rs_scope_refuse(what, limit, entries, rows, estimated, before, added)
    });
}
/// What an index build scan reads.
pub(crate) enum ScanRange {
    Whole,
    Blocks(u32, u32),
    /// The part of a parallel build that this scan of the table has.
    Shared(*mut sift_pg_sys::pg::TableScanDescData),
}
/// Feeds the rows of `heap` for `index` to `rows`.
pub(crate) fn index_build_scan<T: BuildRows>(
    heap: &HostRel,
    index: &HostRel,
    info: &sift_abi::PgIndexInfo,
    rows: &mut T,
    range: ScanRange,
) -> Result<f64, SiftError> {
    let (scan, first, count, allow_sync, progress) = match range {
        ScanRange::Whole => (ptr::null_mut(), 0, INVALID_BLOCK_NUMBER, false, true),
        ScanRange::Blocks(first, count) => (ptr::null_mut(), first, count, false, false),
        ScanRange::Shared(scan) => (scan, 0, INVALID_BLOCK_NUMBER, true, false),
    };
    let mut state = BuildScan::new(rows, index);
    let (callback, arg) = state.callback();
    // SAFETY: the relations are open, `arg` stays borrowed through the call, and `scan` is null or a scan of `heap`.
    unsafe {
        pg::index_build_scan(
            heap.as_ptr(),
            index.as_ptr().cast(),
            info.as_ptr(),
            callback,
            arg,
            scan.cast(),
            first,
            count,
            allow_sync,
            progress,
        )
    }
}
