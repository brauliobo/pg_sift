//! Streaming output sink of one compaction: the epoch buckets and their flush, spill and row-cap decisions, the
//! joins of small outputs, the granule walk of every input and the dead rows it settles on the way.

use std::collections::{BTreeMap, HashMap};

use sift_host::SiftError;

use crate::compact_exec::{
    SIFT_COMPACT_FLOOR_BYTES, SIFT_COMPACT_FLUSH_SHARE, SIFT_COMPACT_FOLD_FLUSH_SHARE,
    SIFT_EPOCH_JOIN_MAX, sink_flush_due_should_flush_share,
};
use crate::tiered::SIFT_MAX_PART_LEVEL;
use crate::xform_wire::compact_slice_rows;

/// Fill of one host row buffer.
#[derive(Copy, Clone, Debug, Default)]
pub struct RowsStat {
    pub n: i32,
    pub mem_bytes: usize,
}

/// Size of a part the host wrote and has not yet added to the outputs.
#[derive(Copy, Clone, Debug, Default)]
pub struct OutStat {
    pub nrows: u64,
    pub nbytes: u64,
}

/// What stays fixed while one sink runs.
#[derive(Copy, Clone, Debug, Default)]
pub struct SinkParams {
    pub split: bool,
    pub folding: bool,
    pub epoch_none: bool,
    pub bounds_hold: bool,
    pub out_level: u16,
    pub nsort: i32,
    pub row_cap: i32,
    pub granule_rows: i32,
    pub input_bytes: u64,
    pub budget: usize,
}

/// The granules `[g_lo, g_hi)` of one input; `marks_settled`: rows of aborted inserters are kept and marked.
#[derive(Copy, Clone, Debug, Default)]
pub struct InputSpan {
    pub g_lo: u32,
    pub g_hi: u32,
    pub marks_settled: bool,
}

/// Bitmaps of the settled dead rows per `(input, granule)`, owned here for as long as the compaction runs.
#[derive(Debug, Default)]
pub struct SettledRows {
    words: BTreeMap<(usize, u32), Box<[u64]>>,
}

impl SettledRows {
    /// The bitmap of a granule, seeded on first use with the rows already known settled.
    pub(crate) fn granule_mut(
        &mut self,
        input: usize,
        g: u32,
        nrows: u16,
        seed: &[u64],
    ) -> &mut [u64] {
        self.words.entry((input, g)).or_insert_with(|| {
            let mut words = vec![0u64; usize::from(nrows).div_ceil(64).max(1)];
            let n = words.len().min(seed.len());
            words[..n].copy_from_slice(&seed[..n]);
            words.into_boxed_slice()
        })
    }

    /// The granules of `input` whose bitmap is owned here.
    pub fn granules(&self, input: usize) -> impl Iterator<Item = (u32, &[u64])> {
        self.words
            .range((input, 0)..=(input, u32::MAX))
            .map(|(&(_, g), w)| (g, &**w))
    }
}

/// PostgreSQL primitives of the output side.
pub trait SinkHost {
    type Rows: Copy;

    fn new_rows(&mut self) -> Result<Self::Rows, SiftError>;
    fn free_rows(&mut self, rows: Self::Rows) -> Result<(), SiftError>;
    fn rows_stat(&self, rows: Self::Rows) -> RowsStat;
    fn at_cap(&mut self, rows: Self::Rows, incoming_rows: i32) -> Result<bool, SiftError>;
    fn epoch_of_row(&mut self, rows: Self::Rows, row: i32) -> Result<i64, SiftError>;
    /// Appends the rows of `src` from `from` on that share `epoch` while they fit in `dst` (at least one when
    /// `dst` is empty); returns the first row not appended.
    fn copy_run(
        &mut self,
        dst: Self::Rows,
        src: Self::Rows,
        from: i32,
        epoch: i64,
        max_rows: i32,
    ) -> Result<i32, SiftError>;
    fn mem_used(&mut self) -> Result<usize, SiftError>;
    fn merge_under(&mut self, rows: Self::Rows) -> Result<bool, SiftError>;
    /// Writes `rows` as a part and frees them; the part waits for [`SinkHost::push_output`].
    fn write_part(&mut self, rows: Self::Rows, at: FlushAt) -> Result<OutStat, SiftError>;
    fn push_output(&mut self, adopt_dicts: bool) -> Result<(), SiftError>;
    fn output_rows(&self, i: usize) -> u64;
    fn join_outputs(&mut self, slots: &[usize]) -> Result<(), SiftError>;
    /// Removes the outputs without rows from index `from` on.
    fn drop_empty_outputs(&mut self, from: usize) -> Result<(), SiftError>;
}

