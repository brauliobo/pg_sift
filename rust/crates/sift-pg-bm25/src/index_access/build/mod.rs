//! BM25 index build orchestration: `sift_ambuild`, `sift_ambuildempty`,
//! `sift_ambuildphasename`, `sift_build_worker`, and heap-scan callback.

pub(crate) mod extract;
pub(crate) mod io;
pub(crate) mod progress;
pub(crate) mod ranges;
pub(crate) mod runs;
use crate::index_access::build::progress::build_home_init_rs;
use crate::index_access::build::progress::build_mem_tracker_rs;
use crate::index_access::build::progress::build_par_wait_end_rs;
use crate::index_access::build::progress::build_progress_docs_rs;
use crate::index_access::build::progress::build_progress_end_rs;
use crate::index_access::build::progress::build_progress_phase_rs;
use crate::index_access::build::progress::build_progress_start_rs;
use crate::index_access::build::progress::build_wt_begin_rs;
use crate::index_access::index_support::{build_par_enter_setup_rs, build_par_scan_end_rs};
use crate::index_access::ranges_exec::{
    build_forget_file_rs, build_par_adopt_runs_rs, build_unique_spool_write_rs,
};
use crate::seg_abi::SIFT_ATTR_MAXCOLS;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_bm25::SIFT_MAX_FIELDS;
use sift_bm25::build_plan::{
    build_bounds, build_budget_split, build_participant_min, build_phase_name,
    build_serial_budgets, compute_parallel_layout, estimate_doc_alloc_bytes,
};
use sift_host::SiftError;
use sift_pg_base::host_result;

use crate::entry::build_plan::SiftBuildParLayoutC;
use crate::guard::opt_slice;
use crate::index_access::build::extract::BuildTextBuf;
use crate::index_access::build::extract::build_document_space;
use crate::index_access::build::extract::extract_key_text;
use crate::index_access::build::ranges::ranges_check_unique;
use crate::index_access::build::ranges::ranges_close_impl;
use crate::index_access::build::runs::build_scan_left;
use crate::index_access::build::runs::end_segment;
use crate::index_access::build::runs::flush_page;
use crate::index_access::build::runs::spill;
use crate::index_access::doc::{build_attr_layout, keys_doc_impl, keys_unique_impl};
use crate::index_access::host::build::Bm25aSharedInfo;
use crate::index_access::host::build::bm25a_build_analyzer_setup_try;
use crate::index_access::host::build::bm25a_build_check_heap_try;
use crate::index_access::host::build::bm25a_build_doc_sizes_try;
use crate::index_access::host::build::bm25a_build_heap_reltuples;
use crate::index_access::host::build::bm25a_build_index_info_concurrent;
use crate::index_access::host::build::bm25a_build_index_info_par_workers;
use crate::index_access::host::build::bm25a_build_inv_create_try;
use crate::index_access::host::build::bm25a_build_key_space;
use crate::index_access::host::build::bm25a_build_par_add_counts;
use crate::index_access::host::build::bm25a_build_par_divisor;
use crate::index_access::host::build::bm25a_build_publish_dir_try;
use crate::index_access::host::build::bm25a_build_result_alloc_try;
use crate::index_access::host::build::bm25a_build_shared_info;
use crate::index_access::host::build::bm25a_build_spool_arena_size;
use crate::index_access::host::build::bm25a_build_table_scan_try;
use crate::index_access::host::build::bm25a_build_wt_finish_try;
use crate::index_access::host::system::Bm25aIndexInfo;
use crate::index_access::host::system::bm25a_alloc_small_max;
use crate::index_access::host::system::bm25a_analyzer_cfg_from_index_try;
use crate::index_access::host::system::bm25a_attr_datum;
use crate::index_access::host::system::bm25a_blcksz;
use crate::index_access::host::system::bm25a_budget_bytes;
use crate::index_access::host::system::bm25a_format_version;
use crate::index_access::host::system::bm25a_index_info;
use crate::index_access::host::system::bm25a_mcxt_current;
use crate::index_access::host::system::bm25a_mcxt_delete;
use crate::index_access::host::system::bm25a_mcxt_reset;
use crate::index_access::host::system::bm25a_mem_sample;
use crate::index_access::host::system::bm25a_now_us;
use crate::index_access::host::system::bm25a_palloc_try;
use crate::index_access::host::system::bm25a_rel_name;
use crate::index_access::host::system::bm25a_rel_nblocks_try;
use crate::index_access::host::system::bm25a_testing_knob;
use crate::index_access::host::system::bm25a_text_slice;
use crate::index_access::host::system::bm25a_varhdrsz;
use crate::index_access::host::system::bm25a_vis_nblocks_try;
pub(crate) use crate::index_access::parallel_build::build_unique_partition;
use crate::index_access::parallel_build::{build_worker_impl, export_keys};
use crate::index_access::unique::UniqueBuilder;
use crate::index_access::{pg_call, pg_ereport, status_from_err, with_mcxt};
use crate::seg_abi::CSiftScoreRef;
use crate::{SiftAnalyzerConfig, SiftSegEntry};

