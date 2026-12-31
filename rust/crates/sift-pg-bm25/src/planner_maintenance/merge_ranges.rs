use super::budget::in_merge_context;
use super::host;
use super::open_segment::TextSegment;
use super::pg_syms::pg_try;
use crate::SiftSegEntry;
use crate::bm25::{
    sift_mem_par_budget, sift_par_end, sift_par_enter, sift_par_launch, sift_par_setup, sift_par_stop, sift_par_wait,
    sift_par_worker_end, sift_store_new_gen,
};
use crate::consts::{MAX_MERGE_FANIN, MAX_RANGES, RANGES_PER_PARTICIPANT};
use crate::dispatch::io::seg_maint_budget;
use crate::fielddl_api::sift_seg_index_nfields;
use crate::host::{pg_mem_sample, unwrap_or_raise};
use crate::index_access::build::ranges::{ranges_stitch_impl, ranges_worker_impl};
use crate::index_access::shared_build::BuildShare;
use crate::index_access::{in_context, pg_call, with_current};
use crate::runs::CSiftTermCut;
use crate::runs::entry::sift_runs_write;
use crate::runs::segs_api::{
    sift_run_from_segment, sift_seg_read_plan_admit, sift_segs_cuts, sift_segs_write, sift_segs_write_docs,
};
use crate::seg_abi::{CSiftScoreRef, CSiftSegment};
use crate::text_index::TextIndex;
use crate::writer::sift_segw_score_ref;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::handles::DsmSegment;
use sift_abi::{HostParallelLeader, HostRel, HostWriteTarget};
use sift_bm25::SIFT_MAX_TERM_BYTES;
use sift_bm25::build_plan::merge_range_bytes;
use sift_host::SiftError;
use sift_pg_base::abi::consts::SIFT_BUDGET_MAINT_MEM;
use sift_pg_base::pg::{McxtOps, McxtRef, guard};
use sift_pg_sys::pg;

/// The segments of a merge that have live documents.
struct Live<'cx> {
    segs: Vec<TextSegment<'cx>>,
    docs: u64,
    length: u64,
}

impl<'cx> Live<'cx> {
    /// Opens them in `cx`, to be read through a small ring of buffers.
    fn open(index: &'cx TextIndex, inputs: &[SiftSegEntry], cx: McxtRef<'cx>) -> Result<Self, SiftError> {
        // SAFETY: the function takes no pointers.
        let ring =
            cx.switch(|| guard(|| unsafe { pg::GetAccessStrategy(pg::BufferAccessStrategyType::BAS_BULKREAD) }))?;
        let mut live = Self { segs: Vec::with_capacity(inputs.len()), docs: 0, length: 0 };
        for entry in inputs {
            let mut seg = TextSegment::open(index, entry, cx, true)?;
            // SAFETY: the ring lives in the context of the segment.
            unsafe { seg.read_through(ring.cast()) };
            let (docs, length) = seg.live_totals()?;
            if docs > 0 {
                live.segs.push(seg);
                live.docs += docs;
                live.length += length;
            }
        }
        Ok(live)
    }

    fn pointers(&self) -> Vec<*mut CSiftSegment> {
        self.segs.iter().map(TextSegment::as_ptr).collect()
    }

    fn release(&mut self) {
        self.segs.iter_mut().for_each(TextSegment::release);
    }
}

/// Merges segments that are too many to be open at once: each one becomes a run first.
fn merge_runs(
    index: &TextIndex,
    writer: &HostWriteTarget,
    inputs: &[SiftSegEntry],
    score: &CSiftScoreRef,
) -> Result<Option<SiftSegEntry>, SiftError> {
    in_merge_context(c"sift segment stream merge", true, |cx, _| {
        let mut runs = Vec::with_capacity(inputs.len());
        for entry in inputs {
            let run = in_context(c"sift segment dump", false, |seg_cx| {
                let seg = TextSegment::open(index, entry, seg_cx, true)?;
                // SAFETY: the segment is open, and the run is made in the context of the merge.
                cx.switch(|| pg_try(|| unsafe { sift_run_from_segment(seg.as_ptr(), score, cx.as_ptr()) }))
            })?;
            if !run.is_null() {
                runs.push(run);
            }
        }
        if runs.is_empty() {
            return Ok(None);
        }
        let mut merged = SiftSegEntry::default();
        // SAFETY: the runs live in the context of the merge.
        pg_try(|| unsafe {
            let (list, count, generation) =
                (runs.as_mut_ptr(), runs.len() as c_int, sift_store_new_gen(index.as_ptr()));
            sift_runs_write(list, count, writer.as_ptr(), generation, score, &mut merged)
        })?;
        Ok(Some(merged))
    })
}

