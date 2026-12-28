use crate::consts::{ERR_PROGRAM_LIMIT, KNOB_RANGE_BYTES};
use crate::index_access::build::extract::{BuildTextBuf, build_document_run};
use crate::index_access::build::progress::{
    BuildProgressWriteRsArgs, build_progress_merge_rs, build_progress_write_rs,
};
use crate::index_access::build::ranges::ranges_write;
use crate::index_access::build::{
    BuildCtx, PHASE_MERGE, PHASE_SPILL, PHASE_WRITE, PageDoc, build_analyzer_reset, progress_docs,
    progress_phase,
};
use crate::index_access::host::build::{
    Bm25aBuildInvAddAttrsTryArgs, Bm25aBuildRunsWriteTrackedTryArgs, Bm25aRunMeta,
    bm25a_build_analyzer_set_budget, bm25a_build_inv_add_attrs_try, bm25a_build_inv_admit_try,
    bm25a_build_inv_after, bm25a_build_inv_spill_try, bm25a_build_inv_write_tracked_try,
    bm25a_build_merge_limits, bm25a_build_merge_to_run_try, bm25a_build_progress_mem,
    bm25a_build_runs_write_tracked_try, bm25a_build_shrink_runs_try,
};
use crate::index_access::host::system::{
    bm25a_analyze_doc_try, bm25a_limit, bm25a_mcxt_mem_allocated, bm25a_mcxt_reset,
    bm25a_mem_sample, bm25a_pfree, bm25a_rel_name, bm25a_testing_knob, bm25a_unique_terms_try,
};
use crate::index_access::ranges_exec::{
    build_home_merge_progress_rs, build_run_meta_rs, build_run_set_level_rs,
};
use crate::index_access::{check_interrupts, pg_ereport, with_mcxt};
use crate::{SiftSegEntry, SiftTermFreq};
use core::ffi::{CStr, c_int, c_void};
use core::ptr;
use sift_abi::format::MAX_DIRECTORY_SEGMENTS as SIFT_DIR_WIDE_MAX;
use sift_bm25::merge_policy::{RunLimits, RunMetric, build_group_end, build_relax_df_limit};
use sift_bm25::mig_heavy::build_runs::{RunHost, compact_runs};
use sift_host::SiftError;
use sift_pg_base::abi::consts::SIFT_DIR_POLICY_MAX;
use sift_pg_base::host_result;
const BUILD_SMALL_SCAN: usize = 1usize << 20;
const LIMIT_MAX_SEGMENTS: c_int = 5;
#[inline]
pub(crate) fn build_scan_total(bs: &BuildCtx) -> usize {
    bs.scan_budget * bs.nparticipants.max(1)
}
#[inline]
pub(crate) fn build_group_docs(bs: &BuildCtx) -> u64 {
    let scan = build_scan_total(bs);
    if scan <= BUILD_SMALL_SCAN {
        (scan / 64) as u64
    } else {
        u64::MAX
    }
}
pub(crate) fn run_metric_of(run: *const c_void) -> RunMetric {
    let mut m = Bm25aRunMeta::default();
    unsafe { build_run_meta_rs(run.cast(), &mut m) };
    RunMetric {
        ndocs: m.ndocs,
        maxdf: m.maxdf,
        maxblob: m.maxblob,
        dict: m.dict,
        level: m.level,
    }
}
pub(crate) fn compute_group_ends(runs: &[RunMetric], lim: RunLimits) -> Vec<usize> {
    let (mut ends, mut i) = (Vec::new(), 0usize);
    while i < runs.len() {
        let end = build_group_end(runs, i, lim).max(i + 1);
        ends.push(end);
        i = end;
    }
    ends
}
pub(crate) fn build_scan_left(bs: &mut BuildCtx) -> usize {
    unsafe {
        let inv_bytes = if bs.inv.is_null() {
            0
        } else {
            crate::inv_api::sift_inv_mem_bytes(&*bs.inv)
        };
        bs.scan_bytes = bm25a_mcxt_mem_allocated(bs.cxt, true) + inv_bytes;
        bs.scan_budget.saturating_sub(bs.scan_bytes)
    }
}
fn next_seg_gen(bs: &mut BuildCtx) -> Result<u64, SiftError> {
    if bs.segs.len() >= SIFT_DIR_WIDE_MAX {
        let rname = unsafe { CStr::from_ptr(bm25a_rel_name(bs.index)) }
            .to_str()
            .unwrap_or("");
        return Err(SiftError::invariant(format!(
            "sift: build of \"{rname}\" ran out of directory entries"
        )));
    }
    let seg_gen = (bs.segs.len() + 1) as u64;
    progress_write(bs)?;
    Ok(seg_gen)
}
impl BuildCtx {
    pub(crate) fn inv_empty(&self) -> bool {
        self.inv.is_null() || unsafe { crate::inv_api::sift_inv_empty(self.inv) }
    }
    pub(crate) fn spill_space(&self) -> usize {
        if self.inv.is_null() {
            0
        } else {
            unsafe { crate::inv_api::sift_inv_spill_space(&*self.inv) }
        }
    }
    fn park_inv(&self) -> Result<(), SiftError> {
        crate::index_access::guarded_call(|| unsafe { crate::inv_api::sift_inv_park(self.inv) })
    }
    pub(crate) fn unpark_inv(&self) -> Result<(), SiftError> {
        crate::index_access::guarded_call(|| unsafe { crate::inv_api::sift_inv_unpark(self.inv) })
    }
    pub(crate) fn free_inv(&mut self) -> Result<(), SiftError> {
        crate::index_access::guarded_call(|| unsafe { crate::inv_api::sift_inv_free(self.inv) })?;
        self.inv = ptr::null_mut();
        Ok(())
    }
}
struct CompactionHost<'a> {
    bs: &'a mut BuildCtx,
    budget: usize,
}
impl RunHost for CompactionHost<'_> {
    fn park(&mut self) -> Result<usize, SiftError> {
        self.bs.park_inv()?;
        self.budget = self.bs.budget.min(build_scan_left(self.bs));
        let (mut _df, mut _bl, mut _di, mut fanin) = (0u64, 0u64, 0u64, 0);
        bm25a_build_merge_limits(
            self.budget,
            self.bs.f21,
            &mut _df,
            &mut _bl,
            &mut _di,
            &mut fanin,
        );
        Ok(fanin.max(1) as usize)
    }
    fn place(
        &mut self,
        first: usize,
        count: usize,
        slot: usize,
        level: i32,
    ) -> Result<RunMetric, SiftError> {
        let mut run = self.bs.runs[first];
        if count > 1 {
            run = with_mcxt(self.bs.cxt, || {
                let mut out = ptr::null_mut();
                unsafe {
                    bm25a_build_merge_to_run_try(
                        self.bs.runs[first..].as_mut_ptr(),
                        count as i32,
                        self.budget,
                        self.bs.home,
                        &mut out,
                    )
                }?;
                Ok(out)
            })?;
        }
        unsafe { build_run_set_level_rs(run.cast(), level) };
        self.bs.runs[slot] = run;
        Ok(run_metric_of(run))
    }
    fn unpark(&mut self) -> Result<(), SiftError> {
        self.bs.unpark_inv()
    }
}
pub(crate) fn build_add_run(bs: &mut BuildCtx, run: *mut c_void) -> Result<(), SiftError> {
    let mut rm = Bm25aRunMeta::default();
    unsafe { build_run_meta_rs(run.cast_const().cast(), &mut rm) };
    if rm.is_spilled {
        bs.spills += 1;
    }
    bm25a_build_progress_mem(bs.scan_bytes, bs.budget, bs.spills);
    bs.runs.push(run);
    let (mut df, mut blob, mut dict, mut fanin) = (0u64, 0u64, 0u64, 0);
    bm25a_build_merge_limits(bs.budget, bs.f21, &mut df, &mut blob, &mut dict, &mut fanin);
    let lim = RunLimits {
        docs: build_group_docs(bs),
        df,
        blob,
        dict,
    };
    let mut metrics: Vec<RunMetric> = bs.runs.iter().map(|&r| run_metric_of(r)).collect();
    let mut host = CompactionHost { bs, budget: 0 };
    compact_runs(&mut host, &mut metrics, fanin.max(1) as usize, lim)?;
    host.bs.runs.truncate(metrics.len());
    Ok(())
}
pub(crate) fn spill(bs: &mut BuildCtx) -> Result<(), SiftError> {
    let phase = bs.phase;
    bm25a_mem_sample();
    progress_phase(bs, PHASE_SPILL)?;
    let run = unsafe { bm25a_build_inv_spill_try(bs.inv, bs.home) }?;
    build_add_run(bs, run)?;
    progress_phase(bs, phase)
}
pub(crate) unsafe extern "C" fn progress_segment_cb(arg: *mut c_void, docs: u64) {
    unsafe {
        let bs = &*(arg.cast::<BuildCtx>());
        if !bs.scanned || bs.is_worker {
            return;
        }
        let mut eb = sift_abi::SiftErrBuf::default();
        let st = build_progress_write_rs(BuildProgressWriteRsArgs {
            scanned: bs.scanned,
            is_worker: bs.is_worker,
            write_docs: bs.write_docs,
            written: bs.written,
            write_blocks: bs.write_blocks,
            step_docs: docs,
            is_init: false,
            err: &mut eb,
        });
        if st != sift_abi::SiftStatus::Ok {
            crate::host::pg_raise_err(st, &eb);
        }
    }
}
unsafe extern "C" fn progress_merge_cb(done: u64, total: u64) {
    unsafe {
        if total == 0 {
            return;
        }
        let mut eb = sift_abi::SiftErrBuf::default();
        let st = build_progress_merge_rs(done, total, false, &mut eb);
        if st != sift_abi::SiftStatus::Ok {
            crate::host::pg_raise_err(st, &eb);
        }
    }
}
fn spool_ranges(bs: &BuildCtx, runs: &[*mut c_void]) -> bool {
    if bs.shared.is_null() {
        return false;
    }
    if bm25a_testing_knob(KNOB_RANGE_BYTES) > 0 {
        return true;
    }
    for &r in runs {
        let mut m = Bm25aRunMeta::default();
        unsafe { build_run_meta_rs(r.cast_const().cast(), &mut m) };
        if m.is_spilled {
            return true;
        }
    }
    false
}
fn group_fanin(bs: &BuildCtx, spool: bool) -> c_int {
    let b = if spool { bs.shared_budget } else { bs.budget };
    let (mut _d, mut _b, mut _di, mut fanin) = (0u64, 0u64, 0u64, 0);
    bm25a_build_merge_limits(b, bs.f21, &mut _d, &mut _b, &mut _di, &mut fanin);
    fanin.max(1)
}
fn progress_write(bs: &mut BuildCtx) -> Result<(), SiftError> {
    if bs.scanned && !bs.is_worker {
        unsafe {
            sift_pg_base::guard::call_host(|__err| {
                build_progress_write_rs(BuildProgressWriteRsArgs {
                    scanned: true,
                    is_worker: false,
                    write_docs: bs.write_docs,
                    written: bs.written,
                    write_blocks: bs.write_blocks,
                    step_docs: 0,
                    is_init: true,
                    err: __err,
                })
            })
        }?;
    }
    progress_phase(bs, PHASE_WRITE)
}
fn progress_written(bs: &mut BuildCtx, entry: &SiftSegEntry) -> Result<(), SiftError> {
    if bs.scanned && !bs.is_worker {
        unsafe {
            sift_pg_base::guard::call_host(|__err| {
                build_progress_write_rs(BuildProgressWriteRsArgs {
                    scanned: true,
                    is_worker: false,
                    write_docs: bs.write_docs,
                    written: bs.written,
                    write_blocks: bs.write_blocks,
                    step_docs: entry.ndocs,
                    is_init: false,
                    err: __err,
                })
            })
        }?;
    }
    bs.written += entry.ndocs;
    Ok(())
}
pub(crate) fn end_segment(bs: &mut BuildCtx) -> Result<(), SiftError> {
    unsafe {
        let (mut df, mut blob, mut dict, mut _f) = (0u64, 0u64, 0u64, 0);
        bm25a_build_merge_limits(bs.budget, bs.f21, &mut df, &mut blob, &mut dict, &mut _f);
        let mut lim = RunLimits {
            docs: build_group_docs(bs),
            df,
            blob,
            dict,
        };
        let small = build_scan_total(bs) <= BUILD_SMALL_SCAN;
        let write_budget = if small { bs.budget / 2 } else { bs.budget };
        let policy_max =
            (bm25a_limit(LIMIT_MAX_SEGMENTS, SIFT_DIR_POLICY_MAX as u64) as i32).max(1);
        let remaining_bounds = (bs.bounds.len().saturating_sub(bs.nextbound)) as i32;
        let room = policy_max - (bs.segs.len() as i32) - remaining_bounds;
        let wide_room = (SIFT_DIR_WIDE_MAX as i32) - (bs.segs.len() as i32) - remaining_bounds;
        let phase = bs.phase;
        let inv_empty = bs.inv_empty();
        if bs.runs.is_empty()
            && !inv_empty
            && !crate::inv_api::sift_inv_write_fits(&*bs.inv, build_scan_left(bs))
        {
            spill(bs)?;
        }
        if bs.runs.is_empty() {
            let inv_empty2 = bs.inv_empty();
            if !inv_empty2 {
                let seg_gen = next_seg_gen(bs)?;
                let mut entry = SiftSegEntry::default();
                bm25a_build_inv_write_tracked_try(
                    bs.inv,
                    bs.wt,
                    seg_gen,
                    &bs.sref,
                    &mut entry,
                    progress_segment_cb,
                    core::ptr::from_mut(bs).cast::<c_void>(),
                )?;
                bs.segs.push(entry);
                progress_written(bs, &entry)?;
            }
            progress_phase(bs, if bs.scanned { PHASE_WRITE } else { phase })?;
            return Ok(());
        }
        if !bs.inv.is_null() {
            let ie = bs.inv_empty();
            if !ie {
                spill(bs)?;
            }
            if bs.scanned {
                bs.free_inv()?;
            }
        }
        let metrics: Vec<RunMetric> = bs.runs.iter().map(|&r| run_metric_of(r)).collect();
        let relaxed = build_relax_df_limit(
            &metrics,
            lim,
            room.max(0) as usize,
            wide_room.max(0) as usize,
        );
        let Some(new_lim) = relaxed else {
            let rname = CStr::from_ptr(bm25a_rel_name(bs.index))
                .to_str()
                .unwrap_or("");
            return Err(pg_ereport(
                ERR_PROGRAM_LIMIT,
                &format!("index \"{rname}\" would need more than {SIFT_DIR_WIDE_MAX} segments"),
                None,
                Some("Index the table in parts, such as its partitions."),
            ));
        };
        lim = new_lim;
        let ends = compute_group_ends(&metrics, lim);
        if bs.scanned {
            let mut total_work = 0u64;
            let mut i = 0usize;
            for &end in &ends {
                let n = end - i;
                let sp = spool_ranges(bs, &bs.runs[i..end]);
                total_work += crate::runs::entry::sift_shrink_work(
                    (bs.runs[i..].as_mut_ptr()).cast(),
                    n as i32,
                    group_fanin(bs, sp),
                    bs.budget,
                );
                i = end;
            }
            let (mut _d, mut _t) = (0u64, 0u64);
            build_home_merge_progress_rs(
                bs.home.cast(),
                true,
                if bs.is_worker {
                    None
                } else {
                    Some(progress_merge_cb)
                },
                &mut _d,
                &mut _t,
                total_work,
            );
            if !bs.is_worker {
                crate::index_access::build::progress::begin_merge(
                    bs.runs.len() as u64,
                    total_work,
                    bs.phase != PHASE_MERGE,
                )?;
            }
        }
        progress_phase(bs, PHASE_MERGE)?;
        let mut first = 0usize;
        for &end in &ends {
            let mut n = end - first;
            let sp = spool_ranges(bs, &bs.runs[first..end]);
            let fanin = group_fanin(bs, sp) as usize;
            if n > fanin {
                if bs.scanned && !bs.is_worker {
                    let (mut done, mut total) = (0u64, 0u64);
                    build_home_merge_progress_rs(
                        bs.home.cast(),
                        false,
                        None,
                        &mut done,
                        &mut total,
                        0,
                    );
                    if total > 0 {
                        host_result!(build_progress_merge_rs(done, total, false))?;
                    }
                }
                progress_phase(bs, PHASE_MERGE)?;
                let kept = bm25a_build_shrink_runs_try(
                    bs.runs[first..].as_mut_ptr(),
                    n as i32,
                    fanin as i32,
                    bs.budget,
                    bs.home,
                )?;
                n = kept.max(0) as usize;
            }
            let seg_gen = next_seg_gen(bs)?;
            let mut entry = SiftSegEntry::default();
            let sp_now = spool_ranges(bs, &bs.runs[first..first + n]);
            let wrote_parallel = if !bs.shared.is_null() {
                ranges_write(bs, first, n, sp_now, seg_gen, &mut entry)?
            } else {
                false
            };
            if !wrote_parallel {
                bm25a_build_runs_write_tracked_try(Bm25aBuildRunsWriteTrackedTryArgs {
                    runs: bs.runs[first..].as_mut_ptr(),
                    n: n as i32,
                    budget: write_budget,
                    wt: bs.wt,
                    seg_gen,
                    sref: &bs.sref,
                    entry_out: &mut entry,
                    cb: progress_segment_cb,
                    cb_arg: core::ptr::from_mut(bs).cast::<c_void>(),
                })?;
            }
            for i in 0..n {
                bm25a_pfree((bs.runs[first + i]).cast());
            }
            bs.segs.push(entry);
            progress_written(bs, &entry)?;
            first = end;
        }
        if bs.scanned {
            let (mut done, mut total) = (0u64, 0u64);
            build_home_merge_progress_rs(bs.home.cast(), false, None, &mut done, &mut total, 0);
            if done != total {
                return Err(SiftError::invariant(
                    "sift: build run merge work did not match its plan",
                ));
            }
        }
        bs.runs.clear();
        progress_phase(bs, if bs.scanned { PHASE_WRITE } else { phase })
    }
}
pub(crate) fn build_key_room(bs: &mut BuildCtx, needed: usize) -> Result<bool, SiftError> {
    let left = build_scan_left(bs);
    let sp = bs.spill_space();
    if needed <= left.saturating_sub(sp) {
        return Ok(false);
    }
    flush_page(bs)?;
    build_analyzer_reset(bs)?;
    let empty = bs.inv_empty();
    if !empty {
        spill(bs)?;
    }
    bs.park_inv()?;
    Ok(true)
}
pub(crate) fn build_stream_doc(
    bs: &mut BuildCtx,
    doc: &PageDoc,
    source: Option<&BuildTextBuf>,
    values: *const u64,
    isnull: *const bool,
) -> Result<(), SiftError> {
    let phase = bs.phase;
    build_analyzer_reset(bs)?;
    let empty = bs.inv_empty();
    if !empty {
        spill(bs)?;
    }
    bs.park_inv()?;
    progress_phase(bs, PHASE_SPILL)?;
    let run = with_mcxt(bs.streamcxt, || {
        build_document_run(bs, doc, source, values, isnull)
    });
    unsafe { bm25a_mcxt_reset(bs.streamcxt) };
    let _ = bs.unpark_inv();
    let run = run?;
    build_add_run(bs, run)?;
    progress_phase(bs, phase)
}
fn analyze_terms(
    bs: &mut BuildCtx,
    doc: &PageDoc,
    text: &[u8],
) -> Result<(c_int, *mut SiftTermFreq, u32), SiftError> {
    unsafe {
        let left = build_scan_left(bs);
        let sp = bs.spill_space();
        let active = bm25a_mcxt_mem_allocated(bs.anctx, false);
        bm25a_build_analyzer_set_budget(bs.an, active + left.saturating_sub(sp));
        let (mut terms, mut dl, mut n) = (ptr::null_mut(), 0u32, 0);
        (bm25a_analyze_doc_try(
            bs.an,
            text.as_ptr(),
            text.len() as i32,
            &mut terms,
            &mut dl,
            &mut n,
        ))?;
        if n >= 0 && doc.keyed {
            (bm25a_unique_terms_try(bs.an, terms, n, doc.key, &mut dl, &mut terms, &mut n))?;
        }
        Ok((n, terms, dl))
    }
}
fn admit_terms(bs: &mut BuildCtx, terms: *const SiftTermFreq, n: c_int) -> Result<bool, SiftError> {
    let left = build_scan_left(bs);
    let sp = bs.spill_space();
    let reserve = sp + (n.max(0) as usize) * 16;
    unsafe { bm25a_build_inv_admit_try(bs.inv, terms, n, left.saturating_sub(reserve)) }
}
pub(crate) fn analyze_doc(bs: &mut BuildCtx, doc: &PageDoc, text: &[u8]) -> Result<(), SiftError> {
    unsafe {
        if !bm25a_build_inv_after(bs.inv, doc.blk, doc.off_num) {
            spill(bs)?;
        }
        let (mut n, mut terms, mut dl) = analyze_terms(bs, doc, text)?;
        let mut fits = n >= 0 && admit_terms(bs, terms, n)?;
        let empty = bs.inv_empty();
        if !fits && !empty {
            spill(bs)?;
            if n < 0 {
                (n, terms, dl) = analyze_terms(bs, doc, text)?;
            }
            fits = n >= 0 && admit_terms(bs, terms, n)?;
        }
        if !fits {
            let mut src = BuildTextBuf::new(text.len());
            src.buf.extend_from_slice(text);
            src.len = text.len();
            build_stream_doc(bs, doc, Some(&src), ptr::null(), ptr::null())?;
        } else {
            let need_spill = bm25a_build_inv_add_attrs_try(Bm25aBuildInvAddAttrsTryArgs {
                inv: bs.inv,
                blk: doc.blk,
                off: doc.off_num,
                terms,
                n,
                dl,
                attrs: doc.attrs.as_ptr(),
                nulls: doc.nulls,
            })?;
            if need_spill {
                spill(bs)?;
            }
        }
        bs.indexed += 1.0;
        Ok(())
    }
}
pub(crate) fn flush_page(bs: &mut BuildCtx) -> Result<(), SiftError> {
    if !bs.docs.is_empty() {
        let mut need_sort = false;
        for i in 1..bs.docs.len() {
            if bs.docs[i - 1].off_num > bs.docs[i].off_num {
                need_sort = true;
                break;
            }
        }
        if need_sort {
            sift_host::sort::sort_unstable_by_key(&mut bs.docs[..], |d| (d.blk, d.off_num));
        }
        let docs = core::mem::take(&mut bs.docs);
        let text = core::mem::take(&mut bs.text);
        for d in &docs {
            let slice = &text[d.off as usize..(d.off + d.len) as usize];
            analyze_doc(bs, d, slice)?;
        }
    }
    bs.docs.clear();
    bs.text.clear();
    progress_docs(bs, false);
    check_interrupts()
}
