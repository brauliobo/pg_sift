//! Format 2 part key-order verification and bounded heap-TID reconciliation
//! tracker (`src/col/f2/check.c`).

use std::collections::{BTreeMap, HashSet};

pub(crate) const BOUND_BYTES: usize = 40;
const BOUND_COMPS: usize = 3;
const BOUND_TID_MAX: u64 = (1u64 << 48) - 1;
const KEY_DESC: u8 = 1;
const KEY_NULLS_FIRST: u8 = 2;
const TAG_VALUE: u8 = 1;
const TAG_NULL: u8 = 2;
const TAG_TID: u8 = 3;
const TAG_NULL_FIRST: u8 = 4;
const TAG_VALUE_NF: u8 = 5;

/// Encodes up to 3 optional integer sort keys + optional 48-bit TID into the
/// 40-byte big-endian order-preserving key bound matching `sift_bound_pack` / `sift_row_key`.
pub fn encode_int_key_bound(vals: &[Option<i64>], flags: &[u8], tid: Option<u64>) -> [u8; BOUND_BYTES] {
    let mut out = [0u8; BOUND_BYTES];
    let mut pos = 0usize;
    let count = vals.len().min(BOUND_COMPS);
    for (k, &val) in vals.iter().take(count).enumerate() {
        let fl = flags.get(k).copied().unwrap_or(0);
        let nf = (fl & KEY_NULLS_FIRST) != 0;
        match val {
            None => {
                out[pos] = if nf { TAG_NULL_FIRST } else { TAG_NULL };
                pos += 1;
            }
            Some(v) => {
                out[pos] = if nf { TAG_VALUE_NF } else { TAG_VALUE };
                pos += 1;
                let ord = if (fl & KEY_DESC) != 0 { (!v) as u64 } else { v as u64 } ^ (1u64 << 63);
                out[pos..pos + 8].copy_from_slice(&ord.to_be_bytes());
                pos += 8;
            }
        }
    }
    if let Some(t) = tid
        && count <= BOUND_COMPS
        && pos + 7 <= BOUND_BYTES
    {
        out[pos] = TAG_TID;
        pos += 1;
        let be = (t & BOUND_TID_MAX).to_be_bytes();
        out[pos..pos + 6].copy_from_slice(&be[2..8]);
    }
    out
}

/// Error returned when checking a granule's rows in `sift_f2_check_part`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum PartKeyErr {
    NotAscending { row: u32 },
    OutOfRange { row: u32 },
}

/// Stateful validator across all granules of one part (`sift_f2_check_part`).
#[derive(Clone, Debug)]
pub struct PartKeyChecker {
    part_lo: [u8; BOUND_BYTES],
    part_hi: [u8; BOUND_BYTES],
    partition_lo: [u8; BOUND_BYTES],
    partition_hi: [u8; BOUND_BYTES],
    partition_has_hi: bool,
    prev: [u8; BOUND_BYTES],
    least: [u8; BOUND_BYTES],
    greatest: [u8; BOUND_BYTES],
    have_prev: bool,
}

impl PartKeyChecker {
    pub fn new(
        part_lo: [u8; BOUND_BYTES],
        part_hi: [u8; BOUND_BYTES],
        partition_lo: [u8; BOUND_BYTES],
        partition_hi: [u8; BOUND_BYTES],
    ) -> Self {
        Self {
            part_lo,
            part_hi,
            partition_lo,
            partition_hi,
            partition_has_hi: partition_hi != [0u8; BOUND_BYTES],
            prev: [0u8; BOUND_BYTES],
            least: [0xFFu8; BOUND_BYTES],
            greatest: [0u8; BOUND_BYTES],
            have_prev: false,
        }
    }

    /// Validates all rows of one granule against sort monotonicity and manifest bounds.
    pub fn check_granule(
        &mut self,
        nsort: usize,
        sort_flags: &[u8],
        _sort_without_tid: bool,
        col_vals: &[&[i64]],
        col_nulls: &[&[bool]],
        tids: &[u64],
    ) -> Result<(), PartKeyErr> {
        let nint = col_vals.len().min(col_nulls.len());
        let used_comps = nint.min(BOUND_COMPS);
        let include_tid = used_comps >= nsort;
        let mut comp_buf = [None; BOUND_COMPS];

        for (r, &tid) in tids.iter().enumerate() {
            for k in 0..used_comps {
                comp_buf[k] = if col_nulls[k][r] { None } else { Some(col_vals[k][r]) };
            }
            let key = if nsort == 0 {
                [0u8; BOUND_BYTES]
            } else {
                encode_int_key_bound(&comp_buf[..used_comps], sort_flags, include_tid.then_some(tid))
            };
            let prefix = if nsort == 0 {
                [0u8; BOUND_BYTES]
            } else {
                encode_int_key_bound(&comp_buf[..used_comps], sort_flags, None)
            };

            if self.have_prev && self.prev > prefix {
                return Err(PartKeyErr::NotAscending { row: r as u32 });
            }
            if key < self.least {
                self.least = key;
            }
            if key > self.greatest {
                self.greatest = key;
            }
            self.prev = prefix;
            self.have_prev = true;
            if key < self.part_lo
                || key > self.part_hi
                || key < self.partition_lo
                || (self.partition_has_hi && key >= self.partition_hi)
            {
                return Err(PartKeyErr::OutOfRange { row: r as u32 });
            }
        }
        Ok(())
    }

