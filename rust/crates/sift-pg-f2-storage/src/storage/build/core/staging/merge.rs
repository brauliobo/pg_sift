//! Reads the runs of a part back in order, in as many passes as the memory asks for.

use core::sync::atomic::{AtomicU32, Ordering};
use std::rc::Rc;

use sift_abi::HostRel;
use sift_abi::bytes::u32_at;
use sift_alloc::{Budget, BudgetVec};
use sift_f2_l0::rows::{Layout, RowSource, Rows, Value};
use sift_f2_l0::stage::{
    Cursor, Encoder, FANIN_CAP, Merge, Order, Reducer, RowDel, STAGE_CHUNK_BYTES, STAGE_CHUNK_ROWS, SliceSize,
    SliceStore, cursor_bytes, merge_fanin, own_files, reduce, slice_head,
};
use sift_host::SiftError;
use sift_pg_base::c::{CAbiHost, sift_host_limit_get};
use sift_pg_base::pg::RelFields as _;
use sift_pg_base::pg::{PgMcxtGuard, check_interrupts};
use sift_pg_sys::pg;
use sift_pg_table::rows::{rows_budget, rows_of};

use super::counts::{Count, StageCounts};
use super::file::{FilePos, SpillName, StageFile};
use super::pool::{Place, RunWalk, SharedArea, SlicePool, StagedRun};
use super::sink::{Estimate, PartSink};
use super::{BuildStage, ClaimBoard};
use crate::f2::storage::build::core::build::Build;
use crate::f2::storage::common::{corrupt_err, pg_mcxt_reset};
use crate::f2::storage::compact::epoch::EpochCut;
use crate::f2::storage::l0::uniq::build::order_violation;
use crate::f2::storage::part::base::format_abi::sift_r3_pf_temp_file_limit;

const AHEAD_MIN: usize = 4096;
const AHEAD_MAX: usize = 256 * 1024;
/// The least that is counted for a cursor.
const CURSOR_MIN: usize = 24 * 1024;
/// The least fan-in for runs in files.
const SPILLED_FANIN: usize = 16;
/// Most runs that a merge reads beside a part split by epochs.
const EPOCH_FANIN: usize = 8;

/// The bytes of merged runs that a file keeps from one part to the next.
const REDUCED_KEEP: usize = 64 << 20;

/// A file with runs that were merged into longer ones.
#[derive(Debug)]
pub struct Reduced {
    file: StageFile,
    end: FilePos,
}

/// Where a cursor reads.
#[derive(Copy, Clone, Debug)]
pub enum At {
    Memory { node: u64, at: usize, end: usize },
    File { file: Handle, at: FilePos },
}

#[derive(Copy, Clone, Debug)]
pub enum Handle {
    /// The file of a bucket that this backend wrote.
    Own(usize),
    /// A file that was opened for this merge.
    Open(usize),
    Reduced(usize),
}

/// The runs that a merge reads.
struct MergeRuns<'a, 'r> {
    pool: &'a mut SlicePool<'r>,
    reduced: &'a mut [Option<Reduced>; 2],
    /// The files opened for this merge; those with a name serve all runs of that file.
    open: Vec<(Option<SpillName>, StageFile)>,
}

impl MergeRuns<'_, '_> {
    fn open(&mut self, run: &StagedRun, own_files: usize) -> Result<At, SiftError> {
        let (file, at) = match run.place {
            Place::Memory { node, from, to } => return Ok(At::Memory { node, at: from, end: to }),
            Place::Reduced { file, at } => (Handle::Reduced(file), at),
            Place::Spilled { name, at } => (self.open_spilled(name, own_files)?, at),
        };
        Ok(At::File { file, at })
    }

