//! Memory-budgeted hash-partitioned group spill (`GroupSpill`) over `H: Host` and `BufFile`s.
//!
//! Mirrors `src/agg/planning.h` and `src/agg/ht/spill.c`:
//! - Uses per-partition temporary `BufFile`s when `nparts <= 32` for sequential 1x reads,
//!   or a single shared `BufFile` with backward-linked chunk chains when `nparts` is `64..=256`.
//! - Depth 0 routes by top 8 hash bits (`hash >> 56`), aligning directly with `TwoLevelHt` buckets.
//! - Multi-pass replay merges each partition inside a strict `work_mem` budget, recursively
//!   re-partitioning oversized partitions up to `SPILL_MAX_DEPTH`, with a sorted-run skew fallback
//!   for extreme hash collisions.

use sift_host::SiftError;

pub use crate::rec::{MemSpillStore, RecShape, SpillFile, SpillStore};

/// Maximum number of partitions per spill level (matches `TwoLevelHt` 256 buckets).
pub(crate) const SPILL_PARTS: usize = 256;
/// Maximum per-partition staging buffer size in single-file chunk-chain mode.
pub(crate) const SPILL_STAGE_BYTES: usize = 32 * 1024;

const SPILL_STAGE_MIN: usize = 16 * 1024;
const SPILL_FILE_OVERHEAD: usize = 8 * 1024 + 512;
const CHUNK_HDR_LEN: usize = 16; // prev_off: i64 (8) + data_len: u32 (4) + pad: u32 (4)

/// Diagnostics collected by `GroupSpill` for `EXPLAIN` and testing.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SpillStats {
    pub bytes_written: u64,
    pub records_written: u64,
    pub puts: u32,
    pub replay_passes: u32,
    pub max_depth: u32,
    pub sort_fallbacks: u32,
}

#[allow(dead_code)]
#[derive(Debug)]
struct SpillSet<F: SpillFile> {
    depth: u32,
    nparts: usize,
    stage_cap: usize,
    parent_records: u64,
    per_part: bool,
    shared_file: Option<F>,
    part_files: Vec<Option<F>>,
    records: Vec<u64>,
    tail_off: Vec<i64>,
    stages: Vec<Vec<u8>>,
    sealed: bool,
}

impl<F: SpillFile> SpillSet<F> {
    fn new(depth: u32, nparts: usize, stage_cap: usize, parent_records: u64) -> Self {
        let per_part = nparts <= 32;
        let part_files = if per_part {
            (0..nparts).map(|_| None).collect()
        } else {
            Vec::new()
        };
        let stages = if per_part {
            Vec::new()
        } else {
            (0..nparts).map(|_| Vec::new()).collect()
        };
        Self {
            depth,
            nparts,
            stage_cap,
            parent_records,
            per_part,
            shared_file: None,
            part_files,
            records: vec![0; nparts],
            tail_off: vec![-1; nparts],
            stages,
            sealed: false,
        }
    }

    fn write_chunk<S: SpillStore<File = F>>(
        &mut self,
        store: &mut S,
        part: usize,
        data: &[u8],
        open_files: &mut usize,
        bytes_written: &mut u64,
    ) -> Result<(), SiftError> {
        if data.is_empty() {
            return Ok(());
        }
        if self.shared_file.is_none() {
            self.shared_file = Some(store.create_temp()?);
            *open_files += 1;
        }
        let Some(file) = self.shared_file.as_mut() else {
            return Err(SiftError::Invariant {
                msg: "shared spill file missing after creation".to_owned(),
            });
        };
        let pos = file.tell();
        let prev = self.tail_off[part];
        let len_u32 = u32::try_from(data.len()).map_err(|_| {
            SiftError::limit("spill chunk exceeds u32 length", "Reduce record size.")
        })?;
        let mut hdr = [0u8; CHUNK_HDR_LEN];
        hdr[..8].copy_from_slice(&prev.to_le_bytes());
        hdr[8..12].copy_from_slice(&len_u32.to_le_bytes());
        file.write_all(&hdr)?;
        file.write_all(data)?;
        self.tail_off[part] = i64::try_from(pos).map_err(|_| SiftError::Range {
            msg: "spill file offset exceeds i64".to_owned(),
        })?;
        *bytes_written = bytes_written.saturating_add((CHUNK_HDR_LEN + data.len()) as u64);
        Ok(())
    }

    fn flush_stage<S: SpillStore<File = F>>(
        &mut self,
        store: &mut S,
        part: usize,
        open_files: &mut usize,
        bytes_written: &mut u64,
    ) -> Result<(), SiftError> {
        if self.per_part || self.stages[part].is_empty() {
            return Ok(());
        }
        let buf = core::mem::take(&mut self.stages[part]);
        self.write_chunk(store, part, &buf, open_files, bytes_written)
    }
}

#[inline]
fn prev_power_of_two(v: usize) -> usize {
    if v <= 1 {
        1
    } else {
        1usize << (usize::BITS - 1 - v.leading_zeros())
    }
}

/// Computes the partition count for a spill level given a buffer budget.
pub(crate) fn spill_partitions_for_budget(budget: usize) -> usize {
    let stage_total = budget / 2;
    let staged = stage_total / SPILL_STAGE_MIN;
    let files = (budget / SPILL_FILE_OVERHEAD).clamp(1, 32);
    let choices = if staged < 64 { files } else { staged };
    prev_power_of_two(choices.clamp(1, SPILL_PARTS))
}

/// Computes the per-partition staging buffer capacity for single-file chunk mode.
pub(crate) fn spill_stage_cap(budget: usize, nparts: usize) -> usize {
    let denom = nparts.max(1);
    (budget / 2 / denom).clamp(1024, SPILL_STAGE_BYTES)
}

/// Memory-budgeted hash-partitioned group spill over temporary `BufFile`s.
#[allow(dead_code)]
#[derive(Debug)]
pub struct GroupSpill<S: SpillStore = MemSpillStore> {
    shape: RecShape,
    store: S,
    top: SpillSet<S::File>,
    rec_buf: Vec<u8>,
    open_files: usize,
    stats: SpillStats,
}

impl GroupSpill<MemSpillStore> {}

impl<S: SpillStore> GroupSpill<S> {
    /// Creates an empty partitioned spill using `store` and `buffer_budget`.
    pub fn new(store: S, shape: RecShape, buffer_budget: usize) -> Self {
        let nparts = spill_partitions_for_budget(buffer_budget);
        let stage_cap = spill_stage_cap(buffer_budget, nparts);
        Self {
            shape,
            store,
            top: SpillSet::new(0, nparts, stage_cap, 0),
            rec_buf: Vec::with_capacity(256),
            open_files: 0,
            stats: SpillStats::default(),
        }
    }

    #[inline]
    pub const fn shape(&self) -> RecShape {
        self.shape
    }

    #[inline]
    pub const fn stats(&self) -> SpillStats {
        self.stats
    }

    #[inline]
    pub fn store(&self) -> &S {
        &self.store
    }

    /// Flushes all in-memory staging buffers to the backing spill file(s).
    pub fn flush(&mut self) -> Result<(), SiftError> {
        for p in 0..self.top.nparts {
            self.top.flush_stage(
                &mut self.store,
                p,
                &mut self.open_files,
                &mut self.stats.bytes_written,
            )?;
        }
        Ok(())
    }
}
