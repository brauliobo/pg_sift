//! Sorted runs of fixed-size records in temporary files, for sorted data that outgrows its memory.
//!
//! [`SortRuns::add`] writes one run. A run is merged with the one before it while that one is at most
//! twice as long, so there are few runs and each record is written a logarithmic number of times.

use core::cmp::Reverse;
use core::marker::PhantomData;
use std::collections::BinaryHeap;
use std::collections::binary_heap::PeekMut;
use std::rc::Rc;

use sift_abi::ffi::CSiftTomb;
use sift_host::SiftError;

/// Bytes of one read or write of a run.
pub const RUN_BLOCK: usize = 8192;

/// A record of a run. Its encoding starts with the sort key, as eight native bytes.
pub trait SortRecord: Copy {
    /// Encoded length, a divisor of [`RUN_BLOCK`].
    const BYTES: usize;
    /// Fills `dst`, which has [`BYTES`](Self::BYTES) bytes.
    fn store(&self, dst: &mut [u8]);
    fn load(bytes: &[u8]) -> Self;
}

#[inline]
fn field<const N: usize>(bytes: &[u8], at: usize) -> [u8; N] {
    let mut value = [0; N];
    value.copy_from_slice(&bytes[at..at + N]);
    value
}

#[inline]
fn key_of(record: &[u8]) -> u64 {
    u64::from_ne_bytes(field(record, 0))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RunStage {
    Write,
    Merge,
}

/// The temporary file of one run. Dropping it removes the file.
pub trait RunFile: Sized {
    fn create(stage: RunStage) -> Result<Self, SiftError>;
    /// Appends one block. A long merge can be cancelled here.
    fn append(&mut self, block: &[u8]) -> Result<(), SiftError>;
    /// Called once, after the last block and before the first read.
    fn finish(&mut self) -> Result<(), SiftError>;
    fn read(&self, block: u32, dst: &mut [u8]) -> Result<(), SiftError>;
}

#[derive(Debug)]
struct Run<F> {
    file: F,
    len: u64,
    /// The first key of each block.
    fences: Vec<u64>,
}

#[derive(Debug)]
struct RunWriter<T, F> {
    run: Run<F>,
    block: Vec<u8>,
    record: PhantomData<T>,
}

impl<T: SortRecord, F: RunFile> RunWriter<T, F> {
    fn new(stage: RunStage) -> Result<Self, SiftError> {
        const { assert!(RUN_BLOCK.is_multiple_of(T::BYTES)) };
        let run = Run { file: F::create(stage)?, len: 0, fences: Vec::new() };
        Ok(Self { run, block: Vec::with_capacity(RUN_BLOCK), record: PhantomData })
    }

    /// Appends the record that `encode` writes.
    #[inline]
    fn push(&mut self, encode: impl FnOnce(&mut [u8])) -> Result<(), SiftError> {
        let at = self.block.len();
        self.block.resize(at + T::BYTES, 0);
        encode(&mut self.block[at..]);
        if at == 0 {
            self.run.fences.push(key_of(&self.block));
        }
        self.run.len += 1;
        if self.block.len() == RUN_BLOCK { self.flush() } else { Ok(()) }
    }

    fn flush(&mut self) -> Result<(), SiftError> {
        self.block.resize(RUN_BLOCK, 0);
        self.run.file.append(&self.block)?;
        self.block.clear();
        Ok(())
    }

    fn finish(mut self) -> Result<Rc<Run<F>>, SiftError> {
        if !self.block.is_empty() {
            self.flush()?;
        }
        self.run.file.finish()?;
        Ok(Rc::new(self.run))
    }
}

/// Reads one run in key order through one block of memory, from the first record with a key of `from` or more.
#[derive(Debug)]
pub struct RunCursor<T, F> {
    run: Rc<Run<F>>,
    from: u64,
    next_block: u32,
    /// The records of the current block, encoded.
    block: Vec<u8>,
    at: usize,
    record: PhantomData<T>,
}

impl<T: SortRecord, F: RunFile> RunCursor<T, F> {
    fn new(run: &Rc<Run<F>>, from: u64) -> Self {
        let next_block = run.fences.partition_point(|&fence| fence < from).saturating_sub(1) as u32;
        Self { run: Rc::clone(run), from, next_block, block: Vec::new(), at: 0, record: PhantomData }
    }

    /// Reads blocks until one has a record to return, or the run ends.
    fn fill(&mut self) -> Result<(), SiftError> {
        while self.at == self.block.len() && (self.next_block as usize) < self.run.fences.len() {
            let before = u64::from(self.next_block) * (RUN_BLOCK / T::BYTES) as u64;
            self.block.resize(RUN_BLOCK, 0);
            self.run.file.read(self.next_block, &mut self.block)?;
            self.block.truncate((self.run.len - before).min((RUN_BLOCK / T::BYTES) as u64) as usize * T::BYTES);
            self.next_block += 1;
            self.at = self.first_from() * T::BYTES;
        }
        Ok(())
    }

    fn first_from(&self) -> usize {
        let mut left = 0..self.block.len() / T::BYTES;
        while !left.is_empty() {
            let middle = left.start.midpoint(left.end);
            if key_of(&self.block[middle * T::BYTES..]) < self.from {
                left.start = middle + 1;
            } else {
                left.end = middle;
            }
        }
        left.start
    }

    #[inline]
    fn head(&mut self) -> Result<Option<&[u8]>, SiftError> {
        if self.at == self.block.len() {
            self.fill()?;
        }
        Ok(self.block.get(self.at..self.at + T::BYTES))
    }

    /// Takes the next record if its key is at most `last`.
    #[inline]
    pub fn next_until(&mut self, last: u64) -> Result<Option<T>, SiftError> {
        let record = self.head()?.filter(|record| key_of(record) <= last).map(T::load);
        self.at += if record.is_some() { T::BYTES } else { 0 };
        Ok(record)
    }

    /// Replaces `dst` with the rest of the current block. It is empty at the end of the run.
    pub fn read_block(&mut self, dst: &mut Vec<T>) -> Result<(), SiftError> {
        self.fill()?;
        dst.clear();
        dst.extend(self.block[self.at..].chunks_exact(T::BYTES).map(T::load));
        self.at = self.block.len();
        Ok(())
    }
}

/// Reads several runs as one, in key order. Of equal keys the one from the older run comes first.
#[derive(Debug)]
pub struct MergedRuns<T, F> {
    cursors: Vec<RunCursor<T, F>>,
    heads: BinaryHeap<Reverse<(u64, usize)>>,
}

impl<T: SortRecord, F: RunFile> MergedRuns<T, F> {
    fn new(runs: &[Rc<Run<F>>]) -> Result<Self, SiftError> {
        let mut cursors: Vec<RunCursor<T, F>> = runs.iter().map(|run| RunCursor::new(run, 0)).collect();
        let mut heads = BinaryHeap::with_capacity(cursors.len());
        for (index, cursor) in cursors.iter_mut().enumerate() {
            heads.extend(cursor.head()?.map(|record| Reverse((key_of(record), index))));
        }
        Ok(Self { cursors, heads })
    }

    /// The key of the record that [`pop`](Self::pop) takes.
    #[inline]
    pub fn peek_key(&self) -> Option<u64> {
        self.heads.peek().map(|&Reverse((key, _))| key)
    }

    /// Passes the encoded next record to `visit` and moves on. `None` at the end.
    #[inline]
    fn visit<R>(&mut self, visit: impl FnOnce(&[u8]) -> R) -> Result<Option<R>, SiftError> {
        let Some(mut head) = self.heads.peek_mut() else {
            return Ok(None);
        };
        let cursor = &mut self.cursors[head.0.1];
        let result = cursor.head()?.map(visit);
        cursor.at += T::BYTES;
        match cursor.head()? {
            Some(next) => head.0.0 = key_of(next),
            None => {
                PeekMut::pop(head);
            }
        }
        Ok(result)
    }

    /// Takes the next record.
    pub fn pop(&mut self) -> Result<Option<T>, SiftError> {
        self.visit(T::load)
    }
}

/// The runs, oldest first.
#[derive(Debug)]
pub struct SortRuns<T, F> {
    runs: Vec<Rc<Run<F>>>,
    record: PhantomData<T>,
}

impl<T, F> Default for SortRuns<T, F> {
    fn default() -> Self {
        Self { runs: Vec::new(), record: PhantomData }
    }
}

impl<T: SortRecord, F: RunFile> SortRuns<T, F> {
    pub fn is_empty(&self) -> bool {
        self.runs.is_empty()
    }

    pub fn clear(&mut self) {
        self.runs.clear();
    }

    /// Writes `records`, sorted by key, as the newest run. When a merge fails, no record is lost.
    pub fn add(&mut self, records: &[T]) -> Result<(), SiftError> {
        if records.is_empty() {
            return Ok(());
        }
        let mut run = RunWriter::<T, F>::new(RunStage::Write)?;
        records.iter().try_for_each(|record| run.push(|dst| record.store(dst)))?;
        self.runs.push(run.finish()?);
        while let [.., older, newer] = self.runs.as_slice()
            && older.len <= 2 * newer.len
        {
            let pair = self.runs.len() - 2;
            let mut merged = RunWriter::<T, F>::new(RunStage::Merge)?;
            let mut records = MergedRuns::<T, F>::new(&self.runs[pair..])?;
            while let Some(pushed) = records.visit(|record| merged.push(|dst| dst.copy_from_slice(record)))? {
                pushed?;
            }
            let merged = merged.finish()?;
            self.runs.truncate(pair);
            self.runs.push(merged);
        }
        Ok(())
    }

    /// One cursor for each run, oldest first, from the first record with a key of `lo` or more.
    pub fn cursors(&self, lo: u64) -> Vec<RunCursor<T, F>> {
        self.runs.iter().map(|run| RunCursor::new(run, lo)).collect()
    }

    pub fn merged(&self) -> Result<MergedRuns<T, F>, SiftError> {
        MergedRuns::new(&self.runs)
    }

    /// Appends the records with a key from `lo` to `hi` to `dst`, run by run, oldest first.
    pub fn range(&self, lo: u64, hi: u64, dst: &mut Vec<T>) -> Result<(), SiftError> {
        for run in self.runs.iter().filter(|run| run.fences.first().is_some_and(|&first| first <= hi)) {
            let mut cursor = RunCursor::<T, F>::new(run, lo);
            while let Some(record) = cursor.next_until(hi)? {
                dst.push(record);
            }
        }
        Ok(())
    }
}

impl SortRecord for CSiftTomb {
    const BYTES: usize = 32;

    #[inline]
    fn store(&self, dst: &mut [u8]) {
        dst[..8].copy_from_slice(&self.key.to_ne_bytes());
        dst[8..12].copy_from_slice(&self.xid.to_ne_bytes());
        dst[12..16].copy_from_slice(&self.cid.to_ne_bytes());
        dst[16..24].copy_from_slice(&self.succ.to_ne_bytes());
        dst[24..26].copy_from_slice(&self.kind.to_ne_bytes());
        dst[26..28].copy_from_slice(&self.flags.to_ne_bytes());
        dst[28..32].copy_from_slice(&self.seq.to_ne_bytes());
    }

    #[inline]
    fn load(bytes: &[u8]) -> Self {
        Self {
            key: u64::from_ne_bytes(field(bytes, 0)),
            xid: u32::from_ne_bytes(field(bytes, 8)),
            cid: u32::from_ne_bytes(field(bytes, 12)),
            succ: u64::from_ne_bytes(field(bytes, 16)),
            kind: u16::from_ne_bytes(field(bytes, 24)),
            flags: u16::from_ne_bytes(field(bytes, 26)),
            seq: u32::from_ne_bytes(field(bytes, 28)),
        }
    }
}

/// A chain member of the tombstone log: the version `succ` replaced `pred` on the same page.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(C)]
pub struct HotLink {
    pub succ: u64,
    pub pred: u64,
}

impl SortRecord for HotLink {
    const BYTES: usize = 16;

    #[inline]
    fn store(&self, dst: &mut [u8]) {
        dst[..8].copy_from_slice(&self.succ.to_ne_bytes());
        dst[8..].copy_from_slice(&self.pred.to_ne_bytes());
    }

    #[inline]
    fn load(bytes: &[u8]) -> Self {
        Self { succ: u64::from_ne_bytes(field(bytes, 0)), pred: u64::from_ne_bytes(field(bytes, 8)) }
    }
}
