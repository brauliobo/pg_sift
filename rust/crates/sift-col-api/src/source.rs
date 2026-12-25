#![forbid(unsafe_code)]

//! Format-neutral column source traits & scan data structures (`src/col/api/source.h`).

use sift_host::SiftError;

use crate::predicate::{ColGroupPred, ColOp, ColPred, str_matches_op};
use crate::schema::{ColSchema, ColStore, ColValue};

/// Source open flags (`SIFT_COLO_*` in `src/col/api/source.h`).
pub const SIFT_COLO_NOWBUF: u32 = 0x0001;
pub const SIFT_COLO_NOCHECKS: u32 = 0x0002;
pub const SIFT_COLO_SNAP_HELD: u32 = 0x0004;
pub const SIFT_COLO_NOACL: u32 = 0x0008;
pub const SIFT_COLO_POINTS: u32 = 0x0010;
pub const SIFT_COLO_POINT_TIDS: u32 = 0x0020;
pub const SIFT_COLO_POINT_ROWS: u32 = 0x0040;
pub const SIFT_COLO_POINT_LAZY: u32 = 0x0080;
pub const SIFT_COLO_SCOPE: u32 = 0x0100;

/// Bitvector selection over `n` rows or elements (`SiftColSel`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ColSel {
    pub n: u32,
    pub count: u32,
    pub bits: Vec<u64>,
}

impl ColSel {
    /// Allocates an all-zero selection of `n` slots.
    pub fn empty(n: u32) -> Self {
        let nwords = (n as usize).div_ceil(64);
        Self {
            n,
            count: 0,
            bits: vec![0u64; nwords],
        }
    }

    /// Allocates an all-selected selection of `n` slots (trailing bits cleared).
    pub fn all(n: u32) -> Self {
        let nwords = (n as usize).div_ceil(64);
        let mut bits = vec![u64::MAX; nwords];
        if n > 0 && !n.is_multiple_of(64) {
            bits[nwords - 1] = (1u64 << (n % 64)) - 1;
        }
        Self { n, count: n, bits }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    #[inline]
    pub fn test(&self, idx: u32) -> bool {
        let i = idx as usize;
        idx < self.n && ((self.bits[i / 64] >> (i % 64)) & 1) != 0
    }

    #[inline]
    pub fn set(&mut self, idx: u32) {
        if idx < self.n {
            let i = idx as usize;
            let mask = 1u64 << (i % 64);
            if (self.bits[i / 64] & mask) == 0 {
                self.bits[i / 64] |= mask;
                self.count += 1;
            }
        }
    }

    #[inline]
    pub fn clear(&mut self, idx: u32) {
        if idx < self.n {
            let i = idx as usize;
            let mask = 1u64 << (i % 64);
            if (self.bits[i / 64] & mask) != 0 {
                self.bits[i / 64] &= !mask;
                self.count -= 1;
            }
        }
    }

    /// Masks trailing bits past `n` and recomputes exact `count`.
    pub fn recount(&mut self) -> u32 {
        if self.n > 0 && !self.n.is_multiple_of(64) {
            let last = self.bits.len() - 1;
            self.bits[last] &= (1u64 << (self.n % 64)) - 1;
        }
        self.count = self.bits.iter().map(|w| w.count_ones()).sum();
        self.count
    }

    /// Intersects `self` with `mask` word-by-word and returns new `count`.
    pub fn and_words(&mut self, mask: &[u64]) -> u32 {
        for (dst, &src) in self.bits.iter_mut().zip(mask.iter()) {
            *dst &= src;
        }
        for dst in self.bits.iter_mut().skip(mask.len()) {
            *dst = 0;
        }
        self.recount()
    }

    /// Extracts ascending indices of set bits (`sift_col_sel_idx`).
    pub fn to_indices(&self) -> Vec<u32> {
        let mut out = Vec::with_capacity(self.count as usize);
        for (w_idx, &w) in self.bits.iter().enumerate() {
            let mut m = w;
            let base = (w_idx * 64) as u32;
            while m != 0 {
                let tz = m.trailing_zeros();
                let pos = base + tz;
                if pos < self.n {
                    out.push(pos);
                }
                m &= m - 1;
            }
        }
        out
    }
}

/// Segment string dictionary view (`SiftColDict`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ColDict {
    pub id: u64,
    pub offsets: Vec<u32>,
    pub bytes: Vec<u8>,
    pub sorted: Option<Vec<u32>>,
    pub row_counts: Option<Vec<u32>>,
}

