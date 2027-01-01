use crate::SiftSegEntry;
use crate::consts::KNOB_RANGE_BYTES;
use crate::index_access::build::document_run::{DocumentSource, build_document_run};
use crate::index_access::build::progress::{build_progress_merge_rs, build_progress_write_rs};
use crate::index_access::build::ranges::ranges_write;
use crate::index_access::build::{
    BuildCtx, PHASE_MERGE, PHASE_SPILL, PHASE_WRITE, PageDoc, build_analyzer_reset, progress_docs, progress_phase,
};
use crate::index_access::check_interrupts;
use crate::index_access::host::build::{bm25a_build_merge_limits, bm25a_build_progress_mem};
use crate::index_access::host::system::{
    bm25a_mcxt_mem_allocated, bm25a_mcxt_reset, bm25a_mem_sample, bm25a_pfree, bm25a_rel_name,
};
use crate::index_access::pack_tid;
use crate::index_access::safe_requests::{limit, test_setting};
use crate::index_access::sqlstate::PROGRAM_LIMIT_EXCEEDED;
use crate::inv_api::{add_document, spill_buffer};
use crate::runs::CSiftRun;
use core::ffi::c_int;
use sift_abi::format::MAX_DIRECTORY_SEGMENTS as SIFT_DIR_WIDE_MAX;
use sift_bm25::merge_policy::{RunLimits, RunMetric, build_group_end, build_relax_df_limit};
use sift_bm25::mig_heavy::build_runs::{RunHost, compact_runs};
use sift_host::SiftError;
use sift_pg_base::abi::consts::SIFT_DIR_POLICY_MAX;
use sift_pg_base::pg::McxtOps;
use sift_pg_base::pg::PgError;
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
pub(crate) fn run_metric_of(m: &CSiftRun) -> RunMetric {
    RunMetric { ndocs: m.ndocs, maxdf: m.maxdf, maxblob: m.maxblob, dict: m.dict, level: m.level }
}
pub(crate) fn compute_group_ends(runs: &[RunMetric], lim: RunLimits) -> Vec<usize> {
    core::iter::successors(Some(0usize), |&i| (i < runs.len()).then(|| build_group_end(runs, i, lim).max(i + 1)))
        .skip(1)
        .collect()
}
pub(crate) fn build_scan_left(bs: &mut BuildCtx<'_>) -> usize {
    unsafe {
        let inv_bytes = bs.inv.as_deref().map_or(0, |driver| driver.allocated_bytes());
        bs.scan_bytes = bm25a_mcxt_mem_allocated(bs.cxt.as_ptr(), true) + inv_bytes;
        bs.scan_budget.saturating_sub(bs.scan_bytes)
    }
}
fn next_seg_gen(bs: &mut BuildCtx<'_>) -> Result<u64, SiftError> {
    if bs.segs.len() >= SIFT_DIR_WIDE_MAX {
        let rname = unsafe { sift_pg_base::guard::cstr_or_empty(bm25a_rel_name(bs.index)) };
        return Err(SiftError::invariant(format!("sift: build of \"{rname}\" ran out of directory entries")));
    }
    let seg_gen = (bs.segs.len() + 1) as u64;
    progress_write(bs)?;
    Ok(seg_gen)
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct WriteProgress {
    total: u64,
    written: u64,
    blocks: u64,
}

impl WriteProgress {
    pub(crate) fn report(self, docs: u64) -> Result<(), SiftError> {
        // SAFETY: only the leader reports writes after its scan.
        unsafe { build_progress_write_rs(true, false, self.total, self.written, self.blocks, docs, false) }
    }
}

fn closed_buffer() -> SiftError {
    SiftError::invariant("sift: posting buffer is closed")
}
impl<'a> BuildCtx<'a> {
    pub(crate) fn target(&self) -> Result<&'a sift_abi::HostWriteTarget, SiftError> {
        self.wt.ok_or_else(|| SiftError::invariant("index build has no write target"))
    }
    pub(crate) fn inv_empty(&self) -> bool {
        self.inv.as_deref().is_none_or(|driver| driver.ndocs == 0)
    }
    pub(crate) fn spill_space(&self) -> usize {
        self.inv.as_deref().map_or(0, |driver| driver.spill_space())
    }
    fn park_inv(&mut self) -> Result<(), SiftError> {
        let driver = self.inv.as_deref_mut().ok_or_else(closed_buffer)?;
        crate::index_access::guarded_call(|| driver.park())
    }
    pub(crate) fn unpark_inv(&mut self) -> Result<(), SiftError> {
        let driver = self.inv.as_deref_mut().ok_or_else(closed_buffer)?;
        crate::index_access::guarded_call(|| driver.reset())
    }
    pub(crate) fn free_inv(&mut self) -> Result<(), SiftError> {
        self.inv.take().ok_or_else(closed_buffer)?.finish();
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
    fn place(&mut self, _first: usize, count: usize, slot: usize, level: i32) -> Result<RunMetric, SiftError> {
        if count > 1 {
            let bs = &mut *self.bs;
            let inputs = bs.runs.drain(slot..slot + count).collect();
            let merged = bs.cxt.switch(|| unsafe {
                crate::dispatch::host_try(|| crate::runs::entry::sift_merge_to_run(inputs, self.budget, bs.home))?
            })?;
            bs.runs.insert(slot, merged);
        }
        let run = &mut *self.bs.runs[slot];
        run.level = level;
        Ok(run_metric_of(run))
    }
    fn unpark(&mut self) -> Result<(), SiftError> {
        self.bs.unpark_inv()
    }
}
fn build_add_run<'a>(bs: &mut BuildCtx<'a>, run: &'a mut CSiftRun) -> Result<(), SiftError> {
    if run.storage.mem < run.storage.len {
        bs.spills += 1;
    }
    bm25a_build_progress_mem(bs.scan_bytes, bs.budget, bs.spills);
    bs.runs.push(run);
    let (mut df, mut blob, mut dict, mut fanin) = (0u64, 0u64, 0u64, 0);
    bm25a_build_merge_limits(bs.budget, bs.f21, &mut df, &mut blob, &mut dict, &mut fanin);
    let lim = RunLimits { docs: build_group_docs(bs), df, blob, dict };
    let mut metrics: Vec<RunMetric> = bs.runs.iter().map(|r| run_metric_of(r)).collect();
    let mut host = CompactionHost { bs, budget: 0 };
    compact_runs(&mut host, &mut metrics, fanin.max(1) as usize, lim)?;
    Ok(())
}
pub(crate) fn spill(bs: &mut BuildCtx<'_>) -> Result<(), SiftError> {
    let phase = bs.phase;
    bm25a_mem_sample();
    progress_phase(bs, PHASE_SPILL)?;
    let run = crate::host::guarded(|| unsafe {
        spill_buffer(bs.inv.as_deref_mut().ok_or_else(closed_buffer)?, bs.cxt, bs.home)
    })?;
    build_add_run(bs, run)?;
    progress_phase(bs, phase)
}
#[sift_pg_base::pg::pg_entry(entry = progress_merge_cb_entry, abi = "C")]
unsafe fn progress_merge_cb(done: u64, total: u64) -> Result<(), sift_host::SiftError> {
    unsafe {
        if total == 0 {
            return Ok(());
        }
        build_progress_merge_rs(done, total, false)?;
    }
    Ok(())
}
fn spool_ranges(bs: &BuildCtx<'_>, runs: &[&mut CSiftRun]) -> bool {
    if bs.shared.is_none() {
        return false;
    }
    if test_setting(KNOB_RANGE_BYTES) > 0 {
        return true;
    }
    runs.iter().any(|r| r.storage.mem < r.storage.len)
}
pub(crate) fn shrink_group<'a>(
    runs: Vec<&'a mut CSiftRun>,
    target: usize,
    budget: usize,
    home: &mut crate::runs::CRunHome,
) -> Result<Vec<&'a mut CSiftRun>, SiftError> {
    unsafe { crate::dispatch::host_try(|| crate::runs::entry::sift_shrink_runs(runs, target as i32, budget, home))? }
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
    pub(crate) fn write_progress(&self) -> Option<WriteProgress> {
        (self.scanned && !self.is_worker).then_some(WriteProgress {
            total: self.write_docs,
            written: self.written,
            blocks: self.write_blocks,
        })
    }

    fn segment_spec(&self, generation: u64) -> Result<sift_bm25::write::SegmentSpec, SiftError> {
        use sift_bm25::segment::attributes::AttributeLayout;
        let attributes = AttributeLayout::new(usize::from(self.attr_layout & 255), (self.attr_layout >> 8) as u8)?;
        let large = unsafe { crate::seg_abi::seg_wt_bm25_f21(self.wt) };
        Ok(crate::write::segment_spec(
            generation,
            large,
            self.cfg.nfields as usize,
            attributes,
            self.positions,
            self.sref.k1,
            self.sref.b,
        ))
    }

    fn write_buffer(&mut self, generation: u64) -> Result<SiftSegEntry, SiftError> {
        let spec = self.segment_spec(generation)?;
        let progress = self.write_progress();
        let target = self.target()?;
        let driver = self.inv.as_deref_mut().ok_or_else(closed_buffer)?;
        let work = crate::write::IndexWorkspace { budget: driver.budget, arena: None, columns: None, progress };
        let pages = crate::write::TargetPages::new(target);
        driver.write_to_segment(pages, spec, &work).map(|(entry, _)| entry.into())
    }

    fn write_runs(
        &mut self,
        runs: &mut [&mut CSiftRun],
        generation: u64,
        budget: usize,
    ) -> Result<SiftSegEntry, SiftError> {
        let mut spec = self.segment_spec(generation)?;
        crate::index_access::in_context(c"sift run merge", true, |_| unsafe {
            let (readers, positions, _) = crate::runs::sift_rs_r3_runs_open_readers(runs, budget)?;
            let inputs = readers.iter_mut().map(|reader| reader.build_input()).collect::<Result<Vec<_>, _>>()?;
            spec.positions = positions;
            let progress = self.write_progress();
            let arena = self
                .shared
                .and_then(|shared| shared.storage().arena.cast::<sift_abi::handles::SiftSpoolArena>().as_ref());
            let work = crate::write::IndexWorkspace { budget, arena, columns: None, progress };
            let pages = crate::write::TargetPages::new(self.target()?);
            let (entry, _) = sift_bm25::write::write_sorted_runs(inputs, pages, spec, &work)?;
            crate::runs::entry::sift_runs_close(runs)?;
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
        if bs.runs.is_empty() && !inv_empty {
            let room = build_scan_left(bs);
            if !bs.inv.as_deref().ok_or_else(closed_buffer)?.write_fits(room) {
                spill(bs)?;
            }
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
        if bs.inv.is_some() {
            let ie = bs.inv_empty();
            if !ie {
                spill(bs)?;
            }
            if bs.scanned {
                bs.free_inv()?;
            }
        }
        let metrics: Vec<RunMetric> = bs.runs.iter().map(|r| run_metric_of(r)).collect();
        let relaxed = build_relax_df_limit(&metrics, lim, room.max(0) as usize, wide_room.max(0) as usize);
        let Some(new_lim) = relaxed else {
            let rname = sift_pg_base::guard::cstr_or_empty(bm25a_rel_name(bs.index));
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
                let sp = spool_ranges(bs, &bs.runs[i..end]);
                let docs: Vec<_> = metrics[i..end].iter().map(|run| run.ndocs).collect();
                total_work += crate::runs::entry::sift_shrink_work(&docs, group_fanin(bs, sp), bs.budget);
                i = end;
            }
            bs.home.merge_done = 0;
            bs.home.merge_total = total_work;
            bs.home.progress = if bs.is_worker { None } else { Some(progress_merge_cb_entry) };
            if !bs.is_worker {
                crate::index_access::build::progress::begin_merge(
                    bs.runs.len() as u64,
                    total_work,
                    bs.phase != PHASE_MERGE,
                )?;
            }
        }
        progress_phase(bs, PHASE_MERGE)?;
        let mut inputs = core::mem::take(&mut bs.runs).into_iter();
        let mut first = 0usize;
        for &end in &ends {
            let mut runs: Vec<_> = inputs.by_ref().take(end - first).collect();
            let sp = spool_ranges(bs, &runs);
            let fanin = group_fanin(bs, sp) as usize;
            if runs.len() > fanin {
                if bs.scanned && !bs.is_worker {
                    let (done, total) = (bs.home.merge_done, bs.home.merge_total);
                    if total > 0 {
                        build_progress_merge_rs(done, total, false)?;
                    }
                }
                progress_phase(bs, PHASE_MERGE)?;
                runs = shrink_group(runs, fanin, bs.budget, bs.home)?;
            }
            let seg_gen = next_seg_gen(bs)?;
            let mut entry = SiftSegEntry::default();
            let sp_now = spool_ranges(bs, &runs);
            let wrote_parallel = match bs.shared {
                Some(shared) => ranges_write(bs, shared, &mut runs, sp_now, seg_gen, &mut entry)?,
                None => false,
            };
            if !wrote_parallel {
                entry = bs.write_runs(&mut runs, seg_gen, write_budget)?;
            }
            for run in runs {
                bm25a_pfree(run);
            }
            bs.segs.push(entry);
            progress_written(bs, &entry)?;
            first = end;
        }
        if bs.scanned {
            let (done, total) = (bs.home.merge_done, bs.home.merge_total);
            if done != total {
                return Err(SiftError::invariant("sift: build run merge work did not match its plan"));
            }
        }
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
    let cx = bs.scan()?.stream;
    let run = cx.switch(|| build_document_run(bs, doc, source, cx));
    unsafe { bm25a_mcxt_reset(Some(cx)) };
    let unparked = bs.unpark_inv();
    let run = run?;
    unparked?;
    build_add_run(bs, run)?;
    progress_phase(bs, phase)
}
/// Adds a document to the buffer and tells if that is full now, or returns `None` when it has no room.
fn add_doc(bs: &mut BuildCtx<'_>, doc: &PageDoc, text: &[u8]) -> Result<Option<bool>, SiftError> {
    let room = build_scan_left(bs).saturating_sub(bs.spill_space());
    bs.analyzer.set_budget(room);
    let Some(words) = bs.analyzer.document(text, doc.keyed.then_some(doc.key))? else {
        return Ok(None);
    };
    let room = room.saturating_sub(words.terms.len() * 16);
    add_document(
        bs.inv.as_deref_mut().ok_or_else(closed_buffer)?,
        bs.cxt,
        pack_tid(doc.blk, doc.off_num),
        words.terms,
        words.length,
        doc,
        room,
    )
}
pub(crate) fn analyze_doc(bs: &mut BuildCtx<'_>, doc: &PageDoc, text: &[u8]) -> Result<(), SiftError> {
    if !bs.inv.as_deref().ok_or_else(closed_buffer)?.after(pack_tid(doc.blk, doc.off_num)) {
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