pub(crate) use crate::consts::{
    ERR_INSUFFICIENT_RESOURCES, INDEX_MAX_KEYS, KNOB_TESTING_ENABLED, PHASE_MERGE, PHASE_SCAN,
    PHASE_SPILL, PHASE_WRITE, PROGRESS_DOCS, RANGE_QUEUE_BYTES,
};
use sift_abi::format::SIFT_F2_FMT_2_1;
use sift_pg_base::abi::consts::SIFT_BUDGET_MAINT_MEM;
const KNOB_CREATE_FORMAT1: c_int = 6;
const KNOB_PAGE_TEXT: c_int = 7;
const UNIQUE_PARTITIONS: usize = 8;

#[derive(Copy, Clone, Default)]
pub(crate) struct PageDoc {
    pub blk: u32,
    pub off_num: u16,
    pub off: u32,
    pub len: u32,
    pub keyed: bool,
    pub key: u64,
    pub attrs: [i64; SIFT_ATTR_MAXCOLS],
    pub nulls: u8,
}

pub(crate) struct BuildCtx {
    pub index: *mut HostRel,
    pub cxt: *mut sift_abi::HostMemCtx,
    pub scancxt: *mut sift_abi::HostMemCtx,
    pub anctx: *mut sift_abi::HostMemCtx,
    pub tmpcxt: *mut sift_abi::HostMemCtx,
    pub streamcxt: *mut sift_abi::HostMemCtx,
    pub cfg: SiftAnalyzerConfig,
    pub keys_buf: *mut c_void,
    pub an: *mut c_void,
    pub inv: *mut crate::inv_api::CSiftInvBuf,
    pub attr_types: [u32; SIFT_ATTR_MAXCOLS],
    pub attr_layout: u16,
    pub uniq: Option<UniqueBuilder>,
    pub unique_keys: [*mut c_void; UNIQUE_PARTITIONS],
    pub unique_partitions: usize,
    pub budget: usize,
    pub scan_budget: usize,
    pub shared_budget: usize,
    pub key_space: usize,
    pub page_text: usize,
    pub wt: *mut sift_abi::HostWriteTarget,
    pub sref: CSiftScoreRef,
    pub page: u32,
    pub docs: Vec<PageDoc>,
    pub maxdocs: usize,
    pub text: Vec<u8>,
    pub bounds: Vec<u32>,
    pub nextbound: usize,
    pub runs: Vec<*mut c_void>,
    pub segs: Vec<SiftSegEntry>,
    pub indexed: f64,
    pub positions: bool,
    pub f21: bool,
    pub shared: *mut c_void,
    pub pcxt: *mut c_void,
    pub home: *mut c_void,
    pub worker: c_int,
    pub is_worker: bool,
    pub nparticipants: usize,
    pub nworkers_launched: c_int,
    pub write_docs: u64,
    pub write_blocks: u64,
    pub phase: c_int,
    pub reported: f64,
    pub scanned: bool,
    pub written: u64,
    pub scan_bytes: usize,
    pub spills: u64,
    pub cb_err: Option<SiftError>,
}