    fn open_spilled(&mut self, name: SpillName, own_files: usize) -> Result<Handle, SiftError> {
        let is_own = self.open.len() < own_files;
        if let Some(at) = self.open.iter().position(|&(of, _)| of == Some(name) && !is_own) {
            return Ok(Handle::Open(at));
        }
        let Some(file) = self.pool.spill_file(name)? else {
            return Ok(Handle::Own(name.bucket));
        };
        self.open.push(((!is_own).then_some(name), file));
        Ok(Handle::Open(self.open.len() - 1))
    }

    fn file(&mut self, file: Handle) -> Result<&mut StageFile, SiftError> {
        match file {
            Handle::Own(bucket) => self.pool.own_file(bucket),
            Handle::Open(at) => Ok(&mut self.open[at].1),
            Handle::Reduced(file) => match &mut self.reduced[file] {
                Some(reduced) => Ok(&mut reduced.file),
                None => Err(corrupt_err("sift: staged reduce input aliases output")),
            },
        }
    }
}

impl SliceStore for MergeRuns<'_, '_> {
    type At = At;

    fn read(&mut self, at: &mut At, to: &mut [u8]) -> Result<usize, SiftError> {
        match at {
            At::Memory { node, at, end } => {
                let read = self.pool.read_node(*node, *at..*end, to)?;
                *at += read;
                Ok(read)
            }
            At::File { file, at } => {
                let counts = self.pool.counts();
                let file = self.file(*file)?;
                if file.pos() != *at {
                    counts.add(Count::Seeks, 1);
                }
                let read = file.read(*at, to)?;
                *at = file.pos();
                Ok(read)
            }
        }
    }

    fn unpacked(&mut self) {
        self.pool.counts().add(Count::Decoded, 1);
    }
}

/// Writes rows as one slice behind those that a file has.
struct SliceWriter<'a> {
    to: &'a mut StageFile,
    cols: &'a [usize],
    rows: Rows,
    dels: BudgetVec<RowDel>,
    encoder: Encoder,
    packed: BudgetVec<u8>,
    most_rows: usize,
    most_bytes: usize,
    counts: StageCounts<'a>,
}

impl SliceWriter<'_> {
    fn put(&mut self, bytes: &[u8]) -> Result<(), SiftError> {
        self.counts.add(Count::Bytes, bytes.len());
        self.to.write(bytes)
    }

    fn push(&mut self, row: &Cursor<At>) -> Result<(), SiftError> {
        if let Some((xmax, cmax)) = row.deleted() {
            self.dels.push(RowDel { row: self.rows.len() as u32, xmax, cmax })?;
        }
        self.rows.push(row.head(), *row.key(), row)?;
        let is_full = self.rows.len() >= self.most_rows || self.rows.used_bytes() >= self.most_bytes;
        if is_full || self.rows.at_limit(0) { self.write() } else { Ok(()) }
    }

    fn write(&mut self) -> Result<(), SiftError> {
        if self.rows.is_empty() {
            return Ok(());
        }
        self.packed.clear();
        let take = (&(0..self.rows.len()), 0);
        self.encoder.chunk(&CAbiHost, (&self.rows, self.cols), take, &self.dels, &mut self.packed)?;
        self.rows.clear();
        self.dels.clear();
        self.counts.add(Count::Bytes, self.packed.len());
        self.to.write(&self.packed)
    }

    fn end(mut self) -> Result<(), SiftError> {
        self.write()?;
        self.packed.clear();
        self.encoder.end(&mut self.packed)?;
        self.counts.add(Count::Encoded, self.encoder.chunks());
        self.counts.add(Count::Slices, 1);
        self.counts.add(Count::Bytes, self.packed.len());
        self.to.write(&self.packed)
    }
}

/// The columns that a merge reads: all of them, or those of the unique key.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Reads {
    Rows,
    Keys,
}

fn fanin_cap() -> usize {
    // SAFETY: the limits are read on the backend thread.
    unsafe { sift_host_limit_get(c"stage_fanin_cap".as_ptr(), FANIN_CAP as i64) as usize }
}