/// PostgreSQL primitives of the input side.
pub trait GranuleHost: SinkHost {
    fn merge_next(&mut self) -> Result<Option<usize>, SiftError>;
    fn add_source(&mut self, input: usize) -> Result<(), SiftError>;
    /// Vacuum delay and pacing for granule `g`; returns its rows.
    fn begin_granule(&mut self, input: usize, g: u32) -> Result<u16, SiftError>;
    fn settled_seed(&self, input: usize, g: u32, nrows: u16) -> Vec<u64>;
    fn read_granule(&mut self, input: usize, g: u32) -> Result<i32, SiftError>;
    fn probe_row_bytes(&mut self, input: usize) -> Result<usize, SiftError>;
    /// Rows read so far and how many of them were dropped.
    fn row_counts(&self) -> (u64, u64);
    /// Rows `[r0, r1)` of the granule read, folded; returns them and the bytes a row holds.
    fn take_slice(
        &mut self,
        input: usize,
        g: u32,
        r0: i32,
        r1: i32,
    ) -> Result<(Self::Rows, usize), SiftError>;
    fn filter_slice(
        &mut self,
        input: usize,
        g: u32,
        r0: i32,
        rows: Self::Rows,
        settled: Option<&mut [u64]>,
    ) -> Result<(), SiftError>;
    fn end_granule(&mut self, input: usize, g: u32, last: bool) -> Result<(), SiftError>;
    fn finish_input(&mut self, input: usize, done: bool) -> Result<(), SiftError>;
}

/// How one bucket is written.
#[derive(Copy, Clone, Debug, Default)]
pub struct FlushAt {
    pub bucket: usize,
    pub epoch: i64,
    pub level: u16,
    pub single_out: bool,
    pub reordered: bool,
}

#[derive(Debug)]
struct Bucket<R> {
    epoch: i64,
    rows: Option<R>,
    join: Vec<usize>,
    join_bytes: u64,
}

/// Output state of one compaction.
#[derive(Debug)]
pub(crate) struct Sink<R> {
    p: SinkParams,
    buckets: Vec<Bucket<R>>,
    index: HashMap<i64, usize>,
    nout: usize,
    single_out: bool,
    cut_deferred: bool,
    reordered: bool,
    row_bytes: usize,
}

impl<R: Copy> Sink<R> {
    pub fn new<H: SinkHost<Rows = R>>(h: &mut H, p: SinkParams) -> Result<Self, SiftError> {
        let mut sink = Self {
            p,
            buckets: Vec::new(),
            index: HashMap::new(),
            nout: 0,
            single_out: false,
            cut_deferred: false,
            reordered: false,
            row_bytes: 0,
        };
        if !p.split {
            let b = sink.ensure(0);
            sink.rows_of(h, b)?;
        }
        Ok(sink)
    }

    #[must_use]
    pub(crate) const fn outputs(&self) -> usize {
        self.nout
    }

    /// Whether the outputs of the last level are to become one part.
    #[must_use]
    pub(crate) const fn keep_single(&self) -> bool {
        self.p.out_level >= SIFT_MAX_PART_LEVEL as u16
            && (self.p.folding || (!self.p.split && self.p.input_bytes <= self.p.budget as u64))
    }