pub(crate) fn progress_phase(bs: &mut BuildCtx, phase: c_int) -> Result<(), SiftError> {
    if bs.phase == phase {
        return Ok(());
    }
    bs.phase = phase;
    if bs.is_worker {
        return Ok(());
    }
    build_progress_phase_rs(phase, false)
}

pub(crate) fn progress_docs(bs: &mut BuildCtx, all: bool) {
    let delta = bs.indexed - bs.reported;
    if delta < if all { 1.0 } else { PROGRESS_DOCS as f64 } {
        return;
    }
    build_progress_docs_rs(delta as u64);
    bs.reported = bs.indexed;
}

pub(crate) fn build_analyzer_reset(bs: &mut BuildCtx) -> Result<(), SiftError> {
    unsafe { bm25a_mcxt_reset(bs.anctx) };
    let an =
        unsafe { bm25a_build_analyzer_setup_try(bs.anctx, &bs.cfg, bs.positions, bs.scan_budget) }?;
    bs.an = an;
    Ok(())
}

pub(crate) fn build_begin(
    index: *mut HostRel,
    info: &Bm25aIndexInfo,
    budget: usize,
    fill: usize,
    scan_budget: usize,
    f21: bool,
    is_worker: bool,
) -> Result<BuildCtx, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let parent_cx = bm25a_mcxt_current();
        let cxt = super::create_child_mcxt(parent_cx, c"sift build", false)?;

        let res = with_mcxt(cxt, || {
            let mut cfg = crate::index_access::zeroed_analyzer_cfg();
            bm25a_analyzer_cfg_from_index_try(index, &mut cfg)?;
            let scancxt = super::create_child_mcxt(cxt, c"sift build scan", false)?;
            let tmpcxt = super::create_child_mcxt(scancxt, c"sift build tuple", false)?;
            let anctx = super::create_child_mcxt(scancxt, c"sift build analyzer", false)?;
            let streamcxt = super::create_child_mcxt(scancxt, c"sift build document run", false)?;

            let positions = info.positions && !cfg.keyword;
            let key_space = bm25a_build_key_space(index);
            let an = bm25a_build_analyzer_setup_try(anctx, &cfg, positions, scan_budget)?;
            let keys_buf = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                bm25a_palloc_try(scancxt, 4096, true, false, output, eb)
            })?;

            crate::index_access::host::system::bm25a_doc_keys_init_try(
                index,
                keys_buf,
                scancxt,
                info.is_unique,
            )?;

            let mut attr_types = [0u32; SIFT_ATTR_MAXCOLS];
            let attr_layout = build_attr_layout(index, &mut attr_types);
            let inv = bm25a_build_inv_create_try(
                budget,
                scan_budget,
                fill,
                cxt,
                positions,
                f21,
                attr_layout,
                c_int::from(cfg.nfields),
            )?;

            let blcksz = bm25a_blcksz();
            let pt_knob = bm25a_testing_knob(KNOB_PAGE_TEXT);
            let page_text = if pt_knob > 0 {
                (pt_knob as usize).min(blcksz)
            } else {
                blcksz
            };
            let maxdocs = (blcksz / core::mem::size_of::<PageDoc>()).max(1);
            let mut _tr = ptr::null_mut();
            build_mem_tracker_rs(0, cxt.cast(), ptr::null(), 0, 0, &mut _tr)?;

            Ok(BuildCtx {
                index,
                cxt,
                scancxt,
                anctx,
                tmpcxt,
                streamcxt,
                cfg,
                keys_buf,
                an,
                inv,
                attr_types,
                attr_layout,
                uniq: None,
                unique_keys: [ptr::null_mut(); UNIQUE_PARTITIONS],
                unique_partitions: 0,
                budget,
                scan_budget,
                shared_budget: budget,
                key_space,
                page_text,
                wt: ptr::null_mut(),
                sref: CSiftScoreRef {
                    k1: info.k1,
                    b: info.b,
                    avgdl: 0.0,
                    avgdl_ref: [0.0; SIFT_MAX_FIELDS],
                },
                page: u32::MAX,
                docs: Vec::with_capacity(maxdocs.min(256)),
                maxdocs,
                text: Vec::with_capacity(page_text),
                bounds: Vec::new(),
                nextbound: 0,
                runs: Vec::with_capacity(16),
                segs: Vec::new(),
                indexed: 0.0,
                positions,
                f21,
                shared: ptr::null_mut(),
                pcxt: ptr::null_mut(),
                home: ptr::null_mut(),
                worker: 0,
                is_worker,
                nparticipants: 1,
                nworkers_launched: 0,
                write_docs: 0,
                write_blocks: 1,
                phase: 0,
                reported: 0.0,
                scanned: false,
                written: 0,
                scan_bytes: 0,
                spills: 0,
                cb_err: None,
            })
        });
        if res.is_err() {
            bm25a_mcxt_delete(cxt);
        }
        res
    }
}

