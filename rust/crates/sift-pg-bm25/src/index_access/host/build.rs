use crate::SiftSegEntry;
pub(crate) use crate::index_access::host::ranges::*;
pub(crate) use crate::index_access::host::scan::*;
use crate::index_access::requests::Request;
use crate::index_access::{guarded_call, requests};
use crate::seg_abi::CSiftScoreRef;
use crate::{SiftAnalyzerConfig, SiftTermFreq};
use core::ffi::{c_char, c_int, c_void};
use sift_abi::{HostMemCtx, HostRel, HostWriteTarget, SiftErrBuf, SiftStatus};
use sift_bm25::SIFT_MAX_FIELDS;
use sift_host::SiftError;
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct Bm25aRunMeta {
    pub ndocs: u64,
    pub sum_dl: u64,
    pub trailer: u64,
    pub maxdf: u64,
    pub maxblob: u64,
    pub dict: u64,
    pub level: i32,
    pub id: c_int,
    pub worker: c_int,
    pub nfields: c_int,
    pub is_spilled: bool,
    pub resident_bytes: usize,
    pub sum_fdl: [u64; SIFT_MAX_FIELDS],
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct Bm25aSharedInfo {
    pub nparticipants: c_int,
    pub budget: usize,
    pub scan_budget: usize,
    pub resident_budget: usize,
    pub unique_partitions: c_int,
    pub f21: bool,
    pub nworkers_launched: c_int,
    pub reltuples: f64,
    pub indexed: f64,
    pub peak_kb: c_int,
}
#[repr(C)]
#[derive(Debug, Default)]
pub(crate) struct BuildStorage {
    pub fs: *mut sift_abi::handles::FileSet,
    pub arena: *mut c_void,
    pub ref_p: *mut c_void,
    pub cut_ptr: *mut c_void,
    pub seg_ptr: *mut c_void,
    pub budget: usize,
    pub npart: c_int,
    pub f21: bool,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct Bm25aRangesInfo {
    pub seg_gen: c_int,
    pub closed: bool,
    pub nruns: c_int,
    pub nsegs: c_int,
    pub nranges: c_int,
    pub writers: c_int,
    pub stream: bool,
    pub external_fst: bool,
    pub writer_mem: usize,
    pub fst_estimate: u64,
    pub is_worker: bool,
    pub worker_num: c_int,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct Bm25aVarlenaInfo {
    pub kind: c_int,
    pub raw_size: c_int,
    pub ext_size: c_int,
    pub codec: c_int,
    pub toast_relid: u32,
    pub toast_valueid: u32,
    pub data_ptr: *const u8,
    pub data_len: c_int,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct Bm25aCScanPlanInfo {
    pub indexoid: u32,
    pub heapoid: u32,
    pub mode: c_int,
    pub k: i64,
    pub late_rows: i64,
    pub gate: f64,
    pub gate_to: f64,
    pub ties: bool,
    pub group_id: c_int,
    pub secure: bool,
    pub nqueries: c_int,
    pub nattrs: c_int,
    pub nsemi: c_int,
    pub nkeys: c_int,
    pub ncols: c_int,
    pub ngcols: c_int,
    pub has_quals: bool,
    pub has_cuts: bool,
    pub has_bitmap: bool,
    pub has_param_attrs: bool,
    pub explain_only: bool,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct Bm25aColDesc {
    pub kind: c_int,
    pub attno: c_int,
    pub gidx: c_int,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct Bm25aScanStats {
    pub has_plan: bool,
    pub searches: i64,
    pub sb_scanned: i64,
    pub blocks_scored: i64,
    pub blocks_skipped: i64,
    pub candidates: i64,
    pub verified: i64,
    pub heap_checks: i64,
    pub heap_pages: i64,
    pub has_filter: bool,
    pub filter_sbs: i64,
    pub filter_exact: i64,
    pub filter_lossy: i64,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct Bm25aHybridBatch {
    pub n: c_int,
    pub has_score: bool,
    pub tid: *const u64,
    pub live: *const u64,
    pub col_tag: *const u8,
    pub col_isnull: *const bool,
    pub col_s: *const *const c_char,
    pub col_slen: *const u32,
}
unsafe extern "C" {
    pub(crate) fn bm25a_build_storage(shared: *const c_void, out: *mut BuildStorage);
    #[cfg(feature = "testing")]
    static sift_test_blob_max: c_int;
    #[cfg(feature = "testing")]
    static sift_test_dict_max: c_int;
    pub(crate) fn bm25a_build_table_scan_try(
        heap: *mut HostRel,
        index: *mut HostRel,
        info: *mut sift_abi::PgIndexInfo,
        shared: *mut c_void,
        progress: bool,
        cb: unsafe extern "C" fn(*mut c_void, u32, u16, *mut u64, *mut bool, bool),
        cb_ctx: *mut c_void,
        reltuples_out: *mut f64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_ranges_exec_write_try(
    shared: *mut c_void,
    pcxt: *mut c_void,
    index: *mut HostRel,
    wt: *mut HostWriteTarget,
    runs: *mut *mut c_void,
    nruns: c_int,
    spool: bool,
    has_attrs: bool,
    ncuts: c_int,
    writers: c_int,
    seg_gen: u64,
    sref: *const CSiftScoreRef,
    _plan_opaque: *mut c_void,
    progress_cb: unsafe extern "C" fn(*mut c_void, u64),
    progress_arg: *mut c_void,
    entry_out: *mut SiftSegEntry,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::index_access::ranges_exec::ranges_exec_write_rs(
            shared,
            pcxt,
            index,
            wt,
            runs,
            nruns,
            spool,
            has_attrs,
            ncuts,
            writers,
            seg_gen,
            sref,
            progress_cb,
            progress_arg,
            entry_out,
            err,
        )
    }
}
/* ---- Build leaves (bm25a_leaf_build) ---- */
pub(crate) unsafe fn bm25a_build_check_heap_try(heap: *mut HostRel) -> Result<(), SiftError> {
    unsafe { requests::CheckHeap { heap: heap.cast() }.invoke() }?;
    Ok(())
}
pub(crate) unsafe fn bm25a_build_heap_reltuples(heap: *mut HostRel) -> f64 {
    // SAFETY: `heap` is a live `Relation`.
    unsafe {
        f64::from(sift_pg_base::sys::pg_pg_class_tuples(
            sift_pg_base::sys::pg_relation_class(heap.cast()),
        ))
    }
}
pub(crate) unsafe fn bm25a_build_index_info_par_workers(info: *mut sift_abi::PgIndexInfo) -> c_int {
    // SAFETY: `info` is a live `IndexInfo`.
    unsafe { sift_pg_base::sys::pg_iinfo_parallel_workers(info.cast()) }
}
pub(crate) unsafe fn bm25a_build_index_info_concurrent(info: *mut sift_abi::PgIndexInfo) -> bool {
    // SAFETY: `info` is a live `IndexInfo`.
    unsafe {
        info.byte_add(sift_pg_base::sys::pg_layout().index_concurrent)
            .cast::<bool>()
            .read()
    }
}
pub(crate) fn bm25a_build_progress_mem(scan_bytes: usize, budget: usize, spills: u64) {
    crate::bm25::sift_progress_build_mem(scan_bytes as u64, budget as u64, spills);
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_build_inv_create_try(
    budget: usize,
    scan_budget: usize,
    fill: usize,
    cxt: *mut HostMemCtx,
    positions: bool,
    f21: bool,
    attr_layout: u16,
    nfields: c_int,
) -> Result<*mut crate::inv_api::CSiftInvBuf, SiftError> {
    unsafe {
        guarded_call(|| {
            let inv = crate::inv_api::sift_inv_create(budget, cxt, positions);
            crate::inv_api::sift_inv_set_build_limit(inv, scan_budget, fill);
            crate::inv_api::sift_inv_f21(inv, f21);
            crate::inv_api::sift_inv_attrs(inv, attr_layout);
            if nfields > 0 {
                crate::inv_api::sift_inv_fields(inv, nfields);
            }
            inv
        })
    }
}
pub(crate) unsafe fn bm25a_build_inv_after(
    inv: *mut crate::inv_api::CSiftInvBuf,
    blk: u32,
    off: u16,
) -> bool {
    let tid: [u16; 3] = [(blk >> 16) as u16, (blk & 0xFFFF) as u16, off];
    unsafe { crate::inv_api::sift_inv_after(inv, tid.as_ptr().cast()) }
}
pub(crate) unsafe fn bm25a_build_inv_admit_try(
    inv: *mut crate::inv_api::CSiftInvBuf,
    terms: *const SiftTermFreq,
    n: c_int,
    avail: usize,
) -> Result<bool, SiftError> {
    unsafe { guarded_call(|| crate::inv_api::sift_inv_admit(inv, terms.cast_mut(), n, avail)) }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_build_inv_add_attrs_try(
    inv: *mut crate::inv_api::CSiftInvBuf,
    blk: u32,
    off: u16,
    terms: *const SiftTermFreq,
    n: c_int,
    dl: u32,
    attrs: *const i64,
    nulls: u8,
) -> Result<bool, SiftError> {
    let tid: [u16; 3] = [(blk >> 16) as u16, (blk & 0xFFFF) as u16, off];
    guarded_call(|| unsafe {
        crate::inv_api::sift_inv_add_attrs(
            inv,
            tid.as_ptr().cast(),
            terms.cast_mut(),
            n,
            dl,
            attrs,
            nulls,
        )
    })
}
pub(crate) unsafe fn bm25a_build_inv_spill_try(
    inv: *mut crate::inv_api::CSiftInvBuf,
    home: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    guarded_call(|| unsafe { crate::inv_api::sift_inv_spill_fileset(inv, home).cast() })
}
pub(crate) unsafe fn bm25a_build_analyzer_setup_try(
    anctx: *mut HostMemCtx,
    cfg: &SiftAnalyzerConfig,
    positions: bool,
    budget: usize,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        guarded_call(|| {
            let an = crate::analyze_api::sift_analyzer_create(cfg, anctx);
            crate::analyze::sift_analyzer_set_positions(an, positions);
            crate::analyze::sift_analyzer_set_build_budget(an, budget);
            an.cast()
        })
    }
}
pub(crate) unsafe fn bm25a_build_inv_write_tracked_try(
    inv: *mut crate::inv_api::CSiftInvBuf,
    wt: *mut HostWriteTarget,
    seg_gen: u64,
    sref: *const CSiftScoreRef,
    entry_out: &mut SiftSegEntry,
    cb: unsafe extern "C" fn(*mut c_void, u64),
    cb_arg: *mut c_void,
) -> Result<(), SiftError> {
    guarded_call(|| unsafe {
        crate::inv_api::sift_inv_write_tracked(inv, wt, seg_gen, sref, entry_out, Some(cb), cb_arg)
    })
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_build_runs_write_tracked_try(
    runs: *mut *mut c_void,
    n: c_int,
    budget: usize,
    wt: *mut HostWriteTarget,
    seg_gen: u64,
    sref: *const CSiftScoreRef,
    entry_out: *mut SiftSegEntry,
    cb: unsafe extern "C" fn(*mut c_void, u64),
    cb_arg: *mut c_void,
) -> Result<(), SiftError> {
    guarded_call(|| unsafe {
        crate::runs::entry::sift_runs_write_tracked(
            runs.cast(),
            n,
            budget,
            wt,
            seg_gen,
            sref,
            entry_out,
            Some(cb),
            cb_arg,
        )
    })
}
pub(crate) unsafe fn bm25a_build_analyzer_set_budget(an: *mut c_void, budget: usize) {
    unsafe { crate::analyze::sift_analyzer_set_build_budget(an.cast(), budget) };
}
pub(crate) unsafe fn bm25a_build_key_space(index: *mut HostRel) -> usize {
    // SAFETY: `index` is a live index `Relation` with valid `rd_index` and `rd_att`.
    unsafe {
        let rel = index.cast::<sift_pg_base::sys::RelationData>();
        let nkey =
            sift_pg_base::sys::pg_pg_index_nkeyatts(sift_pg_base::sys::pg_relation_index(rel));
        let desc = sift_pg_base::sys::pg_relation_desc(rel);
        for i in 0..(nkey.max(0) as usize) {
            let attr = sift_pg_base::sys::pg_tupdesc_full_attr(desc, i);
            let mut typmod = 0i32;
            let ty = sift_pg_base::pg::externs::getBaseTypeAndTypmod(
                sift_pg_base::sys::pg_att_type(attr),
                &raw mut typmod,
            );
            if ty == 3802 {
                return 256 * 1024;
            }
        }
        12 * 8192
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_build_doc_sizes_try(
    index: *mut HostRel,
    keys: *const c_void,
    values: *const u64,
    isnull: *const bool,
    raw_sizes: *mut usize,
    toast_sizes: *mut usize,
    ext_comp: *mut bool,
    nvalid_out: &mut c_int,
    convert_out: &mut bool,
) -> Result<(), SiftError> {
    let request = sift_pg_base::req!(requests::DocumentSizes; index: index.cast(), keys: keys.cast_mut().cast(), values: values.cast_mut().cast(), nulls: isnull.cast_mut().cast(), sizes: raw_sizes.cast(), columns: toast_sizes.cast(), output: ext_comp.cast());
    let a = unsafe { request.invoke() }?;
    *nvalid_out = a.count as c_int;
    *convert_out = a.external;
    Ok(())
}
pub(crate) unsafe fn bm25a_build_wt_finish_try(wt: *mut HostWriteTarget) -> Result<(), SiftError> {
    guarded_call(|| unsafe { crate::bm25::sift_wt_finish(wt) })
}
pub(crate) unsafe fn bm25a_build_publish_dir_try(
    index: *mut HostRel,
    segs: *const SiftSegEntry,
    nsegs: c_int,
) -> Result<(), SiftError> {
    unsafe {
        requests::PublishDirectory {
            count: i64::from(nsegs),
            index: index.cast(),
            segments: segs.cast_mut().cast(),
        }
        .invoke()
    }?;
    Ok(())
}
pub(crate) fn bm25a_build_result_alloc_try(
    heap_tuples: f64,
    index_tuples: f64,
) -> Result<*mut c_void, SiftError> {
    // SAFETY: `IndexBuildResult` is `{ double heap_tuples; double index_tuples; }`.
    guarded_call(|| unsafe {
        let p = crate::pg::server::MemoryContextAllocZero(crate::pg::mcxt_current(), 16)
            .cast::<[f64; 2]>();
        p.write([heap_tuples, index_tuples]);
        p.cast()
    })
}
pub(crate) fn bm25a_build_merge_limits(
    budget: usize,
    f21: bool,
    df_out: &mut u64,
    blob_out: &mut u64,
    dict_out: &mut u64,
    fanin_out: &mut c_int,
) {
    let default_cap = if f21 {
        256u64 << 30
    } else {
        u64::from(u32::MAX)
    };
    #[cfg(feature = "testing")]
    let (blob_cap, dict_cap) = unsafe {
        (
            if sift_test_blob_max > 0 {
                sift_test_blob_max as u64
            } else {
                default_cap
            },
            if sift_test_dict_max > 0 {
                sift_test_dict_max as u64
            } else {
                default_cap
            },
        )
    };
    #[cfg(not(feature = "testing"))]
    let (blob_cap, dict_cap) = (default_cap, default_cap);
    *df_out = crate::runs::entry::sift_seg_postings(budget);
    *blob_out = blob_cap;
    *dict_out = dict_cap;
    *fanin_out = crate::runs::sift_merge_fanin(budget);
}
pub(crate) unsafe fn bm25a_build_merge_to_run_try(
    runs: *mut *mut c_void,
    count: c_int,
    budget: usize,
    home: *mut c_void,
    out_run: &mut *mut c_void,
) -> Result<(), SiftError> {
    guarded_call(|| unsafe {
        *out_run =
            crate::runs::entry::sift_merge_to_run(runs.cast(), count, budget, home.cast()).cast()
    })
}
pub(crate) unsafe fn bm25a_build_shrink_runs_try(
    runs: *mut *mut c_void,
    n: c_int,
    target: c_int,
    budget: usize,
    home: *mut c_void,
) -> Result<c_int, SiftError> {
    guarded_call(|| unsafe {
        crate::runs::entry::sift_shrink_runs(runs.cast(), n, target, budget, home.cast())
    })
}
pub(crate) use crate::bm25::sift_par_divisor as bm25a_build_par_divisor;
pub(crate) unsafe fn bm25a_build_shared_info(
    shared: *const c_void,
    ldr: *const sift_abi::HostParallelLeader,
    out: *mut Bm25aSharedInfo,
) {
    let a = requests::SharedInfo {
        shared: shared.cast_mut().cast(),
        leader: ldr.cast_mut().cast(),
        info: out.cast(),
    };
    unsafe { a.invoke_infallible() };
}
pub(crate) unsafe fn bm25a_build_par_add_counts(shared: *mut c_void, reltuples: f64, indexed: f64) {
    let a =
        sift_pg_base::req!(requests::AddCounts; tuples: reltuples, indexed, shared: shared.cast());
    unsafe { a.invoke_infallible() };
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_build_worker_begin_try(
    seg: *mut c_void,
    toc: *mut c_void,
    out_w: &mut *mut c_void,
    out_shared: &mut *mut c_void,
    out_part: &mut *mut c_void,
    out_heap: &mut *mut HostRel,
    out_index: &mut *mut HostRel,
    out_info: &mut *mut c_void,
    worker_num_out: &mut c_int,
) -> Result<(), SiftError> {
    let request = sift_pg_base::req!(requests::BeginWorker; segment: seg.cast(), toc: toc.cast());
    let a = unsafe { request.invoke() }?;
    *out_w = a.worker.cast();
    *out_shared = a.shared.cast();
    *out_part = a.part.cast();
    *out_heap = a.heap.cast();
    *out_index = a.index.cast();
    *out_info = a.info.cast();
    *worker_num_out = a.worker_id as c_int;
    Ok(())
}
pub(crate) unsafe fn bm25a_build_worker_end_try(w: *mut c_void) -> Result<(), SiftError> {
    guarded_call(|| unsafe { crate::bm25::sift_par_worker_end(w.cast()) })
}
