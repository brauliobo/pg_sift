use crate::SiftSegEntry;
use crate::index_access::guarded_call;
pub(crate) use crate::index_access::host::ranges::*;
pub(crate) use crate::index_access::host::scan::*;
use crate::index_access::host::system::Bm25aCall;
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
    pub fs: *mut c_void,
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
    pub(crate) fn bm25a_leaf_build(
        op: c_int,
        a: *mut Bm25aCall,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn bm25a_leaf_extract(
        op: c_int,
        a: *mut Bm25aCall,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn bm25a_build_storage(shared: *const c_void, out: *mut BuildStorage);
    pub(crate) fn bm25a_leaf_ranges(
        op: c_int,
        a: *mut Bm25aCall,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    #[cfg(feature = "testing")]
    static sift_test_blob_max: c_int;
    #[cfg(feature = "testing")]
    static sift_test_dict_max: c_int;
    pub(crate) fn bm25a_build_table_scan_try(
        heap: *mut HostRel,
        index: *mut HostRel,
        info: *mut c_void,
        shared: *mut c_void,
        progress: bool,
        cb: unsafe extern "C" fn(*mut c_void, u32, u16, *mut u64, *mut bool, bool),
        cb_ctx: *mut c_void,
        reltuples_out: *mut f64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
pub(crate) struct Bm25aRangesExecWriteTryArgs<'a0> {
    pub(crate) shared: *mut c_void,
    pub(crate) pcxt: *mut c_void,
    pub(crate) index: *mut HostRel,
    pub(crate) wt: *mut HostWriteTarget,
    pub(crate) runs: *mut *mut c_void,
    pub(crate) nruns: c_int,
    pub(crate) spool: bool,
    pub(crate) has_attrs: bool,
    pub(crate) ncuts: c_int,
    pub(crate) writers: c_int,
    pub(crate) seg_gen: u64,
    pub(crate) sref: *const CSiftScoreRef,
    pub(crate) _plan_opaque: *mut c_void,
    pub(crate) progress_cb: unsafe extern "C" fn(*mut c_void, u64),
    pub(crate) progress_arg: *mut c_void,
    pub(crate) entry_out: *mut SiftSegEntry,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn bm25a_ranges_exec_write_try(
    Bm25aRangesExecWriteTryArgs {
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
        _plan_opaque,
        progress_cb,
        progress_arg,
        entry_out,
        err,
    }: Bm25aRangesExecWriteTryArgs<'_>,
) -> SiftStatus {
    unsafe {
        crate::index_access::ranges_exec::ranges_exec_write_rs(
            crate::index_access::ranges_exec::RangesExecWriteRsArgs {
                sh: shared,
                pcxt,
                idx: index,
                wt,
                runs,
                nruns,
                spool,
                has_attrs,
                ncuts,
                writers,
                seg_gen,
                sref,
                pcb: progress_cb,
                parg: progress_arg,
                entry: entry_out,
                err,
            },
        )
    }
}
/* ---- Build leaves (bm25a_leaf_build) ---- */
pub(crate) unsafe fn bm25a_build_check_heap_try(heap: *mut HostRel) -> Result<(), SiftError> {
    unsafe { Bm25aCall::new((heap,)).invoke(bm25a_leaf_build, 0) }?;
    Ok(())
}
pub(crate) unsafe fn bm25a_build_heap_reltuples(heap: *mut HostRel) -> f64 {
    let a = Bm25aCall::new((heap,));
    unsafe { a.invoke_infallible(bm25a_leaf_build, 1).f[0] }
}
pub(crate) unsafe fn bm25a_build_index_info_par_workers(info: *mut c_void) -> c_int {
    let a = Bm25aCall::new((info,));
    unsafe { a.invoke_infallible(bm25a_leaf_build, 2).i[0] as i32 }
}
pub(crate) unsafe fn bm25a_build_index_info_concurrent(info: *mut c_void) -> bool {
    let a = Bm25aCall::new((info,));
    unsafe { a.invoke_infallible(bm25a_leaf_build, 2).b[0] }
}
pub(crate) fn bm25a_build_progress_mem(scan_bytes: usize, budget: usize, spills: u64) {
    crate::bm25::sift_progress_build_mem(scan_bytes as u64, budget as u64, spills);
}
pub(crate) struct Bm25aBuildInvCreateTryArgs {
    pub(crate) budget: usize,
    pub(crate) scan_budget: usize,
    pub(crate) fill: usize,
    pub(crate) cxt: *mut HostMemCtx,
    pub(crate) positions: bool,
    pub(crate) f21: bool,
    pub(crate) attr_layout: u16,
    pub(crate) nfields: c_int,
}
pub(crate) unsafe fn bm25a_build_inv_create_try(
    Bm25aBuildInvCreateTryArgs {
        budget,
        scan_budget,
        fill,
        cxt,
        positions,
        f21,
        attr_layout,
        nfields,
    }: Bm25aBuildInvCreateTryArgs,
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
pub(crate) struct Bm25aBuildInvAddAttrsTryArgs {
    pub(crate) inv: *mut crate::inv_api::CSiftInvBuf,
    pub(crate) blk: u32,
    pub(crate) off: u16,
    pub(crate) terms: *const SiftTermFreq,
    pub(crate) n: c_int,
    pub(crate) dl: u32,
    pub(crate) attrs: *const i64,
    pub(crate) nulls: u8,
}
pub(crate) unsafe fn bm25a_build_inv_add_attrs_try(
    Bm25aBuildInvAddAttrsTryArgs {
        inv,
        blk,
        off,
        terms,
        n,
        dl,
        attrs,
        nulls,
    }: Bm25aBuildInvAddAttrsTryArgs,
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
pub(crate) struct Bm25aBuildRunsWriteTrackedTryArgs {
    pub(crate) runs: *mut *mut c_void,
    pub(crate) n: c_int,
    pub(crate) budget: usize,
    pub(crate) wt: *mut HostWriteTarget,
    pub(crate) seg_gen: u64,
    pub(crate) sref: *const CSiftScoreRef,
    pub(crate) entry_out: *mut SiftSegEntry,
    pub(crate) cb: unsafe extern "C" fn(*mut c_void, u64),
    pub(crate) cb_arg: *mut c_void,
}
pub(crate) unsafe fn bm25a_build_runs_write_tracked_try(
    Bm25aBuildRunsWriteTrackedTryArgs {
        runs,
        n,
        budget,
        wt,
        seg_gen,
        sref,
        entry_out,
        cb,
        cb_arg,
    }: Bm25aBuildRunsWriteTrackedTryArgs,
) -> Result<(), SiftError> {
    guarded_call(|| unsafe {
        crate::runs::entry::sift_runs_write_tracked(crate::runs::entry::SiftRunsWriteTrackedArgs {
            runs: runs.cast(),
            nruns: n,
            budget,
            wt,
            seg_gen,
            ref_p: sref,
            entry: entry_out,
            progress: Some(cb),
            arg: cb_arg,
        })
    })
}
pub(crate) unsafe fn bm25a_build_analyzer_set_budget(an: *mut c_void, budget: usize) {
    unsafe { crate::analyze::sift_analyzer_set_build_budget(an.cast(), budget) };
}
pub(crate) unsafe fn bm25a_build_key_space(index: *mut HostRel) -> usize {
    let a = Bm25aCall::new((index,));
    unsafe { a.invoke_infallible(bm25a_leaf_build, 22).u[0] as usize }
}
pub(crate) struct Bm25aBuildDocSizesTryArgs<'a0, 'a1> {
    pub(crate) index: *mut HostRel,
    pub(crate) keys: *const c_void,
    pub(crate) values: *const u64,
    pub(crate) isnull: *const bool,
    pub(crate) raw_sizes: *mut usize,
    pub(crate) toast_sizes: *mut usize,
    pub(crate) ext_comp: *mut bool,
    pub(crate) nvalid_out: &'a0 mut c_int,
    pub(crate) convert_out: &'a1 mut bool,
}
pub(crate) unsafe fn bm25a_build_doc_sizes_try(
    Bm25aBuildDocSizesTryArgs {
        index,
        keys,
        values,
        isnull,
        raw_sizes,
        toast_sizes,
        ext_comp,
        nvalid_out,
        convert_out,
    }: Bm25aBuildDocSizesTryArgs<'_, '_>,
) -> Result<(), SiftError> {
    let a = unsafe {
        Bm25aCall::new((
            index,
            keys.cast_mut(),
            values.cast_mut(),
            isnull.cast_mut(),
            raw_sizes,
            toast_sizes,
            ext_comp,
        ))
        .invoke(bm25a_leaf_build, 23)
    }?;
    *nvalid_out = a.i[0] as i32;
    *convert_out = a.b[0];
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
        Bm25aCall::new((index, segs.cast_mut()))
            .ints([i64::from(nsegs)])
            .invoke(bm25a_leaf_build, 26)
    }?;
    Ok(())
}
pub(crate) fn bm25a_build_result_alloc_try(
    heap_tuples: f64,
    index_tuples: f64,
) -> Result<*mut c_void, SiftError> {
    let a = unsafe {
        Bm25aCall::new(())
            .floats([heap_tuples, index_tuples])
            .invoke(bm25a_leaf_build, 27)
    }?;
    Ok(a.p[0])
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
    let a = Bm25aCall::new((shared.cast_mut(), ldr.cast_mut(), out));
    unsafe { a.invoke_infallible(bm25a_leaf_build, 40) };
}
pub(crate) unsafe fn bm25a_build_par_add_counts(shared: *mut c_void, reltuples: f64, indexed: f64) {
    let a = Bm25aCall::new((shared,)).floats([reltuples, indexed]);
    unsafe { a.invoke_infallible(bm25a_leaf_build, 41) };
}
pub(crate) struct Bm25aBuildWorkerBeginTryArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6> {
    pub(crate) seg: *mut c_void,
    pub(crate) toc: *mut c_void,
    pub(crate) out_w: &'a0 mut *mut c_void,
    pub(crate) out_shared: &'a1 mut *mut c_void,
    pub(crate) out_part: &'a2 mut *mut c_void,
    pub(crate) out_heap: &'a3 mut *mut HostRel,
    pub(crate) out_index: &'a4 mut *mut HostRel,
    pub(crate) out_info: &'a5 mut *mut c_void,
    pub(crate) worker_num_out: &'a6 mut c_int,
}
pub(crate) unsafe fn bm25a_build_worker_begin_try(
    Bm25aBuildWorkerBeginTryArgs {
        seg,
        toc,
        out_w,
        out_shared,
        out_part,
        out_heap,
        out_index,
        out_info,
        worker_num_out,
    }: Bm25aBuildWorkerBeginTryArgs<'_, '_, '_, '_, '_, '_, '_>,
) -> Result<(), SiftError> {
    let a = unsafe { Bm25aCall::new((seg, toc)).invoke(bm25a_leaf_build, 44) }?;
    *out_w = a.p[2];
    *out_shared = a.p[3];
    *out_part = a.p[4];
    *out_heap = a.p[5].cast();
    *out_index = a.p[6].cast();
    *out_info = a.p[7];
    *worker_num_out = a.i[0] as i32;
    Ok(())
}
pub(crate) unsafe fn bm25a_build_worker_end_try(w: *mut c_void) -> Result<(), SiftError> {
    guarded_call(|| unsafe { crate::bm25::sift_par_worker_end(w) })
}
/* ---- Extract & Ranges leaves (bm25a_leaf_extract, bm25a_leaf_ranges) ---- */