fn safe_files() -> usize {
    // SAFETY: the number is set once, when the server starts.
    unsafe { pg::max_safe_fds as usize }
}

impl BuildStage<'_> {
    fn layout_of(&self, reads: Reads) -> (&Rc<Layout>, Order) {
        match (&self.keys, reads) {
            (Some(keys), Reads::Keys) => (&keys.layout, Order { has_tid: false, is_in_keys: false }),
            _ => (&self.layout, self.order),
        }
    }

    /// Hands the rows of `runs` to `row` in order, each with its epoch, and frees the memory of a run at its end when
    /// this reads all of its columns.
    pub(super) fn merge_runs(
        &mut self,
        runs: &[StagedRun],
        reads: Reads,
        mut row: impl FnMut(&Cursor<At>, i64) -> Result<(), SiftError>,
    ) -> Result<(), SiftError> {
        let budget = self.plan.budget;
        let ahead = (budget / (8 * runs.len().max(1))).clamp(AHEAD_MIN, AHEAD_MAX);
        let own_files = own_files(budget, runs.len(), safe_files());
        let (layout, order) = self.layout_of(reads);
        let layout = Rc::clone(layout);
        let epochs = self.epochs.filter(|_| reads == Reads::Rows);
        let epoch_of = move |row: &Cursor<At>| epochs.map_or(0, |cut: EpochCut| cut.of(row.cell(cut.col()).int()));
        let mut store = MergeRuns { pool: &mut self.pool, reduced: &mut self.reduced, open: Vec::new() };
        let mut inputs = Vec::with_capacity(runs.len());
        for run in runs {
            let at = store.open(run, own_files)?;
            inputs.push((at, if matches!(at, At::Memory { .. }) { 0 } else { ahead }));
        }
        let mut merge = Merge::new((store, CAbiHost, epoch_of), (&layout, order), inputs, &self.scratch)?;
        while let Some((top, epoch)) = merge.top() {
            check_interrupts()?;
            row(top, epoch)?;
            if let (Some(done), Reads::Rows) = (merge.advance()?, reads) {
                merge.store().pool.release(&runs[done])?;
            }
        }
        merge.store().open.drain(..).try_for_each(|(_, file)| file.close())
    }

    fn reduced_file(&mut self, file: usize) -> Result<Reduced, SiftError> {
        if let Some(reduced) = self.reduced[file].take() {
            return Ok(reduced);
        }
        self.pool.counts().add(Count::Files, 1);
        // SAFETY: `BuildStage::new` was promised that the context outlives the stage.
        let made = unsafe { StageFile::create(self.pool.context(), None)? };
        Ok(Reduced { file: made, end: FilePos::default() })
    }

    /// Merges `runs` into one that lies behind those which `file` has.
    fn reduce_into(&mut self, runs: &[StagedRun], reads: Reads, file: usize) -> Result<StagedRun, SiftError> {
        let mut to = self.reduced_file(file)?;
        let (at, counts) = (to.end, self.pool.counts());
        to.file.seek(at)?;
        counts.add(Count::Seeks, 1);
        let scratch = rows_budget()?;
        let cols: Vec<usize> = (0..self.layout_of(reads).0.ncols()).collect();
        let mut writer = SliceWriter {
            to: &mut to.file,
            cols: &cols,
            rows: rows_of(Rc::clone(self.layout_of(reads).0))?,
            dels: BudgetVec::new(&scratch)?,
            encoder: Encoder::new(&scratch)?,
            packed: BudgetVec::new(&scratch)?,
            most_rows: if self.epochs.is_some() { self.epoch_rows } else { STAGE_CHUNK_ROWS },
            most_bytes: (self.plan.budget / 12).clamp(16 * 1024, STAGE_CHUNK_BYTES),
            counts,
        };
        writer.put(&slice_head())?;
        self.merge_runs(runs, reads, |row, _| writer.push(row))?;
        writer.end()?;
        to.end = to.file.pos();
        self.reduced[file] = Some(to);
        let sum = |of: fn(&StagedRun) -> usize| runs.iter().map(of).sum::<usize>().min(u32::MAX as usize);
        let size =
            SliceSize { rows: sum(|run| run.size.rows), dels: sum(|run| run.size.dels), raw: sum(|run| run.size.raw) };
        Ok(StagedRun { place: Place::Reduced { file, at }, size, packed: sum(|run| run.packed) })
    }

    /// Reads the next `count` runs of a part, those of a higher `level` merged by `span` at a time. The merged runs of
    /// one level lie in one file, and those of the next in the other.
    fn read_level(
        &mut self,
        (walk, reads): (&mut RunWalk, Reads),
        (level, span, fanin): (usize, usize, usize),
        count: usize,
    ) -> Result<Vec<StagedRun>, SiftError> {
        if level == 0 {
            return (0..count).map_while(|_| walk.next(&mut self.pool).transpose()).collect();
        }
        let (mut runs, mut left) = (Vec::with_capacity(count.div_ceil(span)), count);
        while left > 0 {
            let some = left.min(span);
            let inputs = self.read_level((&mut *walk, reads), (level - 1, span / fanin, fanin), some)?;
            runs.push(match *inputs {
                [run] if some == 1 => run,
                _ => self.reduce_into(&inputs, reads, (level - 1) & 1)?,
            });
            left -= some;
        }
        Ok(runs)
    }

    /// The runs of `part` for one merge, longer ones made of them when there are too many, and how many rows and bytes
    /// the part has.
    pub(super) fn runs_of(&mut self, part: usize, reads: Reads) -> Result<(Vec<StagedRun>, usize, usize), SiftError> {
        let of_keys = reads == Reads::Keys;
        let (mut count, mut rows, mut packed) = (0, 0, 0);
        let (mut cursors, mut largest, mut is_spilled) = (0, CURSOR_MIN, false);
        let mut walk = RunWalk::new(part, of_keys);
        while let Some(run) = walk.next(&mut self.pool)? {
            let cursor = cursor_bytes(self.layout_of(reads).0, run.size);
            (count, rows, packed) = (count + 1, rows + run.size.rows, packed + run.packed);
            (cursors, largest) = (cursors + cursor, largest.max(cursor));
            is_spilled |= matches!(run.place, Place::Spilled { .. });
        }
        let (budget, cap, may_spill) = (self.plan.budget, fanin_cap(), sift_r3_pf_temp_file_limit() != 0);
        let fanin = if self.epochs.is_some() && (is_spilled || may_spill) {
            (self.plan.cursor_memory() / largest).min(cap.min(EPOCH_FANIN)).max(2)
        } else if is_spilled {
            let mean = (cursors / count.max(1)).max(CURSOR_MIN);
            (budget / mean).max(SPILLED_FANIN).min(cap).max(2)
        } else if may_spill {
            merge_fanin(budget, core::iter::repeat_n(cursors / count.max(1), count), false, cap)
        } else {
            count
        };
        let mut walk = RunWalk::new(part, of_keys);
        if (self.epochs.is_none() || !(is_spilled || may_spill)) && (!is_spilled || count <= FANIN_CAP) {
            let mut runs = self.read_level((&mut walk, reads), (0, 1, fanin), count)?;
            walk.close()?;
            reduce(&mut Reduction { stage: self, reads }, &mut runs, fanin)?;
            return Ok((runs, rows, packed));
        }
        let (mut level, mut span) = (0, 1);
        while count > span * fanin {
            (level, span) = (level + 1, span * fanin);
        }
        self.pool.counts().add(Count::Reductions, level);
        let runs = self.read_level((&mut walk, reads), (level, span, fanin), count)?;
        walk.close()?;
        Ok((runs, rows, packed))
    }

    /// Lets go of the files with merged runs that take more than `keep` bytes, and writes the others anew.
    fn drop_reduced(&mut self, keep: usize) -> Result<(), SiftError> {
        for slot in &mut self.reduced {
            match slot.take() {
                Some(reduced) if reduced.end.is_past(keep) => reduced.file.close()?,
                kept => *slot = kept.map(|kept| Reduced { end: FilePos::default(), ..kept }),
            }
        }
        Ok(())
    }

    fn close_reduced(&mut self) -> Result<(), SiftError> {
        self.reduced.iter_mut().filter_map(Option::take).try_for_each(|reduced| reduced.file.close())
    }
}