impl ColDict {
    pub fn from_strings(id: u64, strings: &[&[u8]]) -> Self {
        let mut offsets = Vec::with_capacity(strings.len() + 1);
        let mut bytes = Vec::new();
        offsets.push(0);
        for s in strings {
            bytes.extend_from_slice(s);
            offsets.push(bytes.len() as u32);
        }
        Self {
            id,
            offsets,
            bytes,
            sorted: None,
            row_counts: None,
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.offsets.len().saturating_sub(1)
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    pub fn get(&self, code: u32) -> Option<&[u8]> {
        let c = code as usize;
        let lo = *self.offsets.get(c)? as usize;
        let hi = *self.offsets.get(c + 1)? as usize;
        self.bytes.get(lo..hi)
    }

    /// Finds `needle` in the dictionary (binary search if `sorted` is cached, else linear).
    pub fn find(&self, needle: &[u8]) -> Option<u32> {
        if let Some(order) = &self.sorted {
            return order
                .binary_search_by(|&code| self.get(code).unwrap_or(&[]).cmp(needle))
                .ok()
                .map(|pos| order[pos]);
        }
        (0..self.len() as u32).find(|&code| self.get(code) == Some(needle))
    }

    /// Matches `op` against `vals`, setting matching code bits in `lut` and returning match count.
    pub fn match_op(&self, op: ColOp, vals: &[ColValue], lut: &mut [u64]) -> u32 {
        let mut hits = 0u32;
        for code in 0..self.len() {
            if let Some(s) = self.get(code as u32)
                && str_matches_op(op, s, vals)
            {
                if let Some(w) = lut.get_mut(code / 64) {
                    *w |= 1u64 << (code % 64);
                }
                hits += 1;
            }
        }
        hits
    }
}

/// Decoded leaf column values for a selection (`SiftColVec`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ColVec {
    pub store: ColStore,
    pub n: u32,
    pub ints: Vec<i64>,
    pub floats: Vec<f64>,
    pub codes: Vec<u32>,
    pub dict: Option<ColDict>,
    pub voff: Vec<u64>,
    pub vbytes: Vec<u8>,
    pub nulls: Option<Vec<u64>>,
    pub ovf: Option<Vec<u64>>,
    /// Per-row element start offsets (`len == nrows + 1`) when reading a child of a `Group`.
    pub offsets: Option<Vec<u32>>,
    pub nrows: u32,
}

impl ColVec {
    #[inline]
    pub fn is_null(&self, idx: usize) -> bool {
        self.nulls
            .as_ref()
            .is_some_and(|bm| ((bm[idx / 64] >> (idx % 64)) & 1) != 0)
    }

    #[inline]
    pub fn is_ovf(&self, idx: usize) -> bool {
        self.ovf
            .as_ref()
            .is_some_and(|bm| ((bm[idx / 64] >> (idx % 64)) & 1) != 0)
    }

    /// Reads string bytes at slot `idx` from either dictionary codes or inline `voff`/`vbytes`.
    pub fn str_at(&self, idx: usize) -> Option<&[u8]> {
        if self.is_null(idx) {
            return None;
        }
        if let Some(d) = &self.dict {
            return d.get(*self.codes.get(idx)?);
        }
        let lo = *self.voff.get(idx)? as usize;
        let hi = *self.voff.get(idx + 1)? as usize;
        self.vbytes.get(lo..hi)
    }
}

/// Per-unit column zone summary (`SiftColZone`).
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct ColZone {
    pub min: i64,
    pub max: i64,
    pub sum_i: i64,
    pub sum_f: f64,
    pub nvals: u32,
    pub nnull: u32,
    pub nosum: bool,
    pub has_nan: bool,
    pub is_const: bool,
    pub has_ovf: bool,
    pub inline_vals: bool,
}

/// EXPLAIN and diagnostic counters of a column source (`SiftColCounters`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ColCounters {
    pub segments: i64,
    pub wbuf_rows: i64,
    pub dirty_rows: i64,
    pub units: i64,
    pub units_pruned: i64,
    pub units_set: i64,
    pub rows_scanned: i64,
    pub point_units: i64,
    pub point_rows: i64,
    pub run_windows: i64,
    pub rows_vetted: i64,
    pub rows_log: i64,
    pub heap_pages: i64,
    pub bytes_decoded: i64,
    pub tests_made: i64,
    pub simd_level: u32,
}