    /// Verifies that the observed least/greatest keys match the manifest bounds.
    pub fn bounds_exact(&self) -> bool {
        !self.have_prev || (self.least == self.part_lo && self.greatest == self.part_hi)
    }
}

/// Action returned by [`HeapTidTracker::check_heap_tid`].
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum HeapTidAction {
    Present = 0,
    Missing = 1,
    Queued = 2,
    FlushRecheck = 3,
}

const HI_OFF_WORDS: usize = 4;
const HI_OFF_MAX: u16 = (64 + HI_OFF_WORDS * 64) as u16;

/// Bounded per-block bitmap set of live index TIDs below `cut` plus recheck
/// buffer for TIDs at or above `cut` (`HeapTids` + `HeapCheck` in `src/col/f2/check.c`).
///
/// Offsets `0..64` live in a single `u64` per block (`lo`), keeping wide-row tables
/// (many blocks, few rows/block) at ~16 B/block; offsets `64..320` spill into `hi`.
#[derive(Clone, Debug)]
pub struct HeapTidTracker {
    lo: BTreeMap<u32, u64>,
    hi: BTreeMap<u32, [u64; HI_OFF_WORDS]>,
    extra: HashSet<u64>,
    count: usize,
    cap: usize,
    from: u32,
    cut: u32,
    twice: Option<u64>,
    recheck: Vec<u64>,
    recheck_cap: usize,
    shown: u64,
    seen: u64,
}

impl HeapTidTracker {
    pub fn new(cap: usize, recheck_cap: usize) -> Self {
        let cap = cap.max(1);
        let recheck_cap = recheck_cap.max(1);
        Self {
            lo: BTreeMap::new(),
            hi: BTreeMap::new(),
            extra: HashSet::new(),
            count: 0,
            cap,
            from: 0,
            cut: u32::MAX,
            twice: None,
            recheck: Vec::new(),
            recheck_cap,
            shown: 0,
            seen: 0,
        }
    }

    fn insert_tid(&mut self, tid: u64) {
        let known = self.count;
        self.add_tid(tid);
        if self.count == known {
            self.twice = Some(self.twice.map_or(tid, |first| first.min(tid)));
        }
    }

    fn add_tid(&mut self, tid: u64) {
        let blk = (tid >> 16) as u32;
        let off = (tid & 0xFFFF) as u16;
        if off < 64 {
            let bits = self.lo.entry(blk).or_insert(0u64);
            let mask = 1u64 << off;
            if (*bits & mask) == 0 {
                *bits |= mask;
                self.count += 1;
            }
        } else if off < HI_OFF_MAX {
            let bits = self.hi.entry(blk).or_insert([0u64; HI_OFF_WORDS]);
            let rel = (off - 64) as usize;
            let word = rel >> 6;
            let mask = 1u64 << (rel & 63);
            if (bits[word] & mask) == 0 {
                bits[word] |= mask;
                self.count += 1;
            }
        } else if self.extra.insert(tid) {
            self.count += 1;
        }
    }

    fn contains_tid(&self, tid: u64) -> bool {
        let blk = (tid >> 16) as u32;
        let off = (tid & 0xFFFF) as u16;
        if off < 64 {
            self.lo.get(&blk).is_some_and(|&w| ((w >> off) & 1) != 0)
        } else if off < HI_OFF_MAX {
            self.hi.get(&blk).is_some_and(|bits| {
                let rel = (off - 64) as usize;
                ((bits[rel >> 6] >> (rel & 63)) & 1) != 0
            })
        } else {
            self.extra.contains(&tid)
        }
    }

