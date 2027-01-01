use crate::SiftSegEntry;
use crate::consts::KNOB_RANGE_BYTES;
use crate::index_access::build::document_run::{DocumentSource, build_document_run};
use crate::index_access::build::progress::{build_progress_merge_rs, build_progress_write_rs};
use crate::index_access::build::ranges::ranges_write;
use crate::index_access::build::{
    BuildCtx, PHASE_MERGE, PHASE_SPILL, PHASE_WRITE, PageDoc, build_analyzer_reset, progress_docs, progress_phase,
};
use crate::index_access::host::build::{
    Bm25aRunMeta, bm25a_build_inv_after, bm25a_build_inv_spill_try, bm25a_build_merge_limits,
    bm25a_build_merge_to_run_try, bm25a_build_progress_mem, bm25a_build_shrink_runs_try,
};
use crate::index_access::host::system::{
    bm25a_mcxt_mem_allocated, bm25a_mcxt_reset, bm25a_mem_sample, bm25a_pfree, bm25a_rel_name,
};
use crate::index_access::pack_tid;
use crate::index_access::ranges_exec::{build_home_merge_progress_rs, build_run_meta_rs, build_run_set_level_rs};
use crate::index_access::safe_requests::{limit, test_setting};
use crate::index_access::sqlstate::PROGRAM_LIMIT_EXCEEDED;
use crate::index_access::{check_interrupts, with_mcxt};
use crate::inv_api::inv_add;
use crate::inv_api::inv_admit;
use crate::inv_driver::RowAttributes;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::format::MAX_DIRECTORY_SEGMENTS as SIFT_DIR_WIDE_MAX;
use sift_bm25::merge_policy::{RunLimits, RunMetric, build_group_end, build_relax_df_limit};
use sift_bm25::mig_heavy::build_runs::{RunHost, compact_runs};
use sift_host::SiftError;
use sift_pg_base::abi::consts::SIFT_DIR_POLICY_MAX;
use sift_pg_base::pg::PgError;
use sift_pg_base::pg::{McxtOps, McxtRef};
const BUILD_SMALL_SCAN: usize = 1usize << 20;
const LIMIT_MAX_SEGMENTS: c_int = 5;
#[inline]
pub(crate) fn build_scan_total(bs: &BuildCtx<'_>) -> usize {
    bs.scan_budget * bs.nparticipants.max(1)
}
#[inline]
pub(crate) fn build_group_docs(bs: &BuildCtx<'_>) -> u64 {
    let scan = build_scan_total(bs);
    if scan <= BUILD_SMALL_SCAN { (scan / 64) as u64 } else { u64::MAX }
}
pub(crate) fn run_metric_of(run: *const c_void) -> RunMetric {
    let mut m = Bm25aRunMeta::default();
    unsafe { build_run_meta_rs(run.cast(), &mut m) };
    RunMetric { ndocs: m.ndocs, maxdf: m.maxdf, maxblob: m.maxblob, dict: m.dict, level: m.level }
}
pub(crate) fn compute_group_ends(runs: &[RunMetric], lim: RunLimits) -> Vec<usize> {
    core::iter::successors(Some(0usize), |&i| (i < runs.len()).then(|| build_group_end(runs, i, lim).max(i + 1)))
        .skip(1)
        .collect()
}
pub(crate) fn build_scan_left(bs: &mut BuildCtx<'_>) -> usize {
    unsafe {
        let inv_bytes = bs.buffer().map_or(0, |driver| driver.allocated_bytes());
        bs.scan_bytes = bm25a_mcxt_mem_allocated(bs.cxt, true) + inv_bytes;
        bs.scan_budget.saturating_sub(bs.scan_bytes)
    }
}
fn next_seg_gen(bs: &mut BuildCtx<'_>) -> Result<u64, SiftError> {
    if bs.segs.len() >= SIFT_DIR_WIDE_MAX {
        let rname = unsafe { sift_pg_base::guard::cstr_or_empty(bm25a_rel_name(bs.index.as_ptr())) };
        return Err(SiftError::invariant(format!("sift: build of \"{rname}\" ran out of directory entries")));
    }
    let seg_gen = (bs.segs.len() + 1) as u64;
    progress_write(bs)?;
    Ok(seg_gen)
}
impl BuildCtx<'_> {
    fn buffer(&self) -> Option<&sift_bm25::inv_driver::InvDriver> {
        // SAFETY: the build owns the driver until free_inv clears the handle.
        unsafe { self.inv.as_ref().map(|inv| &(*inv.rs).0) }
    }
    fn buffer_mut(&mut self) -> &mut sift_bm25::inv_driver::InvDriver {
        // SAFETY: only the scanning participant parks or resets its live driver.
        unsafe { &mut (*(*self.inv).rs).0 }
    }
    pub(crate) fn inv_empty(&self) -> bool {
        self.buffer().is_none_or(|driver| driver.ndocs == 0)
    }
    pub(crate) fn spill_space(&self) -> usize {
        self.buffer().map_or(0, |driver| driver.spill_space())
    }
    fn park_inv(&mut self) -> Result<(), SiftError> {
        crate::index_access::guarded_call(|| self.buffer_mut().park())
    }
    pub(crate) fn unpark_inv(&mut self) -> Result<(), SiftError> {
        crate::index_access::guarded_call(|| self.buffer_mut().reset())
    }
    pub(crate) fn free_inv(&mut self) -> Result<(), SiftError> {
        crate::index_access::guarded_call(|| unsafe { crate::inv_api::sift_inv_free(self.inv) })?;
        self.inv = ptr::null_mut();
        Ok(())
    }
}
struct CompactionHost<'a, 'b> {
    bs: &'a mut BuildCtx<'b>,
    budget: usize,
}
impl RunHost for CompactionHost<'_, '_> {
    fn park(&mut self) -> Result<usize, SiftError> {
        self.bs.park_inv()?;
        self.budget = self.bs.budget.min(build_scan_left(self.bs));
        let (mut _df, mut _bl, mut _di, mut fanin) = (0u64, 0u64, 0u64, 0);
        bm25a_build_merge_limits(self.budget, self.bs.f21, &mut _df, &mut _bl, &mut _di, &mut fanin);
        Ok(fanin.max(1) as usize)
    }
    fn place(&mut self, first: usize, count: usize, slot: usize, level: i32) -> Result<RunMetric, SiftError> {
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
pub(crate) fn build_add_run(bs: &mut BuildCtx<'_>, run: *mut c_void) -> Result<(), SiftError> {
    let mut rm = Bm25aRunMeta::default();
    unsafe { build_run_meta_rs(run.cast_const().cast(), &mut rm) };
    if rm.is_spilled {
        bs.spills += 1;
    }
    bm25a_build_progress_mem(bs.scan_bytes, bs.budget, bs.spills);
    bs.runs.push(run);
    let (mut df, mut blob, mut dict, mut fanin) = (0u64, 0u64, 0u64, 0);
    bm25a_build_merge_limits(bs.budget, bs.f21, &mut df, &mut blob, &mut dict, &mut fanin);
    let lim = RunLimits { docs: build_group_docs(bs), df, blob, dict };
    let mut metrics: Vec<RunMetric> = bs.runs.iter().map(|&r| run_metric_of(r)).collect();
    let mut host = CompactionHost { bs, budget: 0 };
    compact_runs(&mut host, &mut metrics, fanin.max(1) as usize, lim)?;
    host.bs.runs.truncate(metrics.len());
    Ok(())
}
pub(crate) fn spill(bs: &mut BuildCtx<'_>) -> Result<(), SiftError> {
    let phase = bs.phase;
    bm25a_mem_sample();
    progress_phase(bs, PHASE_SPILL)?;
    let run = unsafe { bm25a_build_inv_spill_try(bs.inv, bs.home) }?;
    build_add_run(bs, run)?;
    progress_phase(bs, phase)
}
pub(crate) unsafe extern "C" fn progress_segment_cb(arg: *mut c_void, docs: u64) {
    unsafe {
        let bs = &*(arg.cast::<BuildCtx<'_>>());
        crate::host::unwrap_or_raise(bs.write_progress(docs));
    }
}
unsafe extern "C" fn progress_merge_cb(done: u64, total: u64) {
    unsafe {
        if total == 0 {
            return;
        }
        crate::host::unwrap_or_raise(build_progress_merge_rs(done, total, false));
    }
}
fn spool_ranges(bs: &BuildCtx<'_>, runs: &[*mut c_void]) -> bool {
    if bs.shared.is_none() {
        return false;
    }
    if test_setting(KNOB_RANGE_BYTES) > 0 {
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
fn group_fanin(bs: &BuildCtx<'_>, spool: bool) -> c_int {
    let b = if spool { bs.shared_budget } else { bs.budget };
    let (mut _d, mut _b, mut _di, mut fanin) = (0u64, 0u64, 0u64, 0);
    bm25a_build_merge_limits(b, bs.f21, &mut _d, &mut _b, &mut _di, &mut fanin);
    fanin.max(1)
}
fn progress_write(bs: &mut BuildCtx<'_>) -> Result<(), SiftError> {
    if bs.scanned && !bs.is_worker {
        unsafe { build_progress_write_rs(true, false, bs.write_docs, bs.written, bs.write_blocks, 0, true) }?;
    }
    progress_phase(bs, PHASE_WRITE)
}
fn progress_written(bs: &mut BuildCtx<'_>, entry: &SiftSegEntry) -> Result<(), SiftError> {
    if bs.scanned && !bs.is_worker {
        unsafe {
            build_progress_write_rs(true, false, bs.write_docs, bs.written, bs.write_blocks, entry.ndocs, false)
        }?;
    }
    bs.written += entry.ndocs;
    Ok(())
}
impl BuildCtx<'_> {
    fn write_progress(&self, docs: u64) -> Result<(), SiftError> {
        unsafe {
            build_progress_write_rs(
                self.scanned,
                self.is_worker,
                self.write_docs,
                self.written,
                self.write_blocks,
                docs,
                false,
            )
        }
    }

    fn segment_spec(&self, generation: u64) -> Result<sift_bm25::write::SegmentSpec, SiftError> {
        use sift_bm25::segment::attributes::AttributeLayout;
        let attributes = AttributeLayout::new(usize::from(self.attr_layout & 255), (self.attr_layout >> 8) as u8)?;
        let large = unsafe { crate::seg_abi::seg_wt_bm25_f21(self.wt) };
        let (format, fields) = crate::write::segment_format(large, self.cfg.nfields as usize, attributes);
        Ok(sift_bm25::write::SegmentSpec {
            generation,
            format,
            fields,
            attributes,
            positions: self.positions,
            k1: self.sref.k1,
            b: self.sref.b,
        })
    }

    fn write_buffer(&mut self, generation: u64) -> Result<SiftSegEntry, SiftError> {
        let spec = self.segment_spec(generation)?;
        let driver = unsafe { &mut (*(*self.inv).rs).0 };
        let report = |docs| self.write_progress(docs);
        let work =
            crate::write::IndexWorkspace { budget: driver.budget, arena: None, columns: None, progress: Some(&report) };
        let pages = crate::write::TargetPages::new(unsafe { &*self.wt });
        driver.write_to_segment(pages, spec, &work).map(|(entry, _)| entry.into())
    }

    fn write_runs(
        &mut self,
        group: core::ops::Range<usize>,
        generation: u64,
        budget: usize,
    ) -> Result<SiftSegEntry, SiftError> {
        let mut spec = self.segment_spec(generation)?;
        crate::index_access::in_context(c"sift run merge", true, |_| unsafe {
            let count = group.len();
            let runs = self.runs[group].as_mut_ptr().cast();
            let (raw, positions, _) = crate::runs::sift_rs_r3_runs_open_readers(runs, count as i32, budget)?;
            let readers = sift_pg_base::guard::opt_slice_mut(raw, count);
            let inputs = readers.iter_mut().map(|reader| reader.build_input()).collect::<Result<Vec<_>, _>>()?;
            spec.positions = positions;
            let report = |docs| self.write_progress(docs);
            let arena = self
                .shared
                .and_then(|shared| shared.storage().arena.cast::<sift_abi::handles::SiftSpoolArena>().as_ref());
            let work = crate::write::IndexWorkspace { budget, arena, columns: None, progress: Some(&report) };
            let pages = crate::write::TargetPages::new(&*self.wt);
            let (entry, _) = sift_bm25::write::write_sorted_runs(inputs, pages, spec, &work)?;
            crate::runs::entry::sift_runs_close(runs, count as i32)?;
            Ok(entry.into())
        })
    }
}

pub(crate) fn end_segment(bs: &mut BuildCtx<'_>) -> Result<(), SiftError> {
    unsafe {
        let (mut df, mut blob, mut dict, mut _f) = (0u64, 0u64, 0u64, 0);
        bm25a_build_merge_limits(bs.budget, bs.f21, &mut df, &mut blob, &mut dict, &mut _f);
        let mut lim = RunLimits { docs: build_group_docs(bs), df, blob, dict };
        let small = build_scan_total(bs) <= BUILD_SMALL_SCAN;
        let write_budget = if small { bs.budget / 2 } else { bs.budget };
        let policy_max = (limit(LIMIT_MAX_SEGMENTS, SIFT_DIR_POLICY_MAX as u64) as i32).max(1);
        let remaining_bounds = (bs.bounds.len().saturating_sub(bs.nextbound)) as i32;
        let room = policy_max - (bs.segs.len() as i32) - remaining_bounds;
        let wide_room = (SIFT_DIR_WIDE_MAX as i32) - (bs.segs.len() as i32) - remaining_bounds;
        let phase = bs.phase;
        let inv_empty = bs.inv_empty();
        if bs.runs.is_empty() && !inv_empty && !crate::inv_api::sift_inv_write_fits(&*bs.inv, build_scan_left(bs)) {
            spill(bs)?;
        }
        if bs.runs.is_empty() {
            let inv_empty2 = bs.inv_empty();
            if !inv_empty2 {
                let seg_gen = next_seg_gen(bs)?;
                let entry = bs.write_buffer(seg_gen)?;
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
        let relaxed = build_relax_df_limit(&metrics, lim, room.max(0) as usize, wide_room.max(0) as usize);
        let Some(new_lim) = relaxed else {
            let rname = sift_pg_base::guard::cstr_or_empty(bm25a_rel_name(bs.index.as_ptr()));
            return Err(PgError::new(
                PROGRAM_LIMIT_EXCEEDED,
                format!("index \"{rname}\" would need more than {SIFT_DIR_WIDE_MAX} segments"),
            )
            .hint("Index the table in parts, such as its partitions.")
            .into());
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
                if bs.is_worker { None } else { Some(progress_merge_cb) },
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
                    build_home_merge_progress_rs(bs.home.cast(), false, None, &mut done, &mut total, 0);
                    if total > 0 {
                        build_progress_merge_rs(done, total, false)?;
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
            let wrote_parallel = match bs.shared {
                Some(shared) => ranges_write(bs, shared, first, n, sp_now, seg_gen, &mut entry)?,
                None => false,
            };
            if !wrote_parallel {
                entry = bs.write_runs(first..first + n, seg_gen, write_budget)?;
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
                return Err(SiftError::invariant("sift: build run merge work did not match its plan"));
            }
        }
        bs.runs.clear();
        progress_phase(bs, if bs.scanned { PHASE_WRITE } else { phase })
    }
}
pub(crate) fn build_key_room(bs: &mut BuildCtx<'_>, needed: usize) -> Result<bool, SiftError> {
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
    bs: &mut BuildCtx<'_>,
    doc: &PageDoc,
    source: DocumentSource<'_, '_>,
) -> Result<(), SiftError> {
    let phase = bs.phase;
    build_analyzer_reset(bs)?;
    let empty = bs.inv_empty();
    if !empty {
        spill(bs)?;
    }
    bs.park_inv()?;
    progress_phase(bs, PHASE_SPILL)?;
    // SAFETY: the context is reset after everything in it has been dropped.
    let cx = unsafe { McxtRef::from_raw(bs.streamcxt) };
    let run = cx.switch(|| build_document_run(bs, doc, source, cx));
    unsafe { bm25a_mcxt_reset(bs.streamcxt) };
    let unparked = bs.unpark_inv();
    let run = run?;
    unparked?;
    build_add_run(bs, run.cast())?;
    progress_phase(bs, phase)
}
/// Adds a document to the buffer and tells if that is full now, or returns `None` when it has no room.
fn add_doc(bs: &mut BuildCtx<'_>, doc: &PageDoc, text: &[u8]) -> Result<Option<bool>, SiftError> {
    let room = build_scan_left(bs).saturating_sub(bs.spill_space());
    bs.analyzer.set_budget(room);
    let Some(words) = bs.analyzer.document(text, doc.keyed.then_some(doc.key))? else {
        return Ok(None);
    };
    let (key, attributes) = (pack_tid(doc.blk, doc.off_num), RowAttributes { values: &doc.attrs, nulls: doc.nulls });
    let room = room.saturating_sub(words.terms.len() * 16);
    // SAFETY: the build owns the buffer.
    unsafe {
        if !inv_admit(bs.inv, words.terms, room) {
            return Ok(None);
        }
        inv_add(bs.inv, key, words.terms, words.length, attributes, true).map(Some)
    }
}
pub(crate) fn analyze_doc(bs: &mut BuildCtx<'_>, doc: &PageDoc, text: &[u8]) -> Result<(), SiftError> {
    // SAFETY: the build owns the buffer.
    if !unsafe { bm25a_build_inv_after(bs.inv, doc.blk, doc.off_num) } {
        spill(bs)?;
    }
    let mut added = add_doc(bs, doc, text)?;
    if added.is_none() && !bs.inv_empty() {
        spill(bs)?;
        added = add_doc(bs, doc, text)?;
    }
    match added {
        None => build_stream_doc(bs, doc, DocumentSource::Bytes(text))?,
        Some(true) => spill(bs)?,
        Some(false) => {}
    }
    bs.indexed += 1.0;
    Ok(())
}
pub(crate) fn flush_page(bs: &mut BuildCtx<'_>) -> Result<(), SiftError> {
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
    progress_docs(bs, false)?;
    check_interrupts()
}