fn build_key(bs: &mut BuildCtx, blk: u32, off: u16, key: u64) -> Result<(), SiftError> {
    if !bs.shared.is_null() {
        let p = (key as usize) % bs.unique_partitions;
        unsafe {
            build_unique_spool_write_rs(
                bs.shared,
                bs.cxt,
                bs.worker,
                p as c_int,
                &mut bs.unique_keys[p],
                key,
                blk,
                off,
            )
        }
    } else if let Some(ub) = bs.uniq.as_mut() {
        ub.add(blk, off, key)
    } else {
        Ok(())
    }
}

fn build_buffer_doc(bs: &mut BuildCtx, mut doc: PageDoc, data: &[u8]) -> Result<(), SiftError> {
    if bs.docs.len() == bs.maxdocs || bs.text.len() + data.len() > bs.page_text {
        flush_page(bs)?;
    }
    if data.len() > bs.page_text {
        crate::index_access::build::runs::analyze_doc(bs, &doc, data)
    } else {
        doc.off = bs.text.len() as u32;
        bs.text.extend_from_slice(data);
        bs.docs.push(doc);
        Ok(())
    }
}

fn build_cb_impl(
    bs: &mut BuildCtx,
    blk: u32,
    off: u16,
    values: *const u64,
    isnull: *const bool,
    alive: bool,
) -> Result<(), SiftError> {
    let mut info = Bm25aIndexInfo::default();
    unsafe { bm25a_index_info(bs.index, &mut info) };
    let nkey = info.nkeyatts.max(0) as usize;
    let vals = unsafe { opt_slice(values, (info.natts.max(0) as usize).max(nkey)) };
    let nulls = unsafe { opt_slice(isnull, (info.natts.max(0) as usize).max(nkey)) };
    let has_text = nulls[..nkey].iter().any(|&n| !n);
    if !has_text && !(info.is_unique && info.nulls_not_distinct) {
        return Ok(());
    }
    if blk != bs.page {
        flush_page(bs)?;
        bs.page = blk;
        while bs.nextbound < bs.bounds.len() && blk >= bs.bounds[bs.nextbound] {
            end_segment(bs)?;
            bs.nextbound += 1;
        }
    }
    let mut doc = PageDoc {
        blk,
        off_num: off,
        ..PageDoc::default()
    };
    if bs.attr_layout != 0 {
        let ncols = usize::from(bs.attr_layout & 0xFF);
        let stored = (bs.attr_layout >> 8) as u8;
        for c in 0..ncols {
            if nulls[nkey + c] {
                doc.nulls |= 1u8 << c;
            } else if (stored & (1u8 << c)) != 0 {
                doc.attrs[c] = bm25a_attr_datum(bs.attr_types[c], vals[nkey + c]);
            }
        }
    }
    let mut raw_sizes = [0usize; INDEX_MAX_KEYS];
    let mut toast_sizes = [0usize; INDEX_MAX_KEYS];
    let mut ext_comp = [false; INDEX_MAX_KEYS];
    let mut nvalid = 0;
    let mut convert = false;
    unsafe {
        bm25a_build_doc_sizes_try(
            bs.index,
            bs.keys_buf,
            values,
            isnull,
            raw_sizes.as_mut_ptr(),
            toast_sizes.as_mut_ptr(),
            ext_comp.as_mut_ptr(),
            &mut nvalid,
            &mut convert,
        )
    }?;
    let bytes = if convert {
        0
    } else {
        let nv = nvalid.max(0) as usize;
        estimate_doc_alloc_bytes(
            nkey,
            &raw_sizes[..nv],
            &toast_sizes[..nv],
            &ext_comp[..nv],
            bm25a_varhdrsz(),
            bm25a_alloc_small_max(),
        )
    };
    let left = build_scan_left(bs);
    let sp = bs.spill_space();

    let tmp_res = with_mcxt(bs.tmpcxt, || {
        if let Some(ukey) = keys_unique_impl(bs.keys_buf, values, isnull)? {
            doc.keyed = true;
            doc.key = ukey;
            if alive {
                build_key(bs, blk, off, ukey)?;
            }
        }
        if convert {
            let blcksz = bm25a_blcksz();
            let mut source = BuildTextBuf::new(blcksz);
            extract_key_text(bs, &mut source, values, isnull)?;
            doc.len = source.len as u32;
            if !source.file.is_null() {
                flush_page(bs)?;
                crate::index_access::build::runs::build_stream_doc(
                    bs,
                    &doc,
                    Some(&source),
                    ptr::null(),
                    ptr::null(),
                )?;
                bs.indexed += 1.0;
            } else {
                build_buffer_doc(bs, doc, &source.buf)?;
            }
        } else if bytes > left.saturating_sub(sp) {
            flush_page(bs)?;
            crate::index_access::build::runs::build_stream_doc(bs, &doc, None, values, isnull)?;
            bs.indexed += 1.0;
        } else {
            let t = keys_doc_impl(bs.keys_buf, values, isnull, bs.tmpcxt)?;
            let (mut tp, mut tl) = (ptr::null(), 0);
            unsafe { bm25a_text_slice(t, &mut tp, &mut tl) };
            doc.len = tl.max(0) as u32;
            let data = unsafe { opt_slice(tp, tl.max(0) as usize) };
            build_buffer_doc(bs, doc, data)?;
        }
        Ok(())
    });
    unsafe { bm25a_mcxt_reset(bs.tmpcxt) };
    tmp_res?;
    progress_docs(bs, false);
    if bm25a_testing_knob(KNOB_PAGE_TEXT) > 0 {
        bm25a_mem_sample();
    }
    Ok(())
}