fn merge_alone(
    index: &TextIndex,
    writer: &HostWriteTarget,
    inputs: &[SiftSegEntry],
    score: &CSiftScoreRef,
) -> Result<Option<SiftSegEntry>, SiftError> {
    in_merge_context(c"sift segment merge", false, |cx, budget| {
        let live = Live::open(index, inputs, cx)?;
        let mut segs = live.pointers();
        if segs.is_empty() {
            return Ok(None);
        }
        let mut merged = SiftSegEntry::default();
        // SAFETY: the segments are open until `live` is dropped.
        pg_try(|| unsafe {
            let (list, count, generation) =
                (segs.as_mut_ptr(), segs.len() as c_int, sift_store_new_gen(index.as_ptr()));
            sift_segs_write(list, count, budget.bytes, writer.as_ptr(), generation, score, &mut merged)
        })?;
        Ok(Some(merged))
    })
}

unsafe fn budget_for(participants: c_int) -> usize {
    sift_mem_par_budget(SIFT_BUDGET_MAINT_MEM, participants, 1)
}

/// What the memory limits allow of a merge.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Admission {
    pub inputs: usize,
    workers: c_int,
    /// The segments cannot all be open at once.
    in_runs: bool,
}

pub(super) fn admit(inputs: &[SiftSegEntry]) -> Result<Admission, SiftError> {
    let limits = host::worker_limits();
    let most = if limits.restricted { 0 } else { limits.workers.min(MAX_RANGES as i64 - 1) as c_int };
    let mut admission = Admission { inputs: 0, workers: most, in_runs: false };
    // SAFETY: the function reads the entries of `inputs`.
    let admitted = pg_try(|| unsafe {
        let (workers, in_runs) = (&mut admission.workers, &mut admission.in_runs);
        sift_seg_read_plan_admit(inputs.as_ptr(), inputs.len() as c_int, most, budget_for, workers, in_runs)
    })?;
    admission.inputs = admitted.max(0) as usize;
    Ok(admission)
}

/// The terms that part the postings of `live` into ranges of about `bytes`.
fn term_cuts(live: &Live<'_>, bytes: u64, ranges: usize) -> Result<Vec<CSiftTermCut>, SiftError> {
    let mut segs = live.pointers();
    let mut cuts = vec![CSiftTermCut { len: 0, term: [0; SIFT_MAX_TERM_BYTES] }; MAX_RANGES - 1];
    // SAFETY: the segments are open, and there are at most `MAX_RANGES` ranges.
    let count = pg_try(|| unsafe {
        sift_segs_cuts(segs.as_mut_ptr(), segs.len() as c_int, bytes, ranges as c_int, cuts.as_mut_ptr())
    })?;
    cuts.truncate(count.max(0) as usize);
    Ok(cuts)
}

/// Workers that merge ranges of terms for this backend, which writes the segment.
struct ParallelMerge<'a> {
    leader: *mut HostParallelLeader,
    shared: &'a BuildShare,
    generation: u64,
    cuts: c_int,
    workers: c_int,
}

impl<'a> ParallelMerge<'a> {
    /// `None` when no worker could be started.
    fn launch(
        index: &TextIndex,
        writer: &HostWriteTarget,
        live: &Live<'_>,
        cuts: &[CSiftTermCut],
        workers: c_int,
    ) -> Result<Option<Self>, SiftError> {
        let entries: Vec<SiftSegEntry> = live.segs.iter().map(|seg| *seg.entry()).collect();
        let (index, writer) = (index.as_ptr(), writer.as_ptr());
        // SAFETY: the shared memory is laid out for the entries and cuts that are copied to it.
        guard(|| unsafe {
            pg::GetCurrentTransactionId();
            pg::PushActiveSnapshot(pg::GetTransactionSnapshot());
            let leader = sift_par_enter(false);
            let (size, part) = (host::shared_size() as usize, size_of::<c_int>());
            if !sift_par_setup(leader, c"sift_merge_worker".as_ptr(), workers, size, part, ptr::null_mut()) {
                pg::PopActiveSnapshot();
                return None;
            }
            let shared = host::init_shared(
                leader,
                index,
                writer,
                entries.as_ptr(),
                cuts.as_ptr().cast(),
                entries.len() as i64,
                cuts.len() as i64,
                i64::from(workers),
            );
            if !sift_par_launch(leader, c"sift merge for".as_ptr(), index, workers, ptr::null_mut()) {
                pg::PopActiveSnapshot();
                return None;
            }
            let generation = sift_store_new_gen(index);
            let shared = unwrap_or_raise(BuildShare::joined(shared));
            Some(Self { leader, shared, generation, cuts: cuts.len() as c_int, workers })
        })
        .map_err(Into::into)
    }

