//! Build, Extract, and Ranges leaf wrappers over `bm25a_leaf_build` and `bm25a_leaf_ranges`
//! in `src/host_pg/bm25_pg_a_ext.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_bm25::SIFT_MAX_FIELDS;

use crate::bm25_engine::{SiftAnalyzerConfig, SiftTermFreq};
use crate::flip1_bm25::SiftSegEntry;
use crate::r3_bm25_ffi::pg_a::host_a::{Bm25aCall, leaf_try};
use crate::r3_bm25_ffi::pg_build_plan_ffi::SiftBuildParLayoutC;
use crate::r3_bm25_ffi::seg_abi::CSiftScoreRef;

pub(crate) use crate::r3_bm25_ffi::pg_a::host_ext_a::*;
pub(crate) use crate::r3_bm25_ffi::pg_a::host_ranges::*;

#[repr(C)]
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
#[derive(Copy, Clone, Debug)]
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

impl Default for Bm25aVarlenaInfo {
    fn default() -> Self {
        Self {
            kind: 0,
            raw_size: 0,
            ext_size: 0,
            codec: 0,
            toast_relid: 0,
            toast_valueid: 0,
            data_ptr: ptr::null(),
            data_len: 0,
        }
    }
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
        heap: *mut c_void,
        index: *mut c_void,
        info: *mut c_void,
        shared: *mut c_void,
        progress: bool,
        cb: unsafe extern "C" fn(*mut c_void, u32, u16, *mut u64, *mut bool, bool),
        cb_ctx: *mut c_void,
        reltuples_out: *mut f64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_extract_analyze_source_try(
    an: *mut c_void,
    len: c_int,
    read_cb: unsafe extern "C" fn(*mut c_void, c_int, *mut u8, c_int),
    read_arg: *mut c_void,
    emit_cb: unsafe extern "C" fn(*mut c_void, *const c_char, c_int, u32, bool),
    emit_arg: *mut c_void,
    dl_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_bm25_ffi::pg_a::core_exec::extract_analyze_source_rs(
            an, len, read_cb, read_arg, emit_cb, emit_arg, dl_out, err,
        )
    }
}

