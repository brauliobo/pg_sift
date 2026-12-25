//! Run-length compressed foreign column-delta log algorithms
//! (`src/table/f2/col_delta/foreign.c` / `flip4_table_f2/cd_foreign.rs`).
//!
//! Pure `#![forbid(unsafe_code)]` implementation of `ForeignRun` coalescing,
//! sorted tail merging, newest-first writer scanning, in-place settled-writer
//! pruning, and LRU key ordering. Host memory-context storage remains thin in
//! `flip4_table_f2/cd_foreign.rs` to preserve PG `sift_cache_room` / RSS accounting.

use core::cmp::Ordering;
use sift_abi::bytes::u16_at;
use sift_abi::bytes::u32_at;
use sift_abi::bytes::u64_at;

use sift_shm::RelFileLocator;

pub use sift_abi::format::SIFT_GRANULE_ROWS;
pub const INLINE_SCAN_CAP: usize = 8;

/// Lookup key for a per-granule foreign column-delta log.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct ForeignKey {
    pub part_id: u64,
    pub part_gen: u64,
    pub loc: RelFileLocator,
    pub granule: u32,
}

/// Decoded header fields needed by the foreign column-delta writer log.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ForeignEntryHdr {
    pub part_gen: u64,
    pub granule_id: u32,
    pub tid_blk: u32,
    pub tid_off: u16,
    pub row_ordinal: u16,
    pub rec_bytes: u16,
    pub ncols: u8,
    pub flags: u8,
    pub xmin: u32,
    pub cid: u32,
}

impl ForeignEntryHdr {
    #[inline]
    pub const fn tid(self) -> u64 {
        ((self.tid_blk as u64) << 16) | (self.tid_off as u64)
    }
}

/// Run-length compressed sequence of contiguous/strided column-delta headers.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ForeignRun {
    pub tid: u64,
    pub seq: u64,
    pub part_gen: u64,
    pub granule_id: u32,
    pub xmin: u32,
    pub cid: u32,
    pub row_ordinal: u16,
    pub len: u16,
    pub step: u16,
}

impl ForeignRun {
    #[inline]
    pub const fn new_single(h: &ForeignEntryHdr, seq: u64) -> Self {
        Self {
            tid: h.tid(),
            seq,
            part_gen: h.part_gen,
            granule_id: h.granule_id,
            xmin: h.xmin,
            cid: h.cid,
            row_ordinal: h.row_ordinal,
            len: 1,
            step: 0,
        }
    }

    #[inline]
    pub const fn step_to(&self, h: &ForeignEntryHdr) -> u64 {
        let tid = h.tid();
        if self.step > 0 {
            self.step as u64
        } else {
            tid.saturating_sub(self.tid)
        }
    }

    #[inline]
    pub const fn continues(&self, h: &ForeignEntryHdr, seq: u64) -> bool {
        let step = self.step_to(h);
        let span = (self.len as u64).saturating_mul(step);
        self.len < u16::MAX
            && step > 0
            && span < SIFT_GRANULE_ROWS as u64
            && self.seq + (self.len as u64) == seq
            && self.tid + span == h.tid()
            && (self.row_ordinal as u64) + span == (h.row_ordinal as u64)
            && self.part_gen == h.part_gen
            && self.granule_id == h.granule_id
            && self.xmin == h.xmin
            && self.cid == h.cid
    }

    /// Extends `self` with `h`, returning the new run span.
    #[inline]
    pub fn extend_with(&mut self, h: &ForeignEntryHdr) -> u32 {
        self.step = self.step_to(h) as u16;
        self.len += 1;
        ((self.len as u32) - 1) * (self.step as u32) + 1
    }

    #[inline]
    pub const fn rec_at(&self, tid: u64) -> Option<usize> {
        if tid < self.tid {
            return None;
        }
        let d = tid - self.tid;
        let step = if self.step == 0 { 1 } else { self.step as u64 };
        if d.is_multiple_of(step) && d / step < (self.len as u64) {
            Some((d / step) as usize)
        } else {
            None
        }
    }

    #[inline]
    pub const fn hdr_at(&self, k: usize) -> ForeignEntryHdr {
        let tid = self.tid + (k as u64) * (self.step as u64);
        ForeignEntryHdr {
            part_gen: self.part_gen,
            granule_id: self.granule_id,
            tid_blk: (tid >> 16) as u32,
            tid_off: (tid & 0xFFFF) as u16,
            row_ordinal: (self.row_ordinal as u64 + (k as u64) * (self.step as u64)) as u16,
            rec_bytes: 0,
            ncols: 0,
            flags: 0,
            xmin: self.xmin,
            cid: self.cid,
        }
    }
}

/// Compacts `runs` in place, retaining only elements satisfying `keep`.
/// Returns the new length.
pub fn retain_runs_in_place(
    runs: &mut [ForeignRun],
    mut keep: impl FnMut(&ForeignRun) -> bool,
) -> usize {
    let mut out = 0usize;
    for i in 0..runs.len() {
        if keep(&runs[i]) {
            if out != i {
                runs[out] = runs[i];
            }
            out += 1;
        }
    }
    out
}