unsafe extern "C" fn table_scan_cb(
    ctx: *mut c_void,
    blk: u32,
    off: u16,
    values: *mut u64,
    isnull: *mut bool,
    alive: bool,
) {
    let bs = unsafe { &mut *(ctx.cast::<BuildCtx>()) };
    if bs.cb_err.is_some() {
        return;
    }
    if let Err(e) = build_cb_impl(bs, blk, off, values, isnull, alive) {
        bs.cb_err = Some(e);
        // Propagate into PG `table_index_build_scan` so scan aborts immediately (caught by `bm25a_build_table_scan_try`)!
        let mut eb = SiftErrBuf::zeroed();
        if let Some(err) = bs.cb_err.take() {
            err.write_to_buf(&mut eb);
            let st = err.status();
            drop(err);
            unsafe { crate::host::pg_raise_err(st, &eb) };
        }
    }
}

pub(crate) fn build_scan(
    bs: &mut BuildCtx,
    heap: *mut HostRel,
    info: *mut c_void,
    use_parallel: bool,
    progress: bool,
) -> Result<f64, SiftError> {
    let mut reltuples = 0.0f64;
    let shared = if use_parallel {
        bs.shared
    } else {
        ptr::null_mut()
    };
    unsafe {
        host_result!(bm25a_build_table_scan_try(
            heap,
            bs.index,
            info,
            shared,
            progress,
            table_scan_cb,
            core::ptr::from_mut(bs).cast::<c_void>(),
            &mut reltuples
        ))
    }?;
    if let Some(e) = bs.cb_err.take() {
        return Err(e);
    }
    flush_page(bs)?;
    bm25a_mem_sample();
    unsafe { bm25a_mcxt_delete(bs.scancxt) };
    bs.scancxt = ptr::null_mut();
    progress_docs(bs, true);
    Ok(reltuples)
}

