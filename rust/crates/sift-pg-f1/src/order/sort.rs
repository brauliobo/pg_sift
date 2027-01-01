//! The sort of the rows that a merge does not get in order. Rows that need much more than the memory of the sort go to
//! a file for each range of the first key first, and each range is sorted by itself.

use crate::common::tid_to_key;
use crate::consts::{SIFT_ROWFILE_BLOCK_MAX, SIFT_ROWFILE_BLOCK_MIN};
use crate::core::rowpack::RowCodec;
use crate::core::rows::{BatchMut, Columns, LeafRow, RowBatch, RowBuf, Scoped, is_bytes};
use crate::root::pg_callbacks::log_build;
use crate::root::rowfile::{PackedRowFile, Sink};
use core::ffi::c_int;
use core::iter;
#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;
use sift_abi::pg::BLCKSZ;
use sift_host::SiftError;
use sift_pg_base::pg::{McxtRef, RowSorter};
#[cfg(feature = "testing")]
use sift_pg_col::test::gucs::{SIFT_TEST_CUT_SORT_DISK_KB, SIFT_TEST_CUT_SORT_ROWS};
use std::vec;

const RANGE_SAMPLE_KEYS: usize = 65_536;
const RANGE_SLACK: f64 = 2.0;
const RANGE_MAX: f64 = 512.0;
const TUPLE_OVERHEAD: u64 = 64;
const SORT_ENTRY: u64 = 24;
const VERSION: usize = 8;

/// Whether `rows` rows may need more than one range in `work_kb` of memory.
pub(crate) fn may_need_ranges(rows: u64, work_kb: c_int) -> bool {
    let per = ((TUPLE_OVERHEAD + 1).next_power_of_two() + SORT_ENTRY) as f64;
    (rows as f64) * per * RANGE_SLACK > f64::from(work_kb) * 1024.0
}

fn cut_ranges(sorted: &[i64], ranges: usize) -> Vec<i64> {
    let share = (sorted.len() / ranges).max(1);
    let (mut held, mut bounds, mut last) = (0, Vec::new(), 0);
    for equal in sorted.chunk_by(|a, b| a == b) {
        if held > 0 && held + equal.len() > share {
            bounds.push(last);
            held = 0;
        }
        held += equal.len();
        last = equal[0];
    }
    bounds
}

/// The rows of each range, and the last key of each range but the last. NULL is in the last one.
#[derive(Debug)]
struct Ranges<'c> {
    bounds: Vec<i64>,
    files: Vec<PackedRowFile<'c>>,
}

impl<'c> Ranges<'c> {
    fn file(&mut self, first_key: Option<i64>) -> &mut PackedRowFile<'c> {
        let at = first_key.map_or(self.bounds.len(), |key| self.bounds.partition_point(|&bound| bound < key));
        &mut self.files[at]
    }
}

/// What a part of the rows says about all of them.
#[derive(Debug, Default)]
struct Sample {
    first_keys: Vec<i64>,
    rows: u64,
    bytes: u64,
}

impl Sample {
    /// The bounds of the ranges that `entries` such rows need, none if one sort in `work` bytes can take them.
    fn bounds(mut self, entries: u64, work: f64) -> Vec<i64> {
        let need = (entries as f64) * (self.bytes as f64) / (self.rows.max(1) as f64);
        if need * RANGE_SLACK <= work {
            return Vec::new();
        }
        let most = RANGE_MAX.min(work / ((BLCKSZ as f64) + 2.0 * (SIFT_ROWFILE_BLOCK_MIN as f64))) / 2.0;
        let ranges = (RANGE_SLACK * need / work).ceil().min(most.max(2.0)) as usize;
        if self.first_keys.len() < ranges * 8 {
            return Vec::new();
        }
        self.first_keys.sort_unstable();
        cut_ranges(&self.first_keys, ranges)
    }
}

/// Sorts rows by the key of a cut index and then by their address.
#[derive(Debug)]
pub(crate) struct MergeSorter<'c> {
    cx: McxtRef<'c>,
    codec: RowCodec<'c>,
    key: Vec<usize>,
    work_kb: c_int,
    sorter: RowSorter<'c>,
    ranges: Option<Ranges<'c>>,
    unsorted: vec::IntoIter<PackedRowFile<'c>>,
    sample: Sample,
    row: RowBuf,
    packed: Vec<u8>,
    rows: u64,
}

fn sort_key(key: &[usize], row: &LeafRow<'_>) -> impl Iterator<Item = Option<i64>> {
    key.iter().map(|&leaf| row.number(leaf)).chain(iter::once(Some(tid_to_key(&row.tid()) as i64)))
}

fn sort_row(
    sorter: &mut RowSorter<'_>,
    codec: &RowCodec<'_>,
    key: &[usize],
    row: &LeafRow<'_>,
    version: [u32; 2],
) -> Result<(), SiftError> {
    sorter.put(sort_key(key, row), |out| {
        out.extend(version.iter().flat_map(|part| part.to_ne_bytes()));
        codec.pack(row, out)
    })
}

impl<'c> MergeSorter<'c> {
    /// A sort by the leaves `key`, which hold numbers, in about `work_kb` of memory.
    pub(crate) fn new(cx: McxtRef<'c>, columns: Columns<'c>, key: &[i32], work_kb: c_int) -> Result<Self, SiftError> {
        let leaves = columns.leaves();
        let numbers = |&leaf: &i32| {
            usize::try_from(leaf).ok().filter(|&leaf| leaves.get(leaf).is_some_and(|leaf| !is_bytes(leaf)))
        };
        let key = key.iter().map(numbers).collect::<Option<Vec<_>>>();
        let key = key.ok_or_else(|| SiftError::invariant("a sort key is no number"))?;
        let mut sorter = RowSorter::new(cx, key.len() + 1, work_kb)?;
        sorter.start()?;
        Ok(Self {
            cx,
            codec: RowCodec::new(columns),
            key,
            work_kb,
            sorter,
            ranges: None,
            unsorted: Vec::new().into_iter(),
            sample: Sample::default(),
            row: RowBuf::default(),
            packed: Vec::new(),
            rows: 0,
        })
    }