pub(crate) unsafe fn bm25a_build_home_merge_progress(
    home: *mut c_void,
    set_cb: bool,
    cb: Option<unsafe extern "C" fn(u64, u64)>,
    done_out: *mut u64,
    total_out: *mut u64,
    add_total: u64,
) {
    // SAFETY: delegates to direct Rust `CRunHome` accessor.
    unsafe {
        crate::r3_bm25_ffi::pg_a::ranges_exec::build_home_merge_progress_rs(
            home, set_cb, cb, done_out, total_out, add_total,
        );
    }
}
pub(crate) unsafe fn bm25a_build_par_adopt_runs_try(
    ldr: *mut c_void,
    cxt: *mut c_void,
    emit: unsafe extern "C" fn(*mut c_void, *mut c_void),
    emit_ctx: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to Rust run adoption.
    unsafe {
        crate::r3_bm25_ffi::pg_a::ranges_exec::build_par_adopt_runs_rs(ldr, cxt, emit, emit_ctx, err)
    }
}
pub(crate) unsafe fn bm25a_build_unique_part_read_try(
    shared: *mut c_void,
    source: c_int,
    part: c_int,
    cb: unsafe extern "C" fn(*mut c_void, u64, u32, u16) -> SiftStatus,
    cb_ctx: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to Rust unique partition reader.
    unsafe {
        crate::r3_bm25_ffi::pg_a::ranges_exec::build_unique_part_read_rs(
            shared, source, part, cb, cb_ctx, err,
        )
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_ranges_exec_write_try(
    shared: *mut c_void,
    pcxt: *mut c_void,
    index: *mut c_void,
    wt: *mut c_void,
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to Rust range write/stream/stitch orchestrator.
    unsafe {
        crate::r3_bm25_ffi::pg_a::ranges_exec::ranges_exec_write_rs(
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

use crate::core_runtime::spool_ffi::sift_spool_arena_size;

#[inline]
unsafe fn bld_nf(op: c_int, mut a: Bm25aCall) -> Bm25aCall {
    let _ = unsafe { bm25a_leaf_build(op, &mut a, ptr::null_mut()) };
    a
}

/* ---- Build leaves (bm25a_leaf_build) ---- */

pub(crate) unsafe fn bm25a_build_check_heap_try(
    heap: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = heap;
    unsafe { bm25a_leaf_build(0, &mut a, err) }
}
pub(crate) unsafe fn bm25a_build_heap_reltuples(heap: *mut c_void) -> f64 {
    let mut a = Bm25aCall::default();
    a.p[0] = heap;
    unsafe { bld_nf(1, a).f[0] }
}
pub(crate) unsafe fn bm25a_build_index_info_par_workers(info: *mut c_void) -> c_int {
    let mut a = Bm25aCall::default();
    a.p[0] = info;
    unsafe { bld_nf(2, a).i[0] as c_int }
}
pub(crate) unsafe fn bm25a_build_index_info_concurrent(info: *mut c_void) -> bool {
    let mut a = Bm25aCall::default();
    a.p[0] = info;
    unsafe { bld_nf(2, a).b[0] }
}
pub(crate) unsafe fn bm25a_build_forget_file(index: *mut c_void) {
    // SAFETY: delegates to direct Rust cache drop helpers.
    unsafe { crate::r3_bm25_ffi::pg_a::ranges_exec::build_forget_file_rs(index) };
}
pub(crate) unsafe fn bm25a_build_progress_start_try(
    heap: *mut c_void,
    index: *mut c_void,
    reltuples: f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_bm25_ffi::pg_a::core_exec::build_progress_start_rs(heap, index, reltuples, err)
    }
}
pub(crate) unsafe fn bm25a_build_progress_phase_try(
    phase: c_int,
    is_worker: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::r3_bm25_ffi::pg_a::core_exec::build_progress_phase_rs(phase, is_worker, err) }
}
pub(crate) unsafe fn bm25a_build_progress_docs(delta: u64) {
    unsafe { crate::r3_bm25_ffi::pg_a::core_exec::build_progress_docs_rs(delta) };
}
pub(crate) unsafe fn bm25a_build_progress_merge_try(
    done: u64,
    total: u64,
    is_worker: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_bm25_ffi::pg_a::core_exec::build_progress_merge_rs(done, total, is_worker, err)
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_build_progress_write_try(
    scanned: bool,
    is_worker: bool,
    write_docs: u64,
    written: u64,
    write_blocks: u64,
    step_docs: u64,
    is_init: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_bm25_ffi::pg_a::core_exec::build_progress_write_rs(
            scanned,
            is_worker,
            write_docs,
            written,
            write_blocks,
            step_docs,
            is_init,
            err,
        )
    }
}
pub(crate) unsafe fn bm25a_build_progress_mem(scan_bytes: usize, budget: usize, spills: u64) {
    crate::r3_core_ffi::progress_ops::sift_progress_build_mem(
        scan_bytes as u64,
        budget as u64,
        spills,
    );
}
pub(crate) unsafe fn bm25a_build_progress_end(
    index: *mut c_void,
    docs: f64,
    nsegs: c_int,
    elapsed_us: i64,
) {
    unsafe {
        crate::r3_bm25_ffi::pg_a::core_exec::build_progress_end_rs(index, docs, nsegs, elapsed_us)
    };
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_build_inv_create_try(
    budget: usize,
    scan_budget: usize,
    fill: usize,
    cxt: *mut c_void,
    positions: bool,
    f21: bool,
    attr_layout: u16,
    nfields: c_int,
    out_inv: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_bm25_ffi::pg_a::guarded_status(err, || {
            let inv = crate::flip1_bm25::inv_api::sift_inv_create(budget, cxt.cast(), positions);
            crate::flip1_bm25::inv_api::sift_inv_set_build_limit(inv, scan_budget, fill);
            crate::flip1_bm25::inv_api::sift_inv_f21(inv, f21);
            crate::flip1_bm25::inv_api::sift_inv_attrs(inv, attr_layout);
            if nfields > 0 {
                crate::flip1_bm25::inv_api::sift_inv_fields(inv, nfields);
            }
            *out_inv = inv.cast();
        })
    }
}
pub(crate) unsafe fn bm25a_build_inv_query(
    inv: *mut c_void,
    empty_out: *mut bool,
    mem_bytes_out: *mut usize,
    spill_space_out: *mut usize,
) {
    unsafe {
        *empty_out = crate::flip1_bm25::inv_api::sift_inv_empty(inv.cast());
        *mem_bytes_out = crate::flip1_bm25::inv_api::sift_inv_mem_bytes(inv.cast());
        *spill_space_out = crate::flip1_bm25::inv_api::sift_inv_spill_space(inv.cast());
    }
}
pub(crate) unsafe fn bm25a_build_inv_space(nfields: c_int, attrs: u16) -> usize {
    crate::flip1_bm25::inv_api::sift_inv_build_space(nfields, attrs)
}
pub(crate) unsafe fn bm25a_build_inv_after(inv: *mut c_void, blk: u32, off: u16) -> bool {
    let tid: [u16; 3] = [(blk >> 16) as u16, (blk & 0xFFFF) as u16, off];
    unsafe { crate::flip1_bm25::inv_api::sift_inv_after(inv.cast(), tid.as_ptr().cast()) }
}
pub(crate) unsafe fn bm25a_build_inv_admit_try(
    inv: *mut c_void,
    terms: *const SiftTermFreq,
    n: c_int,
    avail: usize,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_bm25_ffi::pg_a::guarded_status(err, || {
            *ok_out =
                crate::flip1_bm25::inv_api::sift_inv_admit(inv.cast(), terms.cast_mut(), n, avail);
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_build_inv_add_attrs_try(
    inv: *mut c_void,
    blk: u32,
    off: u16,
    terms: *const SiftTermFreq,
    n: c_int,
    dl: u32,
    attrs: *const i64,
    nulls: u8,
    need_spill_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let tid: [u16; 3] = [(blk >> 16) as u16, (blk & 0xFFFF) as u16, off];
    unsafe {
        crate::r3_bm25_ffi::pg_a::guarded_status(err, || {
            *need_spill_out = crate::flip1_bm25::inv_api::sift_inv_add_attrs(
                inv.cast(),
                tid.as_ptr().cast(),
                terms.cast_mut(),
                n,
                dl,
                attrs,
                nulls,
            );
        })
    }
}
pub(crate) unsafe fn bm25a_build_inv_park_unpark_free_try(
    inv: *mut c_void,
    op: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_bm25_ffi::pg_a::guarded_status(err, || match op {
            0 => crate::flip1_bm25::inv_api::sift_inv_park(inv.cast()),
            1 => crate::flip1_bm25::inv_api::sift_inv_unpark(inv.cast()),
            _ => crate::flip1_bm25::inv_api::sift_inv_free(inv.cast()),
        })
    }
}
pub(crate) unsafe fn bm25a_build_inv_write_fits(inv: *mut c_void, left: usize) -> bool {
    unsafe { crate::flip1_bm25::inv_api::sift_inv_write_fits(inv.cast(), left) }
}
pub(crate) unsafe fn bm25a_build_inv_spill_try(
    inv: *mut c_void,
    home: *mut c_void,
    out_run: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_bm25_ffi::pg_a::guarded_status(err, || {
            *out_run =
                crate::flip1_bm25::inv_api::sift_inv_spill_fileset(inv.cast(), home.cast()).cast();
        })
    }
}
pub(crate) unsafe fn bm25a_build_analyzer_setup_try(
    anctx: *mut c_void,
    cfg: *const SiftAnalyzerConfig,
    positions: bool,
    budget: usize,
    out_an: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_bm25_ffi::pg_a::guarded_status(err, || {
            let an = crate::bm25_engine::analyze_api::sift_analyzer_create(cfg, anctx);
            crate::bm25_engine::analyze::sift_analyzer_set_positions(an, positions);
            crate::bm25_engine::analyze::sift_analyzer_set_build_budget(an, budget);
            *out_an = an.cast();
        })
    }
}
pub(crate) unsafe fn bm25a_build_inv_write_tracked_try(
    inv: *mut c_void,
    wt: *mut c_void,
    seg_gen: u64,
    sref: *const CSiftScoreRef,
    entry_out: *mut SiftSegEntry,
    cb: unsafe extern "C" fn(*mut c_void, u64),
    cb_arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_bm25_ffi::pg_a::guarded_status(err, || {
            crate::flip1_bm25::inv_api::sift_inv_write_tracked(
                inv.cast(),
                wt,
                seg_gen,
                sref.cast(),
                entry_out,
                Some(cb),
                cb_arg,
            );
        })
    }
}
pub(crate) unsafe fn bm25a_build_runs_write_tracked_try(
    runs: *mut *mut c_void,
    n: c_int,
    budget: usize,
    wt: *mut c_void,
    seg_gen: u64,
    sref: *const CSiftScoreRef,
    entry_out: *mut SiftSegEntry,
    cb: unsafe extern "C" fn(*mut c_void, u64),
    cb_arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_bm25_ffi::pg_a::guarded_status(err, || {
            crate::r3_bm25_ffi::runs::runs_api::sift_runs_write_tracked(
                runs.cast(),
                n,
                budget,
                wt,
                seg_gen,
                sref,
                entry_out,
                Some(cb),
                cb_arg,
            );
        })
    }
}
pub(crate) unsafe fn bm25a_build_analyzer_set_budget(an: *mut c_void, budget: usize) {
    unsafe { crate::bm25_engine::analyze::sift_analyzer_set_build_budget(an.cast(), budget) };
}
pub(crate) unsafe fn bm25a_build_key_space(index: *mut c_void) -> usize {
    let mut a = Bm25aCall::default();
    a.p[0] = index;
    unsafe { bld_nf(22, a).u[0] as usize }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_build_doc_sizes_try(
    index: *mut c_void,
    keys: *const c_void,
    values: *const u64,
    isnull: *const bool,
    raw_sizes: *mut usize,
    toast_sizes: *mut usize,
    ext_comp: *mut bool,
    nvalid_out: *mut c_int,
    convert_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p = [
        index,
        keys.cast_mut(),
        values.cast_mut().cast(),
        isnull.cast_mut().cast(),
        raw_sizes.cast(),
        toast_sizes.cast(),
        ext_comp.cast(),
        ptr::null_mut(),
    ];
    let st = unsafe { bm25a_leaf_build(23, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *nvalid_out = a.i[0] as c_int;
            *convert_out = a.b[0];
        }
    }
    st
}
pub(crate) unsafe fn bm25a_build_wt_begin_try(
    index: *mut c_void,
    init_only: bool,
    bulk_pages_bytes: usize,
    analyzer_hash: u32,
    analyzer_cfg: *const c_char,
    out_wt: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_bm25_ffi::pg_a::core_exec::build_wt_begin_rs(
            index,
            init_only,
            bulk_pages_bytes,
            analyzer_hash,
            analyzer_cfg,
            out_wt,
            err,
        )
    }
}
pub(crate) unsafe fn bm25a_build_wt_finish_try(
    wt: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_bm25_ffi::pg_a::guarded_status(err, || {
            crate::r3_core_ffi::crt::io_stream::sift_wt_finish(wt);
        })
    }
}
pub(crate) unsafe fn bm25a_build_publish_dir_try(
    index: *mut c_void,
    segs: *const SiftSegEntry,
    nsegs: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = index;
    a.p[1] = segs.cast_mut().cast();
    a.i[0] = i64::from(nsegs);
    unsafe { bm25a_leaf_build(26, &mut a, err) }
}
pub(crate) unsafe fn bm25a_build_result_alloc_try(
    heap_tuples: f64,
    index_tuples: f64,
    out_res: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.f[0] = heap_tuples;
    a.f[1] = index_tuples;
    let st = unsafe { bm25a_leaf_build(27, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_res = a.p[0] };
    }
    st
}
pub(crate) unsafe fn bm25a_build_home_init_try(
    cxt: *mut c_void,
    shared: *mut c_void,
    worker: c_int,
    resident_budget: usize,
    out_home: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_bm25_ffi::pg_a::core_exec::build_home_init_rs(
            cxt,
            shared,
            worker,
            resident_budget,
            out_home,
            err,
        )
    }
}
pub(crate) unsafe fn bm25a_build_run_meta(run: *const c_void, out: *mut Bm25aRunMeta) {
    // SAFETY: reads directly from `CSiftRun`.
    unsafe { crate::r3_bm25_ffi::pg_a::ranges_exec::build_run_meta_rs(run, out) };
}
pub(crate) unsafe fn bm25a_build_run_set_level(run: *mut c_void, level: i32) {
    // SAFETY: sets `level` directly on `CSiftRun`.
    unsafe { crate::r3_bm25_ffi::pg_a::ranges_exec::build_run_set_level_rs(run, level) };
}
pub(crate) unsafe fn bm25a_build_merge_limits(
    budget: usize,
    f21: bool,
    df_out: *mut u64,
    blob_out: *mut u64,
    dict_out: *mut u64,
    fanin_out: *mut c_int,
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
    unsafe {
        *df_out = crate::r3_bm25_ffi::runs::runs_api::sift_seg_postings(budget);
        *blob_out = blob_cap;
        *dict_out = dict_cap;
        *fanin_out = crate::r3_bm25_ffi::runs::sift_merge_fanin(budget);
    }
}
pub(crate) unsafe fn bm25a_build_merge_to_run_try(
    runs: *mut *mut c_void,
    count: c_int,
    budget: usize,
    home: *mut c_void,
    out_run: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_bm25_ffi::pg_a::guarded_status(err, || {
            *out_run = crate::r3_bm25_ffi::runs::runs_api::sift_merge_to_run(
                runs.cast(),
                count,
                budget,
                home.cast(),
            )
            .cast();
        })
    }
}
pub(crate) unsafe fn bm25a_build_shrink_work(
    runs: *mut *mut c_void,
    n: c_int,
    fanin: c_int,
    budget: usize,
) -> u64 {
    unsafe { crate::r3_bm25_ffi::runs::runs_api::sift_shrink_work(runs.cast(), n, fanin, budget) }
}
pub(crate) unsafe fn bm25a_build_shrink_runs_try(
    runs: *mut *mut c_void,
    n: c_int,
    target: c_int,
    budget: usize,
    home: *mut c_void,
    kept_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_bm25_ffi::pg_a::guarded_status(err, || {
            *kept_out = crate::r3_bm25_ffi::runs::runs_api::sift_shrink_runs(
                runs.cast(),
                n,
                target,
                budget,
                home.cast(),
            );
        })
    }
}
pub(crate) unsafe fn bm25a_build_mem_tracker_try(
    op: c_int,
    arg1: *mut c_void,
    arg2: *const c_char,
    budget: usize,
    slot: c_int,
    out_tr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_bm25_ffi::pg_a::core_exec::build_mem_tracker_rs(
            op, arg1, arg2, budget, slot, out_tr, err,
        )
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_build_par_enter_setup_try(
    heap: *mut c_void,
    index: *mut c_void,
    info: *mut c_void,
    nworkers: c_int,
    scan_budget: usize,
    f21: bool,
    lay: *const SiftBuildParLayoutC,
    out_ldr: *mut *mut c_void,
    out_shared: *mut *mut c_void,
    out_pcxt: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_bm25_ffi::pg_a::core_exec_b::build_par_enter_setup_rs(
            heap,
            index,
            info,
            nworkers,
            scan_budget,
            f21,
            lay,
            out_ldr,
            out_shared,
            out_pcxt,
            err,
        )
    }
}
pub(crate) unsafe fn bm25a_build_par_scan_end_try(
    heap: *mut c_void,
    concurrent: bool,
    out_scan_end: *mut usize,
    out_spool_ref_sz: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_bm25_ffi::pg_a::core_exec_b::build_par_scan_end_rs(
            heap,
            concurrent,
            out_scan_end,
            out_spool_ref_sz,
            err,
        )
    }
}
pub(crate) unsafe fn bm25a_build_spool_arena_size(budget: usize) -> usize {
    unsafe { sift_spool_arena_size(budget) }
}
pub(crate) unsafe fn bm25a_build_par_divisor(nworkers: c_int) -> f64 {
    crate::r3_core_ffi::parbuild::sift_par_divisor(nworkers)
}
pub(crate) unsafe fn bm25a_build_shared_info(
    shared: *const c_void,
    ldr: *const c_void,
    out: *mut Bm25aSharedInfo,
) {
    let mut a = Bm25aCall::default();
    a.p[0] = shared.cast_mut();
    a.p[1] = ldr.cast_mut();
    a.p[2] = out.cast();
    unsafe { bld_nf(40, a) };
}
pub(crate) unsafe fn bm25a_build_par_add_counts(shared: *mut c_void, reltuples: f64, indexed: f64) {
    let mut a = Bm25aCall::default();
    a.p[0] = shared;
    a.f[0] = reltuples;
    a.f[1] = indexed;
    unsafe { bld_nf(41, a) };
}
pub(crate) unsafe fn bm25a_build_par_hand_over_try(
    shared: *mut c_void,
    part: *mut c_void,
    worker: c_int,
    runs: *mut *mut c_void,
    nruns: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to Rust run manifest writer.
    unsafe {
        crate::r3_bm25_ffi::pg_a::ranges_exec::build_par_hand_over_rs(
            shared, part, worker, runs, nruns, err,
        )
    }
}
pub(crate) unsafe fn bm25a_build_par_wait_end_try(
    ldr: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::r3_bm25_ffi::pg_a::core_exec::build_par_wait_end_rs(ldr, err) }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_build_worker_begin_try(
    seg: *mut c_void,
    toc: *mut c_void,
    out_w: *mut *mut c_void,
    out_shared: *mut *mut c_void,
    out_part: *mut *mut c_void,
    out_heap: *mut *mut c_void,
    out_index: *mut *mut c_void,
    out_info: *mut *mut c_void,
    worker_num_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = seg;
    a.p[1] = toc;
    let st = unsafe { bm25a_leaf_build(44, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *out_w = a.p[2];
            *out_shared = a.p[3];
            *out_part = a.p[4];
            *out_heap = a.p[5];
            *out_index = a.p[6];
            *out_info = a.p[7];
            *worker_num_out = a.i[0] as c_int;
        }
    }
    st
}
pub(crate) unsafe fn bm25a_build_worker_signal_scanned(shared: *mut c_void) {
    unsafe { crate::r3_bm25_ffi::pg_a::core_exec::build_worker_signal_scanned_rs(shared) };
}
pub(crate) unsafe fn bm25a_build_worker_end_try(
    w: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_bm25_ffi::pg_a::guarded_status(err, || {
            crate::r3_core_ffi::crt::worker_par::sift_par_worker_end(w);
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_build_unique_spool_write_try(
    shared: *mut c_void,
    cxt: *mut c_void,
    worker: c_int,
    part: c_int,
    spool_slot: *mut *mut c_void,
    key: u64,
    blk: u32,
    off: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to Rust unique key spool writer.
    unsafe {
        crate::r3_bm25_ffi::pg_a::ranges_exec::build_unique_spool_write_rs(
            shared, cxt, worker, part, spool_slot, key, blk, off, err,
        )
    }
}
pub(crate) unsafe fn bm25a_build_unique_spool_export_try(
    shared: *mut c_void,
    worker: c_int,
    part: c_int,
    spool: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to Rust unique key spool export.
    unsafe {
        crate::r3_bm25_ffi::pg_a::ranges_exec::build_unique_spool_export_rs(
            shared, worker, part, spool, err,
        )
    }
}

/* ---- Extract & Ranges leaves (bm25a_leaf_extract, bm25a_leaf_ranges) ---- */