unsafe extern "C" fn adopt_run_cb(ctx: *mut c_void, run: *mut c_void) {
    let bs = unsafe { &mut *(ctx.cast::<BuildCtx>()) };
    bs.runs.push(run);
}

fn build_participant_minimum(index: *mut HostRel, unique: bool) -> Result<usize, SiftError> {
    let mut types = [0u32; SIFT_ATTR_MAXCOLS];
    let attrs = build_attr_layout(index, &mut types);
    let mut cfg = crate::index_access::zeroed_analyzer_cfg();
    unsafe { bm25a_analyzer_cfg_from_index_try(index, &mut cfg) }?;
    let inv_sp = crate::inv_api::sift_inv_build_space(c_int::from(cfg.nfields), attrs);
    let doc_sp = build_document_space();
    let key_sp = unsafe { bm25a_build_key_space(index) };
    let blcksz = bm25a_blcksz();
    let small_max = bm25a_alloc_small_max();
    Ok(build_participant_min(
        unique, inv_sp, doc_sp, key_sp, blcksz, small_max,
    ))
}

fn ambuild_impl(
    heap: *mut HostRel,
    index: *mut HostRel,
    info: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let began = bm25a_now_us();
        let mut idx_info = Bm25aIndexInfo::default();
        bm25a_index_info(index, &mut idx_info);
        let total_budget = bm25a_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1);
        let unique = idx_info.is_unique;
        let minimum = build_participant_minimum(index, unique)?;
        let mut attr_types = [0u32; SIFT_ATTR_MAXCOLS];
        let attrs = build_attr_layout(index, &mut attr_types);
        let mut f21 = bm25a_format_version() >= c_int::from(SIFT_F2_FMT_2_1);
        let testing = bm25a_testing_knob(KNOB_TESTING_ENABLED) != 0;
        if testing && bm25a_testing_knob(KNOB_CREATE_FORMAT1) != 0 {
            f21 = false;
        }
        let blcksz = bm25a_blcksz();
        let (reserve, workspace, inv_budget) = build_serial_budgets(
            total_budget,
            unique,
            attrs != 0,
            crate::inv_api::sift_inv_build_space(0, attrs),
            blcksz,
        );
        let mut _tr = ptr::null_mut();
        build_mem_tracker_rs(2, ptr::null_mut(), ptr::null(), 0, 0, &mut _tr)?;
        bm25a_build_check_heap_try(heap)?;
        if total_budget < minimum {
            let rname = CStr::from_ptr(bm25a_rel_name(index)).to_str().unwrap_or("");
            return Err(pg_ereport(
                ERR_INSUFFICIENT_RESOURCES,
                &format!("maintenance_work_mem is too low to build sift index \"{rname}\""),
                None,
                Some(&format!(
                    "Set maintenance_work_mem to at least {} kB.",
                    minimum / 1024
                )),
            ));
        }
        let reltuples_est = bm25a_build_heap_reltuples(heap);
        build_progress_start_rs(heap, index, reltuples_est)?;
        build_forget_file_rs(index);

        let mut ldr = ptr::null_mut();
        let mut shared = ptr::null_mut();
        let mut pcxt = ptr::null_mut();
        let par_workers = bm25a_build_index_info_par_workers(info);
        if idx_info.build_segments == 0 && par_workers > 0 {
            let mut cfg = crate::index_access::zeroed_analyzer_cfg();
            bm25a_analyzer_cfg_from_index_try(index, &mut cfg)?;
            if let Some((nworkers, scan_b, spool_b)) =
                build_budget_split(total_budget, par_workers, minimum, blcksz)
            {
                if nworkers >= 1 {
                    let conc = bm25a_build_index_info_concurrent(info);
                    let (mut scan_end, mut spool_ref_sz) = (0usize, 0usize);
                    build_par_scan_end_rs(heap, conc, &mut scan_end, &mut spool_ref_sz)?;
                    let lay_rs = compute_parallel_layout(
                        total_budget,
                        scan_b,
                        spool_b,
                        nworkers as usize,
                        unique,
                        testing,
                        scan_end,
                        spool_ref_sz,
                        RANGE_QUEUE_BYTES,
                        |b| bm25a_build_spool_arena_size(b),
                    );
                    let lay = SiftBuildParLayoutC::from(lay_rs);

                    build_par_enter_setup_rs(
                        heap,
                        index,
                        info,
                        nworkers,
                        scan_b,
                        f21,
                        &lay,
                        &mut ldr,
                        &mut shared,
                        &mut pcxt,
                    )?;
                }
            }
        }

        let mut sinfo = Bm25aSharedInfo::default();
        let mut bs = if !ldr.is_null() {
            bm25a_build_shared_info(shared, ldr, &mut sinfo);
            let mut b = build_begin(
                index,
                &idx_info,
                sinfo.budget,
                sinfo.budget,
                sinfo.scan_budget,
                f21,
                false,
            )?;
            b.shared = shared;
            b.pcxt = pcxt;
            b.shared_budget = sinfo.budget;
            b.nparticipants = sinfo.nparticipants.max(1) as usize;
            b.nworkers_launched = sinfo.nworkers_launched;
            b.worker = sinfo.nworkers_launched;
            b.unique_partitions = sinfo.unique_partitions.max(0) as usize;
            b
        } else {
            build_begin(
                index,
                &idx_info,
                inv_budget,
                workspace,
                total_budget,
                f21,
                false,
            )?
        };
        let build_cxt = bs.cxt;

        let res = with_mcxt(build_cxt, || {
            let mut unique_cxt = ptr::null_mut();
            if unique && ldr.is_null() {
                unique_cxt = super::create_child_mcxt(bs.cxt, c"sift build unique keys", false)?;
                bs.uniq = Some(UniqueBuilder::begin(heap, index, unique_cxt, reserve)?);
            }
            let mt_budget = if !ldr.is_null() {
                sinfo.budget * (sinfo.nparticipants.max(1) as usize)
            } else {
                total_budget
            };
            let mut tracker = ptr::null_mut();

            build_mem_tracker_rs(
                0,
                bs.cxt.cast(),
                c"bm25_build".as_ptr(),
                mt_budget,
                0,
                &mut tracker,
            )?;

            host_result!(build_home_init_rs(
                bs.cxt,
                shared,
                bs.worker,
                if !ldr.is_null() {
                    sinfo.resident_budget
                } else {
                    0
                },
                &mut bs.home
            ))?;
            if ldr.is_null() {
                let mut nblocks = 0u32;
                bm25a_vis_nblocks_try(heap, &mut nblocks)?;
                bs.bounds = build_bounds(nblocks, idx_info.build_segments.max(0) as usize);

                build_wt_begin_rs(
                    index,
                    false,
                    total_budget / 16,
                    bs.cfg.hash,
                    bs.cfg.tsconfig.as_ptr(),
                    &mut bs.wt,
                )?;
            } else if testing {
                let mut _t = ptr::null_mut();
                build_mem_tracker_rs(3, shared, ptr::null(), 0, bs.worker, &mut _t)?;
            }
            bm25a_mem_sample();
            progress_phase(&mut bs, PHASE_SCAN)?;

            let mut heap_tuples = 0.0f64;
            if ldr.is_null()
                || bm25a_build_par_divisor(sinfo.nworkers_launched)
                    > f64::from(sinfo.nworkers_launched)
            {
                heap_tuples = build_scan(&mut bs, heap, info, !ldr.is_null(), true)?;
            }
            let mut index_tuples = bs.indexed;

            if let Some(mut ub) = bs.uniq.take() {
                with_mcxt(unique_cxt, || ub.finish())?;
                bm25a_mcxt_delete(unique_cxt);
            }

            if !ldr.is_null() {
                let ie = bs.inv_empty();
                if !ie {
                    spill(&mut bs)?;
                }
                bs.free_inv()?;
                bm25a_build_par_add_counts(shared, heap_tuples, bs.indexed);
                export_keys(&mut bs)?;

                build_par_adopt_runs_rs(ldr, bs.cxt, adopt_run_cb, (&raw mut bs).cast::<c_void>())?;
                bm25a_build_shared_info(shared, ldr, &mut sinfo);
                heap_tuples = sinfo.reltuples;
                index_tuples = sinfo.indexed;
                bm25a_mem_sample();
                if unique {
                    ranges_check_unique(shared, heap, index, sinfo.nworkers_launched + 1)?;
                }

                build_wt_begin_rs(
                    index,
                    false,
                    total_budget / 16,
                    bs.cfg.hash,
                    bs.cfg.tsconfig.as_ptr(),
                    &mut bs.wt,
                )?;
                bs.budget *= bs.nparticipants;
            }

            bs.scanned = true;
            bs.write_docs = index_tuples as u64;
            let hblocks = bm25a_rel_nblocks_try(heap)?;
            bs.write_blocks = u64::from(hblocks.max(1));
            end_segment(&mut bs)?;
            let mut _dummy = ptr::null_mut();
            build_mem_tracker_rs(1, tracker.cast(), ptr::null(), 0, 0, &mut _dummy)?;
            if !ldr.is_null() {
                ranges_close_impl(shared);
                build_par_wait_end_rs(ldr)?;
            }
            build_mem_tracker_rs(2, ptr::null_mut(), ptr::null(), 0, 0, &mut _dummy)?;
            bm25a_build_wt_finish_try(bs.wt)?;
            if !bs.segs.is_empty() {
                bm25a_build_publish_dir_try(index, bs.segs.as_ptr(), bs.segs.len() as c_int)?;
            }
            let elapsed = bm25a_now_us() - began;
            build_progress_end_rs(index, index_tuples, bs.segs.len() as c_int, elapsed);
            Ok((heap_tuples, index_tuples))
        });

        bm25a_mcxt_delete(build_cxt);
        let (ht, it) = res?;
        let out_res = bm25a_build_result_alloc_try(ht, it)?;
        Ok(out_res)
    }
}