    /// Writes the documents, and then the terms that the workers have merged.
    fn write(
        &self,
        index: &TextIndex,
        writer: &HostWriteTarget,
        live: &mut Live<'_>,
        score: &CSiftScoreRef,
        cx: McxtRef<'_>,
    ) -> Result<SiftSegEntry, SiftError> {
        let mut segs = live.pointers();
        let avgdl = (live.length as f64 / live.docs as f64) as f32;
        let (shared, count) = (self.shared, segs.len() as c_int);
        // SAFETY: the segments can be read, and the workers wait for the score before they start.
        let docs = pg_try(|| unsafe {
            let publish = |score: &CSiftScoreRef| {
                unwrap_or_raise(shared.plan(0, count as usize, 0, score));
                unwrap_or_raise(shared.publish_ranges(self.cuts, self.workers, false));
            };
            let fields = sift_seg_index_nfields(segs[0]) > 0;
            if !fields {
                publish(&CSiftScoreRef { avgdl, ..*score });
            }
            let (list, target) = (segs.as_mut_ptr(), writer.as_ptr());
            let docs =
                sift_segs_write_docs(list, count, shared.storage().budget, target, self.generation, score, cx.as_ptr());
            if fields {
                publish(&sift_segw_score_ref(&*docs));
            }
            docs
        })?;
        live.release();
        let mut merged = SiftSegEntry::default();
        // SAFETY: the writer of the documents lives in `cx`, and nothing else uses it.
        pg_try(|| unsafe {
            unwrap_or_raise(ranges_stitch_impl(shared, index, &mut *docs, &mut merged));
            pg_mem_sample();
        })?;
        Ok(merged)
    }

    fn finish(self, failed: bool) -> Result<(), SiftError> {
        // SAFETY: the leader and its shared memory are live until `sift_par_end`.
        guard(|| unsafe {
            if failed {
                sift_par_stop(self.leader);
            }
            unwrap_or_raise(self.shared.close());
            if !failed {
                sift_par_wait(self.leader);
            }
            sift_par_end(self.leader);
            pg::PopActiveSnapshot();
        })?;
        Ok(())
    }
}

enum Parallel {
    Merged(Option<SiftSegEntry>),
    NotStarted,
}

fn merge_parallel(
    index: &TextIndex,
    writer: &HostWriteTarget,
    inputs: &[SiftSegEntry],
    score: &CSiftScoreRef,
    workers: c_int,
) -> Result<Parallel, SiftError> {
    with_current(|outer| {
        in_context(c"sift segment merge", false, |cx| {
            #[cfg(feature = "testing")]
            host::watch_memory(cx)?;
            let mut live = Live::open(index, inputs, cx)?;
            if live.segs.is_empty() {
                return Ok(Parallel::Merged(None));
            }
            let bytes = merge_range_bytes(seg_maint_budget(), host::range_bytes() as c_int);
            let most = MAX_RANGES.min((RANGES_PER_PARTICIPANT * (workers + 1)) as usize);
            let cuts = term_cuts(&live, bytes, most)?;
            if cuts.is_empty() {
                return Ok(Parallel::NotStarted);
            }
            live.release();
            let workers = workers.min(cuts.len() as c_int);
            let launched = outer.switch(|| ParallelMerge::launch(index, writer, &live, &cuts, workers))?;
            let Some(parallel) = launched else {
                return Ok(Parallel::NotStarted);
            };
            let merged = parallel.write(index, writer, &mut live, score, cx);
            live.release();
            parallel.finish(merged.is_err())?;
            Ok(Parallel::Merged(Some(merged?)))
        })
    })
}

/// Merges `inputs` into one segment; `None` when none of their documents is live.
pub(super) fn merge_ranges(
    index: &TextIndex,
    writer: &HostWriteTarget,
    inputs: &[SiftSegEntry],
    score: &CSiftScoreRef,
) -> Result<Option<SiftSegEntry>, SiftError> {
    if inputs.len() > MAX_MERGE_FANIN {
        return Err(SiftError::invariant(format!(
            "sift: a merge of {} segments, at most {MAX_MERGE_FANIN} are merged at once",
            inputs.len()
        )));
    }
    let admission = admit(inputs)?;
    if admission.in_runs || admission.inputs < inputs.len() {
        return merge_runs(index, writer, inputs, score);
    }
    if admission.workers > 0
        && let Parallel::Merged(merged) = merge_parallel(index, writer, inputs, score, admission.workers)?
    {
        return Ok(merged);
    }
    merge_alone(index, writer, inputs, score)
}

fn merge_as_worker(shared: &BuildShare, index: &HostRel, seg: &DsmSegment) -> Result<(), SiftError> {
    #[cfg(not(feature = "testing"))]
    return ranges_worker_impl(shared, None, index, seg);
    #[cfg(feature = "testing")]
    with_current(|outer| {
        in_context(c"sift merge worker", false, |cx| {
            host::watch_memory(cx)?;
            outer.switch(|| ranges_worker_impl(shared, None, index, seg))
        })
    })
}

/// The body of a parallel worker that merges ranges of terms.
///
/// # Safety
/// Called by PostgreSQL with the shared memory of `ParallelMerge`.
pub(crate) unsafe extern "C" fn sift_rs_bm25_merge_worker(seg: *mut DsmSegment, toc: *mut c_void) {
    pg_call(ptr::null_mut(), || {
        let mut worker = [0usize; 16];
        let worker = worker.as_mut_ptr().cast::<c_void>();
        let begun = host::worker_begin(worker, toc, seg.cast())?;
        // SAFETY: PostgreSQL gives the worker its segment, which holds the state that the leader set up.
        unsafe { merge_as_worker(BuildShare::joined(begun.shared)?, &*begun.index, &*seg) }?;
        // SAFETY: the worker has begun above.
        guard(|| unsafe { sift_par_worker_end(worker.cast()) })?;
        Ok(())
    });
}