struct Reduction<'a, 'r> {
    stage: &'a mut BuildStage<'r>,
    reads: Reads,
}

impl Reducer for Reduction<'_, '_> {
    type Slice = StagedRun;

    fn fanin(&self, runs: &[StagedRun]) -> usize {
        let layout = self.stage.layout_of(self.reads).0;
        merge_fanin(self.stage.plan.budget, runs.iter().map(|run| cursor_bytes(layout, run.size)), true, fanin_cap())
    }
    fn begin_pass(&mut self, _file: usize) {
        self.stage.pool.counts().add(Count::Reductions, 1);
    }
    fn merge(&mut self, runs: &[StagedRun], file: usize) -> Result<StagedRun, SiftError> {
        self.stage.reduce_into(runs, self.reads, file)
    }
    fn is_in(&self, run: &StagedRun, file: usize) -> bool {
        matches!(run.place, Place::Reduced { file: of, .. } if of == file)
    }
}

impl ClaimBoard {
    /// The next part that no worker has taken.
    fn take(&self, area: SharedArea, parts: usize) -> Result<Option<usize>, SiftError> {
        let at = self.next.fetch_add(1, Ordering::SeqCst) as usize;
        if at >= parts {
            return Ok(None);
        }
        // SAFETY: `plan_claims` left the number of each part there before it let the workers go on.
        let part = u32_at(unsafe { area.bytes(self.order.load(Ordering::Acquire), parts * 4)? }, at * 4) as usize;
        if part >= parts {
            return Err(corrupt_err(format!("sift: staged merge claimed partition {part} of {parts}")));
        }
        Ok(Some(part))
    }
}

