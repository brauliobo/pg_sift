//! Memory-budgeted hash-partitioned group spill (`GroupSpill`) over `H: Host` and `BufFile`s.
//!
//! Mirrors `src/agg/ht/spill.h` and `src/agg/ht/spill.c`:
//! - Uses per-partition temporary `BufFile`s when `nparts <= 32` for sequential 1x reads,
//!   or a single shared `BufFile` with backward-linked chunk chains when `nparts` is `64..=256`.
//! - Depth 0 routes by top 8 hash bits (`hash >> 56`), aligning directly with `TwoLevelHt` buckets.
//! - Multi-pass replay merges each partition inside a strict `work_mem` budget, recursively
//!   re-partitioning oversized partitions up to `SPILL_MAX_DEPTH`, with a sorted-run skew fallback
//!   for extreme hash collisions.

use sift_abi::bytes::i64_at;
use sift_abi::bytes::u32_at;
use sift_alloc::BudgetClass;
use sift_host::{Host, SiftError, check_interrupts};

use crate::hash::{hash_radix, remix_level};
use crate::rec::{
    REC_FIXED_LEN, compare_records, encode_slot_record, merge_record_into_ht, record_hash,
    record_len,
};
use crate::salted::{AggSlot64, HT_MIN_SLOTS, SaltedHt};

pub use crate::rec::{MemBufFile, MemSpillStore, RecShape, SpillFile, SpillStore};

/// Maximum number of partitions per spill level (matches `TwoLevelHt` 256 buckets).
pub const SPILL_PARTS: usize = 256;
/// Maximum recursive re-partitioning depth before switching to sorted-run merge.
pub const SPILL_MAX_DEPTH: u32 = 8;
/// Maximum per-partition staging buffer size in single-file chunk-chain mode.
pub const SPILL_STAGE_BYTES: usize = 32 * 1024;