    /// Adds a row of `batch`, as a scope segment holds it when `scoped`.
    pub(crate) fn put(&mut self, batch: &RowBatch, row: u32, scoped: Option<&Scoped<'_>>) -> Result<(), SiftError> {
        let (row, version) = (batch.read_scoped(row, scoped, &mut self.row), batch.version(row));
        self.rows += 1;
        match &mut self.ranges {
            Some(ranges) => {
                let first = self.key.first().and_then(|&leaf| row.number(leaf));
                ranges.file(first).put(&row, version, &mut self.packed)
            }
            None => sort_row(&mut self.sorter, &self.codec, &self.key, &row, version),
        }
    }

    /// Looks at a row of a sample, to choose the ranges. Call [`sample_end`](Self::sample_end) before the first [`put`](Self::put).
    pub(crate) fn sample(&mut self, batch: &RowBatch, row: u32, scoped: Option<&Scoped<'_>>) -> Result<(), SiftError> {
        let row = batch.read_scoped(row, scoped, &mut self.row);
        self.packed.clear();
        self.codec.pack(&row, &mut self.packed)?;
        let stored = (size_of::<u32>() + VERSION + self.packed.len()) as u64;
        self.sample.bytes += (stored + TUPLE_OVERHEAD).next_power_of_two() + SORT_ENTRY;
        self.sample.rows += 1;
        if self.sample.first_keys.len() < RANGE_SAMPLE_KEYS {
            self.sample.first_keys.extend(self.key.first().and_then(|&leaf| row.number(leaf)));
        }
        Ok(())
    }

    /// Chooses the ranges for `entries` rows.
    pub(crate) fn sample_end(&mut self, entries: u64) -> Result<(), SiftError> {
        let work = f64::from(self.work_kb) * 1024.0;
        let bounds = core::mem::take(&mut self.sample).bounds(entries, work);
        if bounds.is_empty() {
            return Ok(());
        }
        let count = bounds.len() + 1;
        let block = ((work as usize) / (count * 2)).clamp(SIFT_ROWFILE_BLOCK_MIN, SIFT_ROWFILE_BLOCK_MAX);
        let file = |_| PackedRowFile::new(self.cx, self.codec.columns, Sink::File, block, true);
        let files = (0..count).map(file).collect::<Result<_, _>>()?;
        self.sorter.stop()?;
        self.ranges = Some(Ranges { bounds, files });
        Ok(())
    }

    /// Ends the rows. [`next`](Self::next) then gives them back in order.
    pub(crate) fn done(&mut self) -> Result<(), SiftError> {
        let rows = self.rows;
        let Some(mut ranges) = self.ranges.take() else {
            self.sort()?;
            #[cfg(feature = "testing")]
            SIFT_TEST_CUT_SORT_ROWS.fetch_add(rows as i64, Ordering::Relaxed);
            return if rows > 0 { log_build(false, &format!("sift_col merge: {rows} rows sorted")) } else { Ok(()) };
        };
        for file in &mut ranges.files {
            file.seal()?;
            #[cfg(feature = "testing")]
            file.note_spilled();
        }
        #[cfg(feature = "testing")]
        wait_after_spill()?;
        let count = ranges.files.len();
        self.unsorted = ranges.files.into_iter();
        log_build(false, &format!("sift_col merge: {rows} rows in {count} key ranges"))
    }

    fn sort(&mut self) -> Result<(), SiftError> {
        self.sorter.sort()?;
        #[cfg(feature = "testing")]
        if let Some(kb) = self.sorter.spilled_kb()? {
            SIFT_TEST_CUT_SORT_DISK_KB.fetch_add(kb, Ordering::Relaxed);
            wait_after_spill()?;
        }
        Ok(())
    }

    fn sort_range(&mut self, mut file: PackedRowFile<'c>) -> Result<(), SiftError> {
        self.sorter.start()?;
        for _ in 0..file.rows() {
            let Some((row, version)) = file.next(&mut self.row)? else {
                return Err(SiftError::corrupt_data("sift_col sort: the file of a key range ends before its rows"));
            };
            sort_row(&mut self.sorter, &self.codec, &self.key, &row, version)?;
        }
        drop(file);
        self.sort()
    }

    /// Adds the next row to `batch`. False when there is none.
    pub(crate) fn next(&mut self, batch: &mut BatchMut<'_>) -> Result<bool, SiftError> {
        loop {
            if let Some(stored) = self.sorter.next()? {
                let (version, stored) = stored.split_at(VERSION);
                let part =
                    |at: usize| u32::from_ne_bytes([version[at], version[at + 1], version[at + 2], version[at + 3]]);
                let (row, _) = self.codec.unpack(stored, &mut self.row)?;
                batch.add(&row, [part(0), part(4)])?;
                return Ok(true);
            }
            let Some(file) = self.unsorted.next() else { return Ok(false) };
            self.sort_range(file)?;
        }
    }
}

#[cfg(feature = "testing")]
fn wait_after_spill() -> Result<(), SiftError> {
    const COL_SORT_SPILL: c_int = 19;
    // SAFETY: waits on the backend thread until the test lets it go on.
    Ok(sift_pg_base::pg::guard(|| unsafe { sift_pg_base::pg::externs::sift_test_phase_wait(COL_SORT_SPILL) })?)
}