/// Finds two rows with the same key among rows in the order of their keys.
#[derive(Debug)]
struct KeyCheck {
    ncols: usize,
    nulls_are_equal: bool,
    previous: BudgetVec<u8>,
    key: BudgetVec<u8>,
}

impl KeyCheck {
    fn new(index: &HostRel, ncols: usize, budget: &Budget) -> Result<Self, SiftError> {
        let nulls_are_equal = index.index().is_some_and(|shape| shape.nulls_not_distinct);
        Ok(Self { ncols, nulls_are_equal, previous: BudgetVec::new(budget)?, key: BudgetVec::new(budget)? })
    }

    /// Whether `row` has the key of the row before it, which is then in `key`: the length and the value of each column.
    fn repeats(&mut self, row: &impl RowSource) -> Result<bool, SiftError> {
        core::mem::swap(&mut self.previous, &mut self.key);
        self.key.clear();
        for col in 0..self.ncols {
            let int;
            let value = match row.cell(col).value {
                None => None,
                Some(Value::Text(text)) => Some(text),
                Some(Value::Int(value)) => {
                    int = value.to_ne_bytes();
                    Some(&int[..])
                }
                Some(Value::Float(value)) => {
                    int = value.to_ne_bytes();
                    Some(&int[..])
                }
            };
            self.key.extend_from_slice(&value.map_or(u32::MAX, |value| value.len() as u32).to_ne_bytes())?;
            self.key.extend_from_slice(value.unwrap_or_default())?;
        }
        Ok(*self.previous == *self.key)
    }

    fn is_exempt(&self, row: &Cursor<At>) -> bool {
        row.deleted().is_some() || !self.nulls_are_equal && (0..self.ncols).any(|col| row.cell(col).value.is_none())
    }
}

