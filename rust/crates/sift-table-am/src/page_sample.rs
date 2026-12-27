#![forbid(unsafe_code)]

//! Safe page-row buffering and sparse virtual-block sampling span maps.

pub(crate) const SAMPLE_SPARSE_MIN_BLOCKS: u64 = 1024;
pub(crate) const SAMPLE_SPANS_MAX: usize = 65_536;
pub const SAMPLE_INVALID_BLOCK: u32 = 0xFFFF_FFFF;
pub const SAMPLE_MAX_BLOCK: u32 = 0xFFFF_FFFE;
pub const SAMPLE_INVALID_OFFSET: u16 = 0;

/// One coalesced inclusive virtual-block span `[lo, hi]` with prefix offset.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SampleSpan {
    pub lo: u32,
    pub hi: u32,
    pub prefix: u64,
}

/// Incremental span collector with adjacent coalescing and cap tracking.
#[derive(Clone, Debug, Default)]
pub struct SampleSpanCollector {
    pub items: Vec<SampleSpan>,
}

impl SampleSpanCollector {
    #[must_use]
    pub fn with_capacity(cap: usize) -> Self {
        Self {
            items: Vec::with_capacity(cap),
        }
    }

    pub fn push(&mut self, lo: u32, hi: u32) {
        if let Some(last) = self.items.last_mut()
            && lo >= last.lo
            && u64::from(lo) <= u64::from(last.hi) + 1
        {
            if hi > last.hi {
                last.hi = hi;
            }
            return;
        }
        self.items.push(SampleSpan { lo, hi, prefix: 0 });
    }

    #[must_use]
    pub fn at_cap(&self) -> bool {
        self.items.len() >= SAMPLE_SPANS_MAX
    }

    /// Sorts, merges overlapping/adjacent spans, computes prefix sums, and
    /// builds a finalized [`SampleSpanMap`].
    #[must_use]
    pub fn finish(mut self) -> SampleSpanMap {
        if self.items.is_empty() {
            return SampleSpanMap::default();
        }
        sift_host::sort::sort_unstable_by_key(&mut self.items[..], |s| (s.lo, s.hi));
        let mut merged: Vec<SampleSpan> = Vec::with_capacity(self.items.len());
        for sp in self.items {
            if let Some(last) = merged.last_mut()
                && u64::from(sp.lo) <= u64::from(last.hi) + 1
            {
                last.hi = last.hi.max(sp.hi);
            } else {
                merged.push(sp);
            }
        }
        let mut acc = 0u64;
        for sp in &mut merged {
            sp.prefix = acc;
            acc += u64::from(sp.hi) - u64::from(sp.lo) + 1;
        }
        SampleSpanMap {
            nblocks: acc.min(u64::from(SAMPLE_MAX_BLOCK)) as u32,
            spans: merged,
        }
    }
}

/// Checks whether a part with `[lo, hi]` vblocks and `nrows` rows is sparse
/// enough to warrant per-granule span refinement.
#[must_use]
pub const fn part_needs_sparse_refine(
    lo: u64,
    hi: u64,
    nrows: u64,
    collected_spans: usize,
) -> bool {
    hi >= lo
        && (hi - lo + 1) > max_u64(nrows.saturating_mul(4), SAMPLE_SPARSE_MIN_BLOCKS)
        && collected_spans < SAMPLE_SPANS_MAX
}

#[inline]
const fn max_u64(a: u64, b: u64) -> u64 {
    if a > b { a } else { b }
}

/// Finalized prefix-indexed span map mapping dense sample ordinals `0..nblocks`
/// to virtual block numbers.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SampleSpanMap {
    pub nblocks: u32,
    pub spans: Vec<SampleSpan>,
}

impl SampleSpanMap {
    /// Maps a sample ordinal `pos < self.nblocks` to its virtual block number.
    #[must_use]
    pub fn vblock_at(&self, pos: u32) -> u32 {
        let mut lo = 0usize;
        let mut hi = self.spans.len() - 1;
        while lo < hi {
            let mid = lo + (hi - lo).div_ceil(2);
            if self.spans[mid].prefix <= u64::from(pos) {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        self.spans[lo].lo + (u64::from(pos) - self.spans[lo].prefix) as u32
    }
}

/// Ordered buffer of visible rows loaded for one virtual block (`SiftTblF2PageRs`).
#[derive(Clone, Debug)]
pub struct PageRowBuffer<R> {
    rows: Vec<R>,
    pos: usize,
}

impl<R> Default for PageRowBuffer<R> {
    fn default() -> Self {
        Self::new()
    }
}

impl<R> PageRowBuffer<R> {
    #[must_use]
    pub fn new() -> Self {
        Self {
            rows: Vec::new(),
            pos: 0,
        }
    }

    pub fn push(&mut self, row: R) {
        self.rows.push(row);
    }

    pub fn sort_by_offset(&mut self, off_of: impl Fn(&R) -> u16) {
        sift_host::sort::sort_by_key(&mut self.rows[..], off_of);
    }

    pub fn drain_all(&mut self) -> std::vec::Drain<'_, R> {
        self.pos = 0;
        self.rows.drain(..)
    }

    #[must_use]
    pub fn max_offset(&self, off_of: impl Fn(&R) -> u16) -> u16 {
        self.rows.last().map_or(SAMPLE_INVALID_OFFSET, off_of)
    }

    /// Advances cursor until `off_of(row) >= target`; returns `true` if exact match.
    pub fn seek_offset(&mut self, target: u16, off_of: impl Fn(&R) -> u16) -> bool {
        while self.pos < self.rows.len() && off_of(&self.rows[self.pos]) < target {
            self.pos += 1;
        }
        self.pos < self.rows.len() && off_of(&self.rows[self.pos]) == target
    }

    /// Returns the current row without advancing.
    #[must_use]
    pub fn peek(&self) -> Option<&R> {
        self.rows.get(self.pos)
    }

    /// Advances cursor by one after emitting the peeked row.
    pub fn advance(&mut self) {
        if self.pos < self.rows.len() {
            self.pos += 1;
        }
    }
}