/// Descriptor of one yielded scan unit (`SiftColUnit`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ColUnit {
    pub seg_gen: u64,
    pub unit_idx: u32,
    pub sb: u32,
    pub nrows: u32,
    pub in_wbuf: bool,
    pub nsu: u32,
    pub except_leaf: Option<usize>,
}

/// Recursive zone-pruning expression (`SiftColPrune`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ColPrune {
    pub preds: Vec<ColPred>,
    pub any: bool,
    pub kids: Vec<ColPrune>,
    pub key_col: Option<usize>,
    pub exact_set: Vec<i64>,
}

/// Visibility hook between the column source and the indexed table (`SiftColVisibility`).
pub trait ColVisibility {
    /// Writes a 256-bit all-visible page mask for superblock `sb`.
    fn sb_mask(&self, sb: u32, pagemask: &mut [u64; 4]);

    /// Filters `offmask` (bit `off - 1` per heap offset in block `blk`) to visible rows
    /// and returns the number of surviving offsets.
    fn filter_page(&mut self, blk: u32, offmask: &mut [u64; 8]) -> u32;

    /// Number of heap pages read since the previous call.
    fn take_heap_pages(&mut self) -> i64 {
        0
    }
}

/// All-visible visibility double for pure-Rust / analytical tests where every page is visible.
#[derive(Copy, Clone, Debug, Default)]
pub struct AllVisible;

impl ColVisibility for AllVisible {
    fn sb_mask(&self, _sb: u32, pagemask: &mut [u64; 4]) {
        *pagemask = [u64::MAX; 4];
    }

    fn filter_page(&mut self, _blk: u32, offmask: &mut [u64; 8]) -> u32 {
        offmask.iter().map(|w| w.count_ones()).sum()
    }
}

/// Format-neutral column scan source (`SiftColSource`).
pub trait ColSource {
    fn schema(&self) -> &ColSchema;
    fn open_flags(&self) -> u32;
    fn begin(&mut self, preds: &[ColPred], sb_lo: u32, sb_hi: u32) -> Result<(), SiftError>;
    fn next_unit(&mut self) -> Result<Option<ColUnit>, SiftError>;
    fn zone(&self, unit: &ColUnit, col: usize) -> Result<ColZone, SiftError>;
    fn unit_exact(&self, unit: &ColUnit) -> bool;
    fn unit_allvisible(&self, unit: &ColUnit) -> bool;
    fn sel_all(&mut self, unit: &ColUnit) -> Result<ColSel, SiftError>;
    fn filter(
        &mut self,
        unit: &ColUnit,
        preds: &[ColPred],
        sel: &mut ColSel,
    ) -> Result<bool, SiftError>;
    fn filter_group(
        &mut self,
        unit: &ColUnit,
        gp: &ColGroupPred,
        sel: &mut ColSel,
    ) -> Result<bool, SiftError>;
    fn vet(
        &mut self,
        unit: &ColUnit,
        vis: &mut dyn ColVisibility,
        sel: &mut ColSel,
    ) -> Result<bool, SiftError>;
    fn read_col(
        &mut self,
        unit: &ColUnit,
        col: usize,
        sel: Option<&ColSel>,
    ) -> Result<ColVec, SiftError>;
    fn tids(&mut self, unit: &ColUnit, sel: &ColSel) -> Result<Vec<u64>, SiftError>;
    fn counters(&self) -> &ColCounters;
}