impl BuildStage<'_> {
    /// Merges the runs of all parts into parts of `build`, those that `board` gives to this worker when there are more.
    pub fn merge(&mut self, build: &mut Build<'_>, board: Option<&ClaimBoard>) -> Result<(), SiftError> {
        if let (Some(board), Some(area)) = (board, self.pool.shared().map(|shared| shared.area)) {
            while let Some(part) = board.take(area, self.pool.parts())? {
                self.merge_part(build, part)?;
                let bucket = self.pool.bucket_of(part);
                if board.left[bucket].fetch_sub(1, Ordering::SeqCst) == 1 {
                    self.pool.drop_bucket(bucket)?;
                }
            }
        } else {
            let mut claims = self.pool.claims()?;
            for part in claims.order {
                self.merge_part(build, part as usize)?;
                let bucket = self.pool.bucket_of(part as usize);
                claims.of_bucket[bucket] -= 1;
                if claims.of_bucket[bucket] == 0 {
                    self.pool.drop_bucket(bucket)?;
                }
            }
        }
        self.close_reduced()
    }

    fn merge_part(&mut self, build: &mut Build<'_>, part: usize) -> Result<(), SiftError> {
        let cx = build.run_cx.mcxt().as_ptr();
        // SAFETY: the context is that of the build, which outlives this call.
        let in_part = unsafe { PgMcxtGuard::switch(cx) };
        let (runs, rows, bytes) = self.runs_of(part, Reads::Rows)?;
        if !runs.is_empty() {
            let share = if self.epochs.is_some() { 4 } else { 1 };
            let estimate = Estimate { rows: (rows / share).max(1), bytes: (bytes / share).max(1) };
            let codecs = self.codecs.take();
            let mut sink = PartSink::new(build, part, codecs.as_deref(), estimate, self.epochs);
            self.merge_runs(&runs, Reads::Rows, |row, epoch| sink.push(row, epoch))?;
            sink.finish()?;
            drop(sink);
            self.codecs = codecs;
            self.pool.counts().add(Count::MergedRows, rows);
        }
        drop(in_part);
        // SAFETY: the sink is finished, and nothing else of the part is kept.
        unsafe { pg_mcxt_reset(cx) };
        self.drop_reduced(REDUCED_KEEP.max(self.plan.budget))?;
        (crate::host::bindings().crt.sift_progress_build_unit)();
        Ok(())
    }

    /// Reports two live rows of a unique index with the same key, in the parts that `next` counts when workers share
    /// them. Returns whether the runs are in order of the key, so that this could tell.
    pub fn check_unique(&mut self, build: &Build<'_>, next: Option<&AtomicU32>) -> Result<bool, SiftError> {
        let Some(ncols) = self.keys.as_ref().map(|keys| keys.cols.len()) else {
            return Ok(false);
        };
        let own = AtomicU32::new(0);
        let next = next.unwrap_or(&own);
        loop {
            let part = next.fetch_add(1, Ordering::Relaxed) as usize;
            if part >= self.pool.parts() {
                break;
            }
            // SAFETY: the context is that of the build, which outlives this call.
            let in_part = unsafe { PgMcxtGuard::switch(build.run_cx.mcxt().as_ptr()) };
            let (runs, ..) = self.runs_of(part, Reads::Keys)?;
            let mut keys = KeyCheck::new(build.index, ncols, &self.scratch)?;
            self.merge_runs(&runs, Reads::Keys, |row, _| {
                if keys.is_exempt(row) || !keys.repeats(row)? {
                    return Ok(());
                }
                // SAFETY: the relations are open.
                Err(order_violation(build.heap, build.index, build.rel, &keys.key))
            })?;
            drop(in_part);
            // SAFETY: nothing of the part is kept.
            unsafe { pg_mcxt_reset(build.run_cx.mcxt().as_ptr()) };
        }
        self.close_reduced()?;
        Ok(true)
    }
}