    fn apply_cut(&mut self) {
        if self.count < self.cap {
            return;
        }
        let target = self.count / 2;
        let mut seen = 0usize;
        let mut mid_blk = u32::MAX;
        let mut lo_it = self.lo.iter().peekable();
        let mut hi_it = self.hi.iter().peekable();
        loop {
            let b1 = lo_it.peek().map(|&(&b, _)| b);
            let b2 = hi_it.peek().map(|&(&b, _)| b);
            let next_blk = match (b1, b2) {
                (Some(a), Some(b)) => a.min(b),
                (Some(a), None) => a,
                (None, Some(b)) => b,
                (None, None) => break,
            };
            let mut n = 0usize;
            if let Some((_, &w)) = lo_it.next_if(|&(&b, _)| b == next_blk) {
                n += w.count_ones() as usize;
            }
            if let Some((_, bits)) = hi_it.next_if(|&(&b, _)| b == next_blk) {
                n += bits.iter().map(|w| w.count_ones() as usize).sum::<usize>();
            }
            seen += n;
            if seen > target {
                mid_blk = next_blk;
                break;
            }
        }
        if mid_blk == u32::MAX && !self.extra.is_empty() {
            let mut extra_blks: Vec<u32> = self.extra.iter().map(|&t| (t >> 16) as u32).collect();
            extra_blks.sort_unstable();
            mid_blk = extra_blks[extra_blks.len() / 2];
        }
        self.cut = mid_blk;
        let dropped_lo = self.lo.split_off(&mid_blk);
        for &w in dropped_lo.values() {
            self.count -= w.count_ones() as usize;
        }
        let dropped_hi = self.hi.split_off(&mid_blk);
        for bits in dropped_hi.values() {
            let n: usize = bits.iter().map(|w| w.count_ones() as usize).sum();
            self.count -= n;
        }
        if !self.extra.is_empty() {
            let before = self.extra.len();
            self.extra.retain(|&t| ((t >> 16) as u32) < mid_blk);
            self.count -= before - self.extra.len();
        }
    }

    /// Absorbs one batch of `(tids, live_bitmap)` from `sift_f2_scan_sink`.
    /// Only rows from settled parts (which reads show without vetting against the heap) count toward `shown_only`.
    pub fn mark_live_batch(&mut self, tids: &[u64], live_bits: &[u64], settled: bool) {
        for (r, &tid) in tids.iter().enumerate() {
            let word = live_bits.get(r >> 6).copied().unwrap_or(0);
            if ((word >> (r & 63)) & 1) == 0 {
                continue;
            }
            self.mark_live_with(tid, settled);
        }
    }

    fn mark_live_with(&mut self, tid: u64, settled: bool) {
        let blk = (tid >> 16) as u32;
        self.shown += u64::from(settled && self.from == 0);
        if self.count >= self.cap && (self.from..self.cut).contains(&blk) {
            self.apply_cut();
        }
        if (self.from..self.cut).contains(&blk) {
            self.insert_tid(tid);
        }
    }

    /// Notes the address of a live row, if this pass keeps it.
    pub fn mark_live(&mut self, tid: u64) {
        self.mark_live_with(tid, true);
    }

    /// Whether this pass keeps the address and no row was noted at it.
    pub fn lacks(&self, tid: u64) -> bool {
        (self.from..self.cut).contains(&((tid >> 16) as u32)) && !self.contains_tid(tid)
    }

    /// The least address noted for more than one live row.
    pub const fn stored_twice(&self) -> Option<u64> {
        self.twice
    }

    /// Makes room for the addresses that did not fit, and says whether there are any: the rows are then noted again.
    pub fn next_pass(&mut self) -> bool {
        if self.cut == u32::MAX {
            return false;
        }
        self.from = self.cut;
        self.cut = u32::MAX;
        self.count = 0;
        self.lo.clear();
        self.hi.clear();
        self.extra.clear();
        true
    }

    /// Checks one live heap TID against the kept set or queues it for recheck.
    pub fn check_heap_tid(&mut self, tid: u64) -> HeapTidAction {
        self.seen += 1;
        let blk = (tid >> 16) as u32;
        if blk >= self.cut {
            self.recheck.push(tid);
            if self.recheck.len() >= self.recheck_cap { HeapTidAction::FlushRecheck } else { HeapTidAction::Queued }
        } else if self.contains_tid(tid) {
            HeapTidAction::Present
        } else {
            HeapTidAction::Missing
        }
    }

    /// How many more rows the first pass showed than the heap has, once every heap row was checked and found.
    pub const fn shown_only(&self) -> u64 {
        self.shown.saturating_sub(self.seen)
    }

    /// Sorts the pending recheck TIDs in place and returns them as a slice.
    pub fn sort_recheck(&mut self) -> &[u64] {
        self.recheck.sort_unstable();
        &self.recheck
    }

    pub fn clear_recheck(&mut self) {
        self.recheck.clear();
    }
}
