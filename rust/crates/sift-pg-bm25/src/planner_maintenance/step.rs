use super::budget::Budget;
use super::directory::IndexDirectory;
use super::host;
use super::maint::{SIFT_GOAL_ANY, SIFT_GOAL_VACUUM, SIFT_STEP_DONE, SIFT_STEP_IDLE};
use super::merge_ranges::{admit, merge_ranges};
use super::pg_syms::vacuum_delay_point;
use super::promotion::{heal, now, promote, score_ref};
use super::run_step::run_step;
#[cfg(feature = "testing")]
use super::sql_open::test_index;
#[cfg(feature = "testing")]
use super::sql_row::{Value, result};
use crate::SiftSegEntry;
use crate::bm25::{
    sift_maint_inputs, sift_maint_replace, sift_recycle, sift_wt_charge, sift_wt_expect, sift_wt_finish,
    sift_wt_pace_worker,
};
use crate::consts::{MAX_MERGE_FANIN, SIFT_SEG_DIRTY, SIFT_SEG_POSITIONS, SIFT_SEG_WBUF_SEALED};
use crate::dispatch::io::{pg_blob_max, pg_dict_max};
#[cfg(feature = "testing")]
use crate::dispatch::stats::update_merge_work;
use crate::index_access::row_texts::{RowTexts, writers_busy};
use crate::index_access::sqlstate::PROGRAM_LIMIT_EXCEEDED;
use crate::index_access::{check_interrupts, in_context};
use crate::merge::{MergeQueue, MergeRules, segment_mostly_dead};
use crate::text_index::TextIndex;
#[cfg(feature = "testing")]
use core::cell::Cell;
use core::ffi::c_int;
use core::ptr;
#[cfg(feature = "testing")]
use sift_abi::HostCallInfo;
use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_abi::pg::BLCKSZ;
use sift_abi::{HostRel, HostWriteTarget};
use sift_bm25::wbuf_pack::{SmallestSeg, merge_hard_cap, pick_merge_byte_cap, pick_smallest_tier_segs, vacuum_round};
use sift_host::SiftError;
use sift_pg_base::pg::PgError;
use sift_pg_base::pg::{RelFields, guard};
use std::ffi::CString;
pub(super) const MERGE_MAX_BYTES: u64 = 16u64 << 30;
const MERGE_MAX_BYTES_F21: u64 = 256u64 << 30;
#[cfg(feature = "testing")]
thread_local! {
    /// Buffers and WAL that the choice of merges used, in the order of [`host::io_usage`].
    static SELECTION_IO: Cell<[i64; 7]> = const { Cell::new([0; 7]) };
}
/// Locks a segment for maintenance until the end of the transaction.
pub(crate) fn claim(index: &HostRel, seg_gen: u64, wait: bool) -> Result<bool, SiftError> {
    host::claim_segment(index, seg_gen, wait)
}
pub(crate) fn unclaim(index: &HostRel, seg_gen: u64) -> Result<(), SiftError> {
    host::release_segment(index, seg_gen)
}
pub(crate) fn promote_next(index: &TextIndex, propagate: bool, busy: &mut u64) -> Result<i32, SiftError> {
    if writers_busy(index)? {
        return Ok(SIFT_STEP_IDLE);
    }
    for sealed in IndexDirectory::read(index)?.segs.iter().filter(|s| s.kind == SIFT_SEG_WBUF_SEALED) {
        if !claim(index, sealed.seg_gen, false)? {
            *busy = sealed.seg_gen;
            continue;
        }
        let step = if IndexDirectory::read(index)?.has(sealed.seg_gen, SIFT_SEG_WBUF_SEALED) {
            run_step(index, propagate, |writer| promote(index, writer, sealed))?
        } else {
            SIFT_STEP_IDLE
        };
        unclaim(index, sealed.seg_gen)?;
        if step != SIFT_STEP_IDLE {
            return Ok(step);
        }
    }
    Ok(SIFT_STEP_IDLE)
}
/* ---- Tiered merge selection & execution ---- */
/// The largest segment that a merge may write.
fn merge_cap(index: &TextIndex) -> Result<u64, SiftError> {
    let limits = host::merge_limits(index)?;
    let (wide, most) = (limits.wide, limits.max_bytes);
    let (blob, dict) = (pg_blob_max(wide), pg_dict_max(wide));
    Ok(merge_hard_cap(wide, most, MERGE_MAX_BYTES, MERGE_MAX_BYTES_F21, blob, dict, limits.temp_limit))
}
pub(crate) fn report_exhaustion(index: &TextIndex) -> Result<(), SiftError> {
    let dir = IndexDirectory::read(index)?;
    let cap = merge_cap(index)?;
    let irreducible = dir.irreducible(cap);
    if irreducible == 0 {
        return Ok(());
    }
    Err(PgError::new(PROGRAM_LIMIT_EXCEEDED, format!(
            "sift index \"{}\" directory exhausted: {irreducible} of {} segments are irreducible under the merge size cap ({cap} bytes)",
            index.name(),
            dir.segs.len()
        )).detail("No pair of remaining segments fits within the merge size cap, so directory entries cannot be freed.").hint("Run VACUUM to reclaim dead documents, raise temp_file_limit if set, or REINDEX the index.").into())
}
/// The directory that a merge is chosen from, and the segments that were chosen.
struct Selection {
    dir: IndexDirectory,
    queue: Option<MergeQueue>,
    inputs: Vec<SiftSegEntry>,
    /// The limits left out segments that were due.
    cut: bool,
}
impl Selection {
    fn read(index: &TextIndex) -> Result<Self, SiftError> {
        #[cfg(feature = "testing")]
        update_merge_work(|m| m.loads += 1);
        Ok(Self { dir: IndexDirectory::read(index)?, queue: None, inputs: Vec::new(), cut: false })
    }
    /// Leaves out segment `i` of the inputs, which another backend works on.
    fn exclude(&mut self, i: usize) {
        let taken = self.inputs[i].seg_gen;
        match &mut self.queue {
            Some(queue) => queue.exclude(&self.dir.segs, i),
            None => {
                for entry in self.dir.segs.iter_mut().filter(|entry| entry.seg_gen == taken) {
                    entry.kind = SIFT_SEG_WBUF_SEALED;
                }
            }
        }
    }
    /// Follows a merge of the inputs, so that the next one can be chosen without reading the directory.
    fn replace(&mut self, merged: Option<SiftSegEntry>) {
        if let Some(queue) = &mut self.queue {
            queue.replace(&mut self.dir.segs, self.inputs.len(), merged);
            self.dir.version += 1;
        }
    }
    #[cfg(feature = "testing")]
    fn bytes(&self) -> usize {
        let entries = self.dir.segs.capacity() + self.inputs.capacity();
        size_of::<Self>() + entries * size_of::<SiftSegEntry>() + self.queue.as_ref().map_or(0, MergeQueue::bytes)
    }
}
/// Merges the segments of one index, step by step.
struct Merger<'i> {
    index: &'i TextIndex,
    goal: i32,
    propagate: bool,
    /// Chooses the next merge from the same directory. Otherwise each step reads it again.
    keeps: bool,
    selection: Option<Selection>,
    cut: bool,
    /// A segment that another backend works on.
    busy: u64,
}
impl Merger<'_> {
    fn current(&mut self) -> Result<Selection, SiftError> {
        if let Some(selection) = self.selection.take() {
            if IndexDirectory::current_version(self.index)? == selection.dir.version {
                return Ok(selection);
            }
            self.busy = 0;
        }
        Selection::read(self.index)
    }
    fn pick(&self, selection: &mut Selection, force: bool) -> Result<(), SiftError> {
        let Selection { dir, queue, .. } = selection;
        let options = host::merge_options(self.index, i64::from(self.goal));
        let (fanin, keep) = (options.fanin as c_int, options.vacuum_segments as c_int);
        let cap = merge_cap(self.index)?;
        let counted = self.goal != SIFT_GOAL_ANY && !force;
        let vacuum = counted && self.goal == SIFT_GOAL_VACUUM;
        let mut excess = dir.immutable().count() as i32 - keep;
        if counted {
            excess -= dir.irreducible(cap) as i32;
        }
        let mut inputs = Vec::new();
        if vacuum && excess > 0 {
            let sizes = dir.segs.iter().enumerate().filter(|(_, s)| s.kind == SIFT_SEG_IMMUTABLE);
            let sizes = sizes.map(|(orig_idx, s)| SmallestSeg {
                orig_idx,
                bytes: s.bytes,
                ndocs: s.ndocs,
                dirty: (s.flags & SIFT_SEG_DIRTY) != 0,
            });
            let most = (fanin.max(0) as usize).min(MAX_MERGE_FANIN);
            let chosen = pick_smallest_tier_segs(sizes.collect(), most, fanin, keep.max(0), cap);
            inputs.extend(chosen.into_iter().map(|at| dir.segs[at]));
        }
        if inputs.is_empty() {
            let rules =
                MergeRules { tier_base: options.buffer_limit * 1024, fanin, max_bytes: cap, subtier_ratio: counted };
            let mostly_dead = |entry: &_| segment_mostly_dead(self.index, entry, options.rewrite_pct as c_int);
            inputs = if counted && (vacuum || excess <= 0) {
                MergeQueue::new(&dir.segs, cap).pick_dead(&dir.segs, mostly_dead)?.into_iter().collect()
            } else {
                let queue = queue.get_or_insert_with(|| MergeQueue::new(&dir.segs, cap));
                queue.pick(&dir.segs, &rules, force, mostly_dead)?
            };
        }
        let due = inputs.len();
        let sizes: Vec<u64> = inputs.iter().map(|s| s.bytes).collect();
        let fits = pick_merge_byte_cap(&sizes, MAX_MERGE_FANIN, cap, options.budget);
        let admitted = if fits == 0 { 0 } else { admit(&inputs[..fits])?.inputs };
        let mut count = if !force && !vacuum && due > 1 {
            host::merge_bound(i64::from(fanin), admitted as i64).max(0) as usize
        } else {
            admitted.min(options.input_limit.max(0) as usize)
        };
        if count < due.min(2) && count == options.input_limit.max(0) as usize {
            return Err(PgError::new(
                PROGRAM_LIMIT_EXCEEDED,
                "insufficient capacity for the minimum BM25 merge inputs",
            )
            .hint("Increase maintenance_work_mem or reduce max_parallel_maintenance_workers.")
            .into());
        }
        if vacuum && count > 1 {
            count = vacuum_round(due as i32, count as i32).max(0) as usize;
        }
        selection.cut = count < due;
        inputs.truncate(if count < due.min(2) { 0 } else { count });
        selection.inputs = inputs;
        Ok(())
    }
    #[cfg(feature = "testing")]
    fn count_selection(&self, selection: &Selection, before: [i64; 7]) {
        if !self.keeps {
            return;
        }
        let bytes = selection.bytes() as i64;
        update_merge_work(|m| m.workspace = m.workspace.max(bytes));
        let after = host::io_usage();
        let used = SELECTION_IO.get();
        SELECTION_IO.set(core::array::from_fn(|i| used[i] + after[i] - before[i]));
    }
    fn warn_exhausted(&self, selection: &Selection) -> Result<(), SiftError> {
        let options = host::merge_options(self.index, i64::from(self.goal));
        let total = selection.dir.segs.len();
        if total <= host::merge_entries(options.fanin) {
            return Ok(());
        }
        let cap = merge_cap(self.index)?;
        let irreducible = if self.goal == SIFT_GOAL_VACUUM {
            selection.dir.irreducible(cap)
        } else {
            selection.queue.as_ref().map_or(0, MergeQueue::irreducible)
        };
        if irreducible > 0 {
            host::warn_exhausted(self.index, cap, irreducible as i64, total as i64)?;
        }
        Ok(())
    }
    /// Locks the inputs. When another backend works on one, it is left out and none is locked.
    fn claim_all(&mut self, selection: &mut Selection) -> Result<bool, SiftError> {
        host::visit_merge_phase(true);
        for (i, input) in selection.inputs.iter().enumerate() {
            if claim(self.index, input.seg_gen, false)? {
                continue;
            }
            if self.busy == 0 {
                self.busy = input.seg_gen;
            }
            unclaim_all(self.index, &selection.inputs[..i])?;
            selection.exclude(i);
            return Ok(false);
        }
        Ok(true)
    }
    fn all_there(&self, selection: &Selection) -> Result<bool, SiftError> {
        #[cfg(feature = "testing")]
        update_merge_work(|m| m.rechecks += 1);
        let now = IndexDirectory::read(self.index)?;
        let same = !self.keeps || now.version == selection.dir.version;
        Ok(same && selection.inputs.iter().all(|input| now.has(input.seg_gen, SIFT_SEG_IMMUTABLE)))
    }
    fn step(&mut self, force: bool) -> Result<i32, SiftError> {
        loop {
            #[cfg(feature = "testing")]
            let io = host::io_usage();
            check_interrupts()?;
            let mut selection = self.current()?;
            self.pick(&mut selection, force)?;
            self.cut = selection.cut;
            #[cfg(feature = "testing")]
            self.count_selection(&selection, io);
            if selection.inputs.is_empty() {
                if self.busy == 0 {
                    self.warn_exhausted(&selection)?;
                }
                return Ok(SIFT_STEP_IDLE);
            }
            if !self.claim_all(&mut selection)? {
                self.selection = Some(selection);
                continue;
            }
            let (mut merged, mut step) = (None, SIFT_STEP_IDLE);
            if self.all_there(&selection)? {
                step = run_step(self.index, self.propagate, |writer| {
                    merged = merge_segments(self.index, writer, &selection.inputs)?;
                    Ok(())
                })?;
            }
            if step == SIFT_STEP_DONE {
                #[cfg(feature = "testing")]
                update_merge_work(|m| m.recycles += 1);
                // SAFETY: the index is open.
                guard(|| unsafe { sift_recycle(self.index.as_ptr()) })?;
            }
            unclaim_all(self.index, &selection.inputs)?;
            if step == SIFT_STEP_IDLE {
                self.busy = 0;
                continue;
            }
            if step == SIFT_STEP_DONE && self.keeps {
                selection.replace(merged);
                self.selection = Some(selection);
            }
            return Ok(step);
        }
    }
}
fn unclaim_all(index: &TextIndex, inputs: &[SiftSegEntry]) -> Result<(), SiftError> {
    inputs.iter().try_for_each(|input| unclaim(index, input.seg_gen))
}
/// Writes the live documents of `inputs` as one segment, which takes their place. `None` when there are none.
fn merge_segments(
    index: &TextIndex,
    writer: &HostWriteTarget,
    inputs: &[SiftSegEntry],
) -> Result<Option<SiftSegEntry>, SiftError> {
    in_context(c"sift merge", true, |cx| {
        let budget = Budget::new(c"bm25_merge", cx)?;
        #[cfg(feature = "testing")]
        crate::index_access::test_gate::Gate::Merge.wait()?;
        // SAFETY: the index is open, and the lists of `sources` live in `cx`, which is current.
        let sources = guard(|| unsafe {
            let sources = sift_maint_inputs(index.as_ptr(), inputs.as_ptr().cast(), inputs.len() as c_int);
            sift_wt_expect(writer.as_ptr(), sources.bytes);
            sift_wt_pace_worker(writer.as_ptr());
            for input in inputs {
                vacuum_delay_point(false);
                sift_wt_charge(writer, input.bytes / BLCKSZ as u64);
            }
            sources
        })?;
        let (start, score) = (now(), score_ref(index));
        let texts = if inputs.iter().any(|s| (s.flags & SIFT_SEG_POSITIONS) == 0) {
            RowTexts::open(index, false, false, cx)?
        } else {
            None
        };
        let merged = match texts {
            None => merge_ranges(index, writer, inputs, &score)?,
            Some(texts) => heal(index, writer, inputs, texts, &score, cx)?,
        };
        budget.check()?;
        let what = CString::new(format!("merged {} segments of", inputs.len())).unwrap_or_default();
        // SAFETY: the new segment is complete, and nothing reads the inputs again.
        guard(|| unsafe {
            sift_wt_finish(writer.as_ptr());
            sift_maint_replace(
                index.as_ptr(),
                writer.as_ptr(),
                sources.gens,
                inputs.len() as c_int,
                merged.as_ref().map_or(ptr::null(), |entry| ptr::from_ref(entry).cast()),
                sources.release,
                sources.nrelease,
                what.as_ptr(),
                start,
                merged.map_or(0, |entry| entry.ndocs as i64),
            );
        })?;
        #[cfg(feature = "testing")]
        update_merge_work(|m| {
            m.publications += 1;
            m.max_inputs = m.max_inputs.max(inputs.len() as i64);
        });
        Ok(merged)
    })
}
/// Merges until nothing is due. With `force`, the first merge takes segments of all sizes.
pub(crate) fn merge_locked(index: &TextIndex, mut force: bool) -> Result<i32, SiftError> {
    host::visit_merge_phase(false);
    let (goal, propagate) = (SIFT_GOAL_ANY, true);
    let mut merger = Merger { index, goal, propagate, keeps: true, selection: None, cut: false, busy: 0 };
    let mut merges = 0;
    while merger.step(force)? == SIFT_STEP_DONE {
        if !force || merges == 0 {
            merges += 1;
        }
        force &= merger.cut;
        if merger.busy != 0 {
            (merger.selection, merger.busy) = (None, 0);
        }
    }
    Ok(merges)
}
/// Does the next merge that is due for `goal`.
pub(crate) fn merge_next(
    index: &TextIndex,
    force: bool,
    goal: i32,
    propagate: bool,
    busy: &mut u64,
) -> Result<i32, SiftError> {
    let mut merger = Merger { index, goal, propagate, keeps: false, selection: None, cut: false, busy: 0 };
    let mut first = SIFT_STEP_IDLE;
    loop {
        let step = merger.step(force)?;
        if first == SIFT_STEP_IDLE {
            first = step;
        }
        if step == SIFT_STEP_IDLE && merger.busy != 0 {
            *busy = merger.busy;
        }
        if !(force && merger.cut && step == SIFT_STEP_DONE) {
            return Ok(first);
        }
        merger.busy = 0;
    }
}
/// What merges did since the last reset.
#[cfg(feature = "testing")]
pub(super) fn merge_work(call: &HostCallInfo) -> Result<Option<u64>, SiftError> {
    let reset = host::bool_arg(call);
    let work = crate::dispatch::stats::snapshot_merge_work(reset);
    let io = if reset { SELECTION_IO.take() } else { SELECTION_IO.get() };
    let counts = [
        work.loads,
        work.visits,
        work.orderings,
        work.comparisons,
        work.additions,
        work.removals,
        work.rechecks,
        work.publications,
        work.recycles,
        work.max_inputs,
        work.workspace,
    ];
    let row: [_; 18] = core::array::from_fn(|i| Value::Int8(counts.get(i).copied().unwrap_or_else(|| io[i - 11])));
    result(call, row)
}
#[cfg(feature = "testing")]
pub(super) fn merge_claim(call: &HostCallInfo) -> Result<Option<u64>, SiftError> {
    let (index, seg_gen) = (test_index(call, true)?, super::host::arg(call, 1));
    let claimed = claim(&index, seg_gen, false)?;
    Ok(Some(u64::from(claimed)))
}