    const fn flush_share(&self) -> usize {
        if self.p.folding {
            SIFT_COMPACT_FOLD_FLUSH_SHARE
        } else {
            SIFT_COMPACT_FLUSH_SHARE
        }
    }

    const fn flush_bytes(&self) -> usize {
        self.p.budget / self.flush_share()
    }

    fn ensure(&mut self, epoch: i64) -> usize {
        let next = self.buckets.len();
        let b = *self.index.entry(epoch).or_insert(next);
        if b == next {
            self.buckets.push(Bucket {
                epoch,
                rows: None,
                join: Vec::new(),
                join_bytes: 0,
            });
        }
        b
    }

    fn rows_of<H: SinkHost<Rows = R>>(&mut self, h: &mut H, b: usize) -> Result<R, SiftError> {
        if let Some(rows) = self.buckets[b].rows {
            return Ok(rows);
        }
        let rows = h.new_rows()?;
        self.buckets[b].rows = Some(rows);
        Ok(rows)
    }

    fn held<H: SinkHost<Rows = R>>(&self, h: &H) -> usize {
        self.buckets
            .iter()
            .filter_map(|b| b.rows)
            .map(|r| h.rows_stat(r).mem_bytes)
            .sum()
    }

    /// The first of the non-empty buckets that hold the most.
    fn largest<H: SinkHost<Rows = R>>(&self, h: &H) -> Option<(usize, R, i32)> {
        let mut best: Option<(usize, R, RowsStat)> = None;
        for (i, b) in self.buckets.iter().enumerate() {
            let Some(rows) = b.rows else { continue };
            let st = h.rows_stat(rows);
            if st.n > 0 && best.is_none_or(|(_, _, s)| st.mem_bytes > s.mem_bytes) {
                best = Some((i, rows, st));
            }
        }
        best.map(|(i, rows, st)| (i, rows, st.n))
    }

    fn drop_empty<H: SinkHost<Rows = R>>(
        &mut self,
        h: &mut H,
        from: usize,
    ) -> Result<(), SiftError> {
        let mut live = from;
        let map: Vec<usize> = (from..self.nout)
            .map(|i| {
                let at = live;
                live += usize::from(h.output_rows(i) > 0);
                at
            })
            .collect();
        h.drop_empty_outputs(from)?;
        for j in self.buckets.iter_mut().flat_map(|b| b.join.iter_mut()) {
            if *j >= from {
                *j = map[*j - from];
            }
        }
        self.nout = live;
        Ok(())
    }

    fn join_open<H: SinkHost<Rows = R>>(&mut self, h: &mut H, b: usize) -> Result<(), SiftError> {
        let slots = std::mem::take(&mut self.buckets[b].join);
        self.buckets[b].join_bytes = 0;
        if slots.len() <= 1 {
            return Ok(());
        }
        h.join_outputs(&slots)?;
        if h.output_rows(slots[1]) == 0 {
            self.drop_empty(h, slots[1])?;
        }
        Ok(())
    }

    fn output<H: SinkHost<Rows = R>>(
        &mut self,
        h: &mut H,
        b: usize,
        d: OutStat,
    ) -> Result<(), SiftError> {
        let keep_single = self.keep_single();
        let small = d.nbytes < SIFT_COMPACT_FLOOR_BYTES;
        let full = self.buckets[b].join.len() == SIFT_EPOCH_JOIN_MAX
            || self.buckets[b].join_bytes + d.nbytes >= SIFT_COMPACT_FLOOR_BYTES;
        if !keep_single && full {
            self.join_open(h, b)?;
        }
        if !keep_single && small {
            self.buckets[b].join.push(self.nout);
            self.buckets[b].join_bytes += d.nbytes;
        }
        let last_level = self.p.out_level >= u16::from(SIFT_MAX_PART_LEVEL);
        h.push_output(!self.single_out && d.nrows > 0 && last_level && (keep_single || small))?;
        self.nout += 1;
        Ok(())
    }