/// Merges newly appended runs `runs[sorted..]` into the already-sorted prefix
/// `runs[..sorted]` by `(tid, seq)`.
pub fn merge_runs_tail(runs: &mut [ForeignRun], sorted: usize) {
    let k = runs.len().saturating_sub(sorted);
    if k > 1 {
        runs[sorted..].sort_unstable_by(|a, b| a.tid.cmp(&b.tid).then(a.seq.cmp(&b.seq)));
    }
    if k == 0
        || sorted == 0
        || (runs[sorted - 1].tid, runs[sorted - 1].seq) <= (runs[sorted].tid, runs[sorted].seq)
    {
        return;
    }
    let mut stack_tail = [ForeignRun::default(); 16];
    let mut heap_tail = Vec::new();
    let tail: &[ForeignRun] = if k <= stack_tail.len() {
        stack_tail[..k].copy_from_slice(&runs[sorted..]);
        &stack_tail[..k]
    } else {
        heap_tail.extend_from_slice(&runs[sorted..]);
        &heap_tail
    };
    let mut i = sorted as isize - 1;
    let mut j = tail.len() as isize - 1;
    let mut o = runs.len() as isize - 1;
    while j >= 0 {
        if i >= 0
            && (runs[i as usize].tid, runs[i as usize].seq)
                > (tail[j as usize].tid, tail[j as usize].seq)
        {
            runs[o as usize] = runs[i as usize];
            i -= 1;
        } else {
            runs[o as usize] = tail[j as usize];
            j -= 1;
        }
        o -= 1;
    }
}

/// Stack-backed accumulator for matching writer headers (avoids heap allocation in the common case).
#[derive(Debug)]
pub struct ScanHdrs {
    buf: [ForeignEntryHdr; INLINE_SCAN_CAP],
    len: usize,
    heap: Vec<ForeignEntryHdr>,
}

impl Default for ScanHdrs {
    fn default() -> Self {
        Self::new()
    }
}

impl ScanHdrs {
    pub fn new() -> Self {
        Self {
            buf: [ForeignEntryHdr::default(); INLINE_SCAN_CAP],
            len: 0,
            heap: Vec::new(),
        }
    }

    pub fn push(&mut self, h: ForeignEntryHdr) {
        if self.heap.is_empty() && self.len < INLINE_SCAN_CAP {
            self.buf[self.len] = h;
            self.len += 1;
        } else {
            if self.heap.is_empty() {
                self.heap.reserve(INLINE_SCAN_CAP * 2);
                self.heap.extend_from_slice(&self.buf[..self.len]);
            }
            self.heap.push(h);
        }
    }

    pub fn as_slice(&self) -> &[ForeignEntryHdr] {
        if self.heap.is_empty() {
            &self.buf[..self.len]
        } else {
            self.heap.as_slice()
        }
    }
}

/// Collects all headers matching `tid` from sorted `runs` in newest-first `seq` order.
pub fn scan_matching_runs(runs: &[ForeignRun], maxspan: u32, tid: u64) -> ScanHdrs {
    let mut out = ScanHdrs::new();
    let at = runs.partition_point(|r| r.tid < tid);
    let end = runs.partition_point(|r| r.tid < tid.saturating_add(1));
    let back = tid.min((maxspan.max(1) - 1) as u64);
    let from = runs.partition_point(|r| r.tid < tid - back);

    let mut before_buf = [(0u64, 0usize, 0usize); INLINE_SCAN_CAP];
    let mut before_len = 0usize;
    let mut before_heap: Vec<(u64, usize, usize)> = Vec::new();
    for (i, run) in runs.iter().enumerate().take(at).skip(from) {
        if let Some(step_k) = run.rec_at(tid) {
            let item = (run.seq + step_k as u64, i, step_k);
            if before_heap.is_empty() && before_len < INLINE_SCAN_CAP {
                before_buf[before_len] = item;
                before_len += 1;
            } else {
                if before_heap.is_empty() {
                    before_heap.extend_from_slice(&before_buf[..before_len]);
                }
                before_heap.push(item);
            }
        }
    }
    let before: &mut [(u64, usize, usize)] = if before_heap.is_empty() {
        &mut before_buf[..before_len]
    } else {
        &mut before_heap
    };
    if before.len() > 1 {
        before.sort_unstable_by_key(|b| core::cmp::Reverse(b.0));
    }

    let mut i = end as isize - 1;
    let mut j = 0usize;
    while i >= at as isize || j < before.len() {
        let take_at = i >= at as isize
            && (j == before.len() || runs[i as usize].seq.cmp(&before[j].0) == Ordering::Greater);
        if take_at {
            out.push(runs[i as usize].hdr_at(0));
            i -= 1;
        } else {
            let (_, ridx, step_k) = before[j];
            out.push(runs[ridx].hdr_at(step_k));
            j += 1;
        }
    }
    out
}

/// Moves `key` to the back (most-recently-used position) of `lru`.
pub fn lru_touch(lru: &mut Vec<ForeignKey>, key: ForeignKey) {
    if let Some(pos) = lru.iter().position(|&k| k == key) {
        lru.remove(pos);
    }
    lru.push(key);
}

/// Decodes `(rec_bytes, part_gen, granule_id, xmin)` from a 32-byte record header slice.
#[inline]
pub fn decode_foreign_rec_prefix(rec: &[u8]) -> Option<(usize, u64, u32, u32)> {
    if rec.len() < 32 {
        return None;
    }
    let rec_bytes = usize::from(u16_at(rec, 20));
    if rec_bytes < 32 || rec_bytes > rec.len() {
        return None;
    }
    Some((rec_bytes, u64_at(rec, 0), u32_at(rec, 8), u32_at(rec, 24)))
}

/// Removes `key` from `lru` if present.
pub fn lru_remove(lru: &mut Vec<ForeignKey>, key: ForeignKey) {
    if let Some(pos) = lru.iter().position(|&k| k == key) {
        lru.remove(pos);
    }
}