/* ---- Direct C-linkage entrypoints (non-dlsym) + worker entrypoint ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ambuild(
    heap: *mut HostRel,
    index: *mut HostRel,
    info: *mut c_void,
) -> *mut c_void {
    pg_call(index, || ambuild_impl(heap, index, info))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ambuildempty(index: *mut HostRel) {
    pg_call(index, || {
        let mut cfg = crate::index_access::zeroed_analyzer_cfg();
        unsafe { bm25a_analyzer_cfg_from_index_try(index, &mut cfg) }?;
        let mut wt = ptr::null_mut();
        unsafe { build_wt_begin_rs(index, true, 0, cfg.hash, cfg.tsconfig.as_ptr(), &mut wt) }?;
        unsafe { bm25a_build_wt_finish_try(wt) }
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_ambuildphasename(phase: i64) -> *mut c_char {
    match build_phase_name(phase) {
        Some("initializing") => c"initializing".as_ptr().cast_mut(),
        Some("scanning table") => c"scanning table".as_ptr().cast_mut(),
        Some("spilling runs") => c"spilling runs".as_ptr().cast_mut(),
        Some("merging runs") => c"merging runs".as_ptr().cast_mut(),
        Some("writing segments") => c"writing segments".as_ptr().cast_mut(),
        _ => ptr::null_mut(),
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_bm25a_build_worker(
    seg: *mut c_void,
    toc: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_err(err, || build_worker_impl(seg, toc))
}