    fn flush<H: SinkHost<Rows = R>>(
        &mut self,
        h: &mut H,
        b: usize,
        level: u16,
    ) -> Result<(), SiftError> {
        let Some(rows) = self.buckets[b].rows.take() else {
            return Ok(());
        };
        let at = FlushAt {
            bucket: b,
            epoch: self.buckets[b].epoch,
            level,
            single_out: self.single_out,
            reordered: self.reordered,
        };
        let d = h.write_part(rows, at)?;
        self.output(h, b, d)
    }

    /// Flushes the buckets at their row cap, then the largest ones while the sink holds more than its share.
    /// `merge`: a flush that would overlap an input still to be read is deferred.
    fn flush_due<H: SinkHost<Rows = R>>(
        &mut self,
        h: &mut H,
        least_held: usize,
        merge: bool,
        incoming: usize,
        incoming_rows: i32,
    ) -> Result<(), SiftError> {
        self.cut_deferred = false;
        for b in 0..self.buckets.len() {
            if let Some(rows) = self.buckets[b].rows
                && h.rows_stat(rows).n > 0
                && h.at_cap(rows, incoming_rows)?
            {
                self.flush(h, b, self.p.out_level)?;
            }
        }
        loop {
            let used = h.mem_used()?;
            let Some((b, rows, n)) = self.largest(h) else {
                return Ok(());
            };
            if !sink_flush_due_should_flush_share(
                self.held(h),
                used,
                self.p.budget,
                least_held,
                incoming,
                self.p.nsort,
                n,
                self.p.granule_rows,
                self.flush_share(),
            ) {
                return Ok(());
            }
            self.cut_deferred = merge && used < self.p.budget && h.merge_under(rows)?;
            if self.cut_deferred {
                return Ok(());
            }
            self.flush(h, b, self.p.out_level)?;
        }
    }

    fn take<H: SinkHost<Rows = R>>(&mut self, h: &mut H, one: R) -> Result<(), SiftError> {
        let n = h.rows_stat(one).n;
        if !self.p.split && n > 0 && n <= self.p.row_cap {
            let cur = self.rows_of(h, 0)?;
            if h.rows_stat(cur).n == 0 {
                h.free_rows(cur)?;
                self.buckets[0].rows = Some(one);
                return Ok(());
            }
        }
        let mut r = 0;
        while r < n {
            let epoch = if self.p.split {
                h.epoch_of_row(one, r)?
            } else {
                0
            };
            let b = self.ensure(epoch);
            let dst = self.rows_of(h, b)?;
            let next = h.copy_run(dst, one, r, epoch, self.p.row_cap)?;
            if next == r {
                self.flush(h, b, self.p.out_level)?;
            }
            r = next;
        }
        h.free_rows(one)
    }

    /// Reads the granules of `input` for as long as the merge order picks it; true when it is done.
    pub(crate) fn walk_input<H: GranuleHost<Rows = R>>(
        &mut self,
        h: &mut H,
        input: usize,
        span: InputSpan,
        settled: &mut SettledRows,
    ) -> Result<bool, SiftError> {
        if span.g_lo == 0 {
            h.add_source(input)?;
        } else {
            self.reordered = true;
        }
        let mut g = span.g_lo;
        while g < span.g_hi && h.merge_next()? == Some(input) {
            let nrows = h.begin_granule(input, g)?;
            let marks = if span.marks_settled {
                let seed = h.settled_seed(input, g, nrows);
                Some(settled.granule_mut(input, g, nrows, &seed))
            } else {
                None
            };
            let least_held = self.walk_granule(h, input, g, i32::from(nrows), marks)?;
            h.end_granule(input, g, g + 1 == span.g_hi)?;
            g += 1;
            self.flush_due(h, least_held, true, 0, 0)?;
        }
        let done = g == span.g_hi;
        h.finish_input(input, done)?;
        Ok(done)
    }