const SPILL_STAGE_MIN: usize = 16 * 1024;
const SPILL_FILE_OVERHEAD: usize = 8 * 1024 + 512;
const CHUNK_HDR_LEN: usize = 16; // prev_off: i64 (8) + data_len: u32 (4) + pad: u32 (4)
const LEVEL_SHIFTS: [u32; 4] = [56, 40, 32, 24];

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

    #[inline]
    fn part_of(&self, hash: u64) -> usize {
        let bits = if (self.depth as usize) < LEVEL_SHIFTS.len() {
            hash >> LEVEL_SHIFTS[self.depth as usize]
        } else {
            remix_level(hash, self.depth)
        };
        (bits as usize) & (self.nparts - 1)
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

    fn put_part<S: SpillStore<File = F>>(
        &mut self,
        store: &mut S,
        part: usize,
        rec: &[u8],
        open_files: &mut usize,
        bytes_written: &mut u64,
    ) -> Result<(), SiftError> {
        debug_assert!(!self.sealed && part < self.nparts);
        self.records[part] = self.records[part].saturating_add(1);
        if self.per_part {
            if self.part_files[part].is_none() {
                self.part_files[part] = Some(store.create_temp()?);
                *open_files += 1;
            }
            if let Some(pf) = self.part_files[part].as_mut() {
                pf.write_all(rec)?;
                *bytes_written = bytes_written.saturating_add(rec.len() as u64);
            }
            return Ok(());
        }
        if rec.len() > self.stage_cap {
            self.flush_stage(store, part, open_files, bytes_written)?;
            return self.write_chunk(store, part, rec, open_files, bytes_written);
        }
        if self.stages[part].len() + rec.len() > self.stage_cap {
            self.flush_stage(store, part, open_files, bytes_written)?;
        }
        self.stages[part].extend_from_slice(rec);
        Ok(())
    }

    fn seal<S: SpillStore<File = F>>(
        &mut self,
        store: &mut S,
        open_files: &mut usize,
        bytes_written: &mut u64,
    ) -> Result<(), SiftError> {
        if self.sealed {
            return Ok(());
        }
        for p in 0..self.nparts {
            self.flush_stage(store, p, open_files, bytes_written)?;
            if !self.per_part {
                self.stages[p] = Vec::new();
            }
        }
        self.sealed = true;
        Ok(())
    }

    fn close_part_file(&mut self, part: usize, open_files: &mut usize) {
        if self.per_part && self.part_files[part].take().is_some() {
            *open_files = open_files.saturating_sub(1);
        }
    }

    fn close_all(&mut self, open_files: &mut usize) {
        if self.per_part {
            for f in &mut self.part_files {
                if f.take().is_some() {
                    *open_files = open_files.saturating_sub(1);
                }
            }
        }
        if self.shared_file.take().is_some() {
            *open_files = open_files.saturating_sub(1);
        }
        for s in &mut self.stages {
            *s = Vec::new();
        }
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
pub fn spill_partitions_for_budget(budget: usize) -> usize {
    let stage_total = budget / 2;
    let staged = stage_total / SPILL_STAGE_MIN;
    let files = (budget / SPILL_FILE_OVERHEAD).clamp(1, 32);
    let choices = if staged < 64 { files } else { staged };
    prev_power_of_two(choices.clamp(1, SPILL_PARTS))
}

/// Computes the per-partition staging buffer capacity for single-file chunk mode.
pub fn spill_stage_cap(budget: usize, nparts: usize) -> usize {
    let denom = nparts.max(1);
    (budget / 2 / denom).clamp(1024, SPILL_STAGE_BYTES)
}

/// Estimates resident buffer bytes used by a `GroupSpill` for `budget`.
pub fn spill_buffer_bytes(budget: usize) -> usize {
    let nparts = spill_partitions_for_budget(budget);
    if nparts <= 32 {
        nparts.saturating_mul(SPILL_FILE_OVERHEAD)
    } else {
        nparts
            .saturating_mul(spill_stage_cap(budget, nparts))
            .saturating_add(SPILL_FILE_OVERHEAD)
    }
}

/// Memory-budgeted hash-partitioned group spill over temporary `BufFile`s.
#[derive(Debug)]
pub struct GroupSpill<S: SpillStore = MemSpillStore> {
    shape: RecShape,
    store: S,
    top: SpillSet<S::File>,
    rec_buf: Vec<u8>,
    open_files: usize,
    stats: SpillStats,
}

impl GroupSpill<MemSpillStore> {
    /// Creates an in-memory `GroupSpill` sized from `host`'s `WorkMem` budget.
    pub fn with_mem_store<H: Host>(host: &H, shape: RecShape) -> Self {
        let budget = host.mem_budget_bytes(BudgetClass::WorkMem, 1, 1);
        Self::new(MemSpillStore::new(), shape, budget)
    }

    /// Creates an in-memory `GroupSpill` with an explicit byte budget.
    pub fn with_mem_budget(shape: RecShape, buffer_budget: usize) -> Self {
        Self::new(MemSpillStore::new(), shape, buffer_budget)
    }
}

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
    pub const fn nparts(&self) -> usize {
        self.top.nparts
    }

    #[inline]
    pub const fn open_files(&self) -> usize {
        self.open_files
    }

    #[inline]
    pub const fn stats(&self) -> SpillStats {
        self.stats
    }

    #[inline]
    pub fn store(&self) -> &S {
        &self.store
    }

    /// Flushes every group in `ht` into the partitioned spill without modifying `ht`.
    pub fn put_ht<H: Host>(&mut self, host: &H, ht: &SaltedHt) -> Result<(), SiftError> {
        self.write_ht_slots(host, ht, |top, hash| top.part_of(hash))?;
        self.stats.puts = self.stats.puts.saturating_add(1);
        Ok(())
    }

    fn write_ht_slots<H: Host>(
        &mut self,
        host: &H,
        ht: &SaltedHt,
        mut part_for: impl FnMut(&SpillSet<S::File>, u64) -> usize,
    ) -> Result<(), SiftError> {
        let mut seen = 0u32;
        for (slot_idx, slot) in ht.iter() {
            seen += 1;
            if (seen & 63) == 0 {
                check_interrupts(host)?;
            }
            encode_slot_record(ht, slot_idx, self.shape, &mut self.rec_buf);
            let part = part_for(&self.top, slot.hash64);
            self.top.put_part(
                &mut self.store,
                part,
                &self.rec_buf,
                &mut self.open_files,
                &mut self.stats.bytes_written,
            )?;
            self.stats.records_written = self.stats.records_written.saturating_add(1);
        }
        Ok(())
    }

    /// Flushes a single pre-partitioned `TwoLevelHt` bucket (`0..256`) into its mapped partition.
    pub fn put_bucket_ht<H: Host>(
        &mut self,
        host: &H,
        bucket: usize,
        ht: &SaltedHt,
    ) -> Result<(), SiftError> {
        let part = bucket & (self.top.nparts - 1);
        self.write_ht_slots(host, ht, |_, hash| {
            debug_assert_eq!(hash_radix(hash, 8), bucket);
            part
        })?;
        self.top.flush_stage(
            &mut self.store,
            part,
            &mut self.open_files,
            &mut self.stats.bytes_written,
        )?;
        if !self.top.per_part {
            self.top.stages[part] = Vec::new();
        }
        self.stats.puts = self.stats.puts.saturating_add(1);
        Ok(())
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

    /// Seals this spill and returns a multi-pass pull iterator bounded by `replay_budget`.
    pub fn into_iter(mut self, replay_budget: usize) -> Result<GroupSpillIter<S>, SiftError> {
        self.top.seal(
            &mut self.store,
            &mut self.open_files,
            &mut self.stats.bytes_written,
        )?;
        let stack = vec![ReplayFrame {
            set: self.top,
            next_part: 0,
        }];
        Ok(GroupSpillIter {
            shape: self.shape,
            store: self.store,
            budget: replay_budget,
            open_files: self.open_files,
            stats: self.stats,
            stack,
            sort_run: None,
        })
    }
}

#[derive(Debug)]
struct ReplayFrame<F: SpillFile> {
    set: SpillSet<F>,
    next_part: usize,
}

#[derive(Debug)]
struct SortRun {
    records: Vec<Vec<u8>>,
    cursor: usize,
}

struct PartitionRecords {
    depth: u32,
    rec_count: u64,
    parent_records: u64,
    records: Vec<Vec<u8>>,
}

/// Pull iterator replaying and merging spilled partitions within a strict `work_mem` budget.
#[derive(Debug)]
pub struct GroupSpillIter<S: SpillStore> {
    shape: RecShape,
    store: S,
    budget: usize,
    open_files: usize,
    stats: SpillStats,
    stack: Vec<ReplayFrame<S::File>>,
    sort_run: Option<SortRun>,
}

impl<S: SpillStore> GroupSpillIter<S> {
    #[inline]
    pub const fn stats(&self) -> SpillStats {
        self.stats
    }

    #[inline]
    fn replay_ht_limit(&self) -> usize {
        let open_bytes = self.open_files.saturating_mul(SPILL_FILE_OVERHEAD);
        let avail = self.budget.saturating_sub(open_bytes);
        let min_ext = HT_MIN_SLOTS.saturating_mul(self.shape.out_of_line_ext_len());
        let min_table = HT_MIN_SLOTS
            .saturating_mul(65)
            .saturating_add(min_ext)
            .saturating_add(512);
        avail.max(min_table)
    }

    fn split_partitions(&self, depth: u32) -> usize {
        let open_bytes = self.open_files.saturating_mul(SPILL_FILE_OVERHEAD);
        let room = self.budget.saturating_sub(open_bytes);
        let fit = room / 2 / SPILL_FILE_OVERHEAD;
        if depth == 0 {
            16
        } else {
            prev_power_of_two(fit.clamp(4, 16))
        }
    }

    /// Returns the next merged partition table, or `Ok(None)` when all spilled groups are emitted.
    pub fn next_table<H: Host, F>(
        &mut self,
        host: &H,
        mut merge_slot: F,
    ) -> Result<Option<SaltedHt>, SiftError>
    where
        F: FnMut(&mut AggSlot64, &mut [u8], &AggSlot64, &[u8]),
    {
        loop {
            check_interrupts(host)?;
            if self.sort_run.is_some() {
                if let Some(ht) = self.next_from_sort_run(host, &mut merge_slot)? {
                    return Ok(Some(ht));
                }
                continue;
            }
            let Some(top) = self.stack.last_mut() else {
                return Ok(None);
            };
            while top.next_part < top.set.nparts && top.set.records[top.next_part] == 0 {
                top.next_part += 1;
            }
            if top.next_part >= top.set.nparts {
                if let Some(mut done) = self.stack.pop() {
                    done.set.close_all(&mut self.open_files);
                }
                continue;
            }
            let part = top.next_part;
            top.next_part += 1;
            self.stats.replay_passes = self.stats.replay_passes.saturating_add(1);
            if let Some(ht) = self.load_partition(host, part, &mut merge_slot)? {
                return Ok(Some(ht));
            }
        }
    }

    fn next_from_sort_run<H: Host, F>(
        &mut self,
        host: &H,
        merge_slot: &mut F,
    ) -> Result<Option<SaltedHt>, SiftError>
    where
        F: FnMut(&mut AggSlot64, &mut [u8], &AggSlot64, &[u8]),
    {
        let limit = self.replay_ht_limit();
        let mut ht = SaltedHt::with_config(self.shape.to_ht_config(HT_MIN_SLOTS, Some(limit)))?;
        let Some(run) = self.sort_run.as_mut() else {
            return Ok(None);
        };
        let mut last_hash = 0u64;
        let mut taken = 0u32;
        while run.cursor < run.records.len() {
            if (taken & 63) == 0 {
                check_interrupts(host)?;
            }
            let rec = &run.records[run.cursor];
            let h = record_hash(rec);
            if taken > 0 && h != last_hash {
                let next_est = ht.memory_bytes().saturating_add(rec.len());
                if next_est > limit || ht.len() >= ht.grow_at() {
                    break;
                }
            }
            match merge_record_into_ht(&mut ht, rec, self.shape, merge_slot) {
                Ok(()) => {
                    last_hash = h;
                    taken += 1;
                    run.cursor += 1;
                }
                Err(SiftError::WorkMem { .. }) if taken > 0 => {
                    break;
                }
                Err(SiftError::WorkMem { .. }) => {
                    ht.set_max_bytes(None);
                    merge_record_into_ht(&mut ht, rec, self.shape, merge_slot)?;
                    let anchor_idx = run.cursor;
                    taken += 1;
                    run.cursor += 1;
                    // Drain all adjacent duplicates of this same group so a group is never split.
                    while run.cursor < run.records.len()
                        && compare_records(
                            &run.records[anchor_idx],
                            &run.records[run.cursor],
                            self.shape,
                        ) == core::cmp::Ordering::Equal
                    {
                        merge_record_into_ht(
                            &mut ht,
                            &run.records[run.cursor],
                            self.shape,
                            merge_slot,
                        )?;
                        taken += 1;
                        run.cursor += 1;
                    }
                    break;
                }
                Err(e) => return Err(e),
            }
        }
        if run.cursor >= run.records.len() {
            self.sort_run = None;
        }
        if taken == 0 { Ok(None) } else { Ok(Some(ht)) }
    }

    fn read_partition_records<H: Host>(
        &mut self,
        host: &H,
        part: usize,
    ) -> Result<PartitionRecords, SiftError> {
        let Some(frame) = self.stack.last_mut() else {
            return Err(SiftError::Invariant {
                msg: "empty replay stack in read_partition_records".to_owned(),
            });
        };
        let depth = frame.set.depth;
        let rec_count = frame.set.records[part];
        let parent_records = frame.set.parent_records;
        let mut records = Vec::new();

        if frame.set.per_part {
            if let Some(pf) = frame.set.part_files[part].as_mut() {
                pf.seek(0)?;
                let mut len_buf = [0u8; 4];
                let mut seen = 0u32;
                while pf.read_maybe_eof(&mut len_buf)? == 4 {
                    seen += 1;
                    if (seen & 63) == 0 {
                        check_interrupts(host)?;
                    }
                    let rlen = u32::from_le_bytes(len_buf) as usize;
                    if rlen < REC_FIXED_LEN {
                        return Err(SiftError::CorruptData {
                            msg: "invalid spill record length".to_owned(),
                            detail: format!("rlen={rlen}"),
                        });
                    }
                    let mut buf = vec![0u8; rlen];
                    buf[..4].copy_from_slice(&len_buf);
                    pf.read_exact(&mut buf[4..])?;
                    records.push(buf);
                }
            }
            frame.set.close_part_file(part, &mut self.open_files);
        } else {
            let mut chain = Vec::new();
            let mut cur_off = frame.set.tail_off[part];
            if let Some(f) = frame.set.shared_file.as_mut() {
                while cur_off >= 0 {
                    check_interrupts(host)?;
                    f.seek(cur_off as u64)?;
                    let mut hdr = [0u8; CHUNK_HDR_LEN];
                    f.read_exact(&mut hdr)?;
                    let prev_off = i64_at(&hdr, 0);
                    let chunk_len = u32_at(&hdr, 8) as usize;
                    chain.push((cur_off as u64 + CHUNK_HDR_LEN as u64, chunk_len));
                    cur_off = prev_off;
                }
                let mut chunk_buf = Vec::new();
                while let Some((data_off, chunk_len)) = chain.pop() {
                    check_interrupts(host)?;
                    f.seek(data_off)?;
                    chunk_buf.resize(chunk_len, 0);
                    f.read_exact(&mut chunk_buf)?;
                    let mut pos = 0usize;
                    while pos < chunk_len {
                        let rlen = record_len(&chunk_buf[pos..]);
                        if rlen < REC_FIXED_LEN || pos + rlen > chunk_len {
                            return Err(SiftError::CorruptData {
                                msg: "corrupt record inside spill chunk".to_owned(),
                                detail: format!("pos={pos} rlen={rlen} chunk_len={chunk_len}"),
                            });
                        }
                        records.push(chunk_buf[pos..pos + rlen].to_vec());
                        pos += rlen;
                    }
                }
            }
        }
        Ok(PartitionRecords {
            depth,
            rec_count,
            parent_records,
            records,
        })
    }

    fn load_partition<H: Host, F>(
        &mut self,
        host: &H,
        part: usize,
        merge_slot: &mut F,
    ) -> Result<Option<SaltedHt>, SiftError>
    where
        F: FnMut(&mut AggSlot64, &mut [u8], &AggSlot64, &[u8]),
    {
        let PartitionRecords {
            depth,
            rec_count,
            parent_records,
            records,
        } = self.read_partition_records(host, part)?;
        let limit = self.replay_ht_limit();
        let mut ht = SaltedHt::with_config(self.shape.to_ht_config(HT_MIN_SLOTS, Some(limit)))?;

        let mut overflow_at: Option<usize> = None;
        for (idx, rec) in records.iter().enumerate() {
            if (idx & 63) == 0 {
                check_interrupts(host)?;
            }
            match merge_record_into_ht(&mut ht, rec, self.shape, merge_slot) {
                Ok(()) => {}
                Err(SiftError::WorkMem { .. }) => {
                    overflow_at = Some(idx);
                    break;
                }
                Err(e) => return Err(e),
            }
        }

        let Some(split_idx) = overflow_at else {
            return Ok(Some(ht));
        };

        let skew =
            depth > 0 && parent_records > 0 && rec_count >= parent_records - parent_records / 4;
        if depth < SPILL_MAX_DEPTH && !skew {
            let nparts = self.split_partitions(depth);
            let next_depth = depth + 1;
            self.stats.max_depth = self.stats.max_depth.max(next_depth);
            let mut sub = SpillSet::new(next_depth, nparts, 0, rec_count);
            let mut enc_buf = Vec::with_capacity(256);

            for (slot_idx, slot) in ht.iter() {
                encode_slot_record(&ht, slot_idx, self.shape, &mut enc_buf);
                let p = sub.part_of(slot.hash64);
                sub.put_part(
                    &mut self.store,
                    p,
                    &enc_buf,
                    &mut self.open_files,
                    &mut self.stats.bytes_written,
                )?;
            }
            drop(ht);

            for rec in &records[split_idx..] {
                let p = sub.part_of(record_hash(rec));
                sub.put_part(
                    &mut self.store,
                    p,
                    rec,
                    &mut self.open_files,
                    &mut self.stats.bytes_written,
                )?;
            }
            sub.seal(
                &mut self.store,
                &mut self.open_files,
                &mut self.stats.bytes_written,
            )?;
            self.stack.push(ReplayFrame {
                set: sub,
                next_part: 0,
            });
            return Ok(None);
        }

        self.stats.sort_fallbacks = self.stats.sort_fallbacks.saturating_add(1);
        let mut all_recs = Vec::with_capacity(ht.len() + (records.len() - split_idx));
        for (slot_idx, _) in ht.iter() {
            let mut enc = Vec::new();
            encode_slot_record(&ht, slot_idx, self.shape, &mut enc);
            all_recs.push(enc);
        }
        drop(ht);
        all_recs.extend_from_slice(&records[split_idx..]);

        let shape = self.shape;
        all_recs.sort_by(|a, b| compare_records(a, b, shape));
        self.sort_run = Some(SortRun {
            records: all_recs,
            cursor: 0,
        });
        Ok(None)
    }
}