    fn walk_granule<H: GranuleHost<Rows = R>>(
        &mut self,
        h: &mut H,
        input: usize,
        g: u32,
        nrows: i32,
        mut marks: Option<&mut [u64]>,
    ) -> Result<usize, SiftError> {
        let incoming = nrows.max(0) as usize * self.row_bytes;
        let mut any_cap = false;
        for b in &self.buckets {
            if !any_cap
                && let Some(rows) = b.rows
                && h.rows_stat(rows).n > 0
            {
                any_cap = h.at_cap(rows, nrows)?;
            }
        }
        let held = self.held(h);
        let direct = !self.p.split && held == 0 && nrows <= self.p.row_cap;
        let need = if direct { incoming } else { 2 * incoming };
        let slice_g = incoming > self.flush_bytes()
            || (incoming > 0 && h.mem_used()? + need >= self.p.budget && held < self.flush_bytes());
        if (!slice_g && incoming > 0) || any_cap {
            self.flush_due(h, 1, true, if slice_g { 0 } else { incoming }, nrows)?;
        }
        let vrows = h.read_granule(input, g)?;
        let mut least_held = 0;
        let mut r0 = 0;
        while r0 < vrows {
            if self.row_bytes == 0 {
                self.row_bytes = h.probe_row_bytes(input)?;
            }
            let sliced = slice_g || vrows as usize * self.row_bytes > self.flush_bytes();
            let (rows_in, dropped) = h.row_counts();
            let step = compact_slice_rows(
                vrows,
                vrows - r0,
                sliced,
                self.cut_deferred,
                self.row_bytes,
                self.flush_bytes(),
                self.p.budget,
                h.mem_used()?,
                self.held(h),
                self.p.row_cap,
                rows_in,
                dropped,
            );
            let r1 = r0 + step;
            let (one, row_bytes) = h.take_slice(input, g, r0, r1)?;
            self.row_bytes = row_bytes;
            h.filter_slice(input, g, r0, one, marks.as_deref_mut())?;
            self.take(h, one)?;
            least_held = if sliced { self.flush_bytes() / 2 } else { 0 };
            if r1 < vrows {
                self.flush_due(h, least_held, false, 0, 0)?;
            }
            r0 = r1;
        }
        Ok(least_held)
    }

    /// Per bucket the rows it holds and its epoch.
    pub(crate) fn bucket_fill<H: SinkHost<Rows = R>>(&self, h: &H) -> (Vec<i32>, Vec<i64>) {
        self.buckets
            .iter()
            .map(|b| (b.rows.map_or(0, |r| h.rows_stat(r).n), b.epoch))
            .unzip()
    }

    /// Writes what every bucket still holds, at its level.
    pub(crate) fn drain<H: SinkHost<Rows = R>>(
        &mut self,
        h: &mut H,
        single_out: bool,
        levels: &[u16],
    ) -> Result<(), SiftError> {
        self.single_out = single_out;
        for (b, &level) in levels.iter().enumerate() {
            let Some(rows) = self.buckets[b].rows else {
                continue;
            };
            if h.rows_stat(rows).n > 0 {
                self.flush(h, b, level)?;
            } else {
                h.free_rows(rows)?;
                self.buckets[b].rows = None;
            }
        }
        Ok(())
    }

    /// Joins the small outputs still open, drops the empty ones and, when one part is wanted, joins them all.
    pub(crate) fn settle_outputs<H: SinkHost<Rows = R>>(
        &mut self,
        h: &mut H,
    ) -> Result<(), SiftError> {
        for b in 0..self.buckets.len() {
            self.join_open(h, b)?;
        }
        self.drop_empty(h, 0)?;
        if self.keep_single() && self.nout > 1 {
            h.join_outputs(&(0..self.nout).collect::<Vec<_>>())?;
            self.drop_empty(h, 0)?;
        }
        Ok(())
    }
}
