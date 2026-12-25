//! Multi-stream sorted projection merge (`proj/merge.{h,c}`), bounded Top-K
//! heap for unordered fallback parts, and index-only sort visibility/reconstruction
//! (`proj/sort_ios.{h,c}`).

use std::cmp::Ordering;
use std::collections::BinaryHeap;

use sift_f2_derived::{ProjColumn, ProjSpec};
use sift_f2_l0::{Cell, cmp_f8};
use sift_granule::ColKind;

/// Owned row yielded by a sorted projection stream or fallback source.
#[derive(Clone, Debug, PartialEq)]
pub struct ProjRow {
    pub tid: u64,
    pub cells: Vec<Cell>,
    pub stale: bool,
}

/// Compares two rows according to `spec.keys` (`DESC`, `NULLS FIRST`, PG float8
/// total order via `cmp_f8`, bytewise string order, tie-breaking by `tid`).
pub fn cmp_proj_rows(spec: &ProjSpec, cols: &[ProjColumn], a: &ProjRow, b: &ProjRow) -> Ordering {
    for k in &spec.keys {
        let leaf = k.leaf as usize;
        let ca = a.cells.get(leaf);
        let cb = b.cells.get(leaf);
        let ord = match (ca, cb) {
            (None, None) => Ordering::Equal,
            (Some(x), Some(y)) if x.isnull && y.isnull => Ordering::Equal,
            (None, Some(y)) if y.isnull => Ordering::Equal,
            (Some(x), None) if x.isnull => Ordering::Equal,
            (None, Some(_)) => {
                if k.nulls_first {
                    Ordering::Less
                } else {
                    Ordering::Greater
                }
            }
            (Some(x), _) if x.isnull => {
                if k.nulls_first {
                    Ordering::Less
                } else {
                    Ordering::Greater
                }
            }
            (_, None) => {
                if k.nulls_first {
                    Ordering::Greater
                } else {
                    Ordering::Less
                }
            }
            (_, Some(y)) if y.isnull => {
                if k.nulls_first {
                    Ordering::Greater
                } else {
                    Ordering::Less
                }
            }
            (Some(x), Some(y)) => {
                let kind = cols.get(leaf).map_or(ColKind::Int as u8, |c| c.kind);
                let raw = if kind == ColKind::F8 as u8 {
                    cmp_f8(x.f, y.f)
                } else if kind == ColKind::Str as u8 {
                    x.s.cmp(&y.s)
                } else {
                    x.i.cmp(&y.i)
                };
                if k.desc { raw.reverse() } else { raw }
            }
        };
        if ord != Ordering::Equal {
            return ord;
        }
    }
    a.tid.cmp(&b.tid)
}

/// Sorted source stream consumed by [`ProjMerge`].
pub trait ProjRowStream {
    fn next_row(&mut self) -> Option<ProjRow>;
}

/// Slice/Vec-backed [`ProjRowStream`].
#[derive(Clone, Debug)]
pub struct VecProjStream {
    rows: std::vec::IntoIter<ProjRow>,
}

impl VecProjStream {
    pub fn new(rows: Vec<ProjRow>) -> Self {
        Self {
            rows: rows.into_iter(),
        }
    }
}

impl ProjRowStream for VecProjStream {
    fn next_row(&mut self) -> Option<ProjRow> {
        self.rows.next()
    }
}

/// Bounded Top-K accumulator for unordered fallback parts (`SiftProjTopK` in `proj/merge.c`).
#[derive(Clone, Debug)]
pub struct ProjTopK {
    spec: ProjSpec,
    cols: Vec<ProjColumn>,
    limit: Option<usize>,
    rows: Vec<ProjRow>,
}

impl ProjTopK {
    pub fn new(spec: ProjSpec, cols: Vec<ProjColumn>, limit: Option<usize>) -> Self {
        Self {
            spec,
            cols,
            limit,
            rows: Vec::new(),
        }
    }

    /// Returns `true` if `row` can enter the bounded Top-K set (`sift_proj_topk_accepts`).
    pub fn accepts(&self, row: &ProjRow) -> bool {
        let Some(lim) = self.limit else {
            return true;
        };
        if lim == 0 {
            return false;
        }
        if self.rows.len() < lim {
            return true;
        }
        // `self.rows[0]` holds the current worst kept row when full.
        cmp_proj_rows(&self.spec, &self.cols, row, &self.rows[0]).is_lt()
    }

    /// Offers an unordered row (`sift_proj_topk_add`).
    pub fn offer(&mut self, row: ProjRow) {
        let Some(lim) = self.limit else {
            self.rows.push(row);
            return;
        };
        if lim == 0 {
            return;
        }
        if self.rows.len() < lim {
            self.rows.push(row);
            if self.rows.len() == lim {
                self.bubble_worst_to_front();
            }
            return;
        }
        if cmp_proj_rows(&self.spec, &self.cols, &row, &self.rows[0]).is_lt() {
            self.rows[0] = row;
            self.bubble_worst_to_front();
        }
    }

    fn bubble_worst_to_front(&mut self) {
        let mut worst = 0usize;
        for i in 1..self.rows.len() {
            if cmp_proj_rows(&self.spec, &self.cols, &self.rows[i], &self.rows[worst]).is_gt() {
                worst = i;
            }
        }
        self.rows.swap(0, worst);
    }

    /// Sorts retained rows and yields them as a [`VecProjStream`].
    pub fn into_sorted_stream(mut self) -> VecProjStream {
        self.rows
            .sort_by(|a, b| cmp_proj_rows(&self.spec, &self.cols, a, b));
        VecProjStream::new(self.rows)
    }
}

struct HeapItem {
    stream_idx: usize,
    row: ProjRow,
    spec: ProjSpec,
    cols: Vec<ProjColumn>,
}

impl PartialEq for HeapItem {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}
impl Eq for HeapItem {}
impl PartialOrd for HeapItem {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for HeapItem {
    fn cmp(&self, other: &Self) -> Ordering {
        // Reverse order for min-heap via std::collections::BinaryHeap.
        cmp_proj_rows(&self.spec, &self.cols, &other.row, &self.row)
            .then_with(|| other.stream_idx.cmp(&self.stream_idx))
    }
}

/// Multi-way sorted projection merge stopping at `limit` (`SiftProjMerge`).
pub struct ProjMerge {
    spec: ProjSpec,
    cols: Vec<ProjColumn>,
    limit: Option<usize>,
    emitted: usize,
    streams: Vec<Box<dyn ProjRowStream>>,
    heap: BinaryHeap<HeapItem>,
    primed: bool,
    last_source: Option<usize>,
}

impl core::fmt::Debug for ProjMerge {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ProjMerge")
            .field("streams", &self.streams.len())
            .field("limit", &self.limit)
            .field("emitted", &self.emitted)
            .field("primed", &self.primed)
            .finish()
    }
}

impl ProjMerge {
    pub fn new(spec: ProjSpec, cols: Vec<ProjColumn>, limit: Option<usize>) -> Self {
        Self {
            spec,
            cols,
            limit,
            emitted: 0,
            streams: Vec::new(),
            heap: BinaryHeap::new(),
            primed: false,
            last_source: None,
        }
    }

    pub fn add_stream<S: ProjRowStream + 'static>(&mut self, stream: S) {
        self.streams.push(Box::new(stream));
    }

    fn prime(&mut self) {
        if self.primed {
            return;
        }
        self.primed = true;
        for (idx, s) in self.streams.iter_mut().enumerate() {
            if let Some(row) = s.next_row() {
                self.heap.push(HeapItem {
                    stream_idx: idx,
                    row,
                    spec: self.spec.clone(),
                    cols: self.cols.clone(),
                });
            }
        }
    }

    /// Returns the next merged row in exact projection sort order, stopping at `limit`.
    pub fn next_row(&mut self) -> Option<ProjRow> {
        if self.limit.is_some_and(|l| self.emitted >= l) {
            return None;
        }
        self.prime();
        let top = self.heap.pop()?;
        let s_idx = top.stream_idx;
        if let Some(next_r) = self.streams[s_idx].next_row() {
            self.heap.push(HeapItem {
                stream_idx: s_idx,
                row: next_r,
                spec: self.spec.clone(),
                cols: self.cols.clone(),
            });
        }
        self.emitted += 1;
        self.last_source = Some(s_idx);
        Some(top.row)
    }

    #[inline]
    pub const fn last_source(&self) -> Option<usize> {
        self.last_source
    }
}

/* ===================== Index-Only Sort (`sort_ios.{h,c}`) ===================== */

pub const SIFT_PROJ_VET_CACHE_SZ: usize = 64;

/// Checks whether a PostgreSQL type OID can be reconstructed directly from exact
/// projection cells without heap fetch (`sift_agg_sort_ios_type`).
#[inline]
pub const fn sort_ios_type_ok(typid: u32) -> bool {
    matches!(
        typid,
        16 | 17 | 20 | 21 | 23 | 25 | 700 | 701 | 1043 | 1082 | 1114 | 1184 | 1700 | 2950
    )
}

/// Checks whether a row can be reconstructed directly via index-only sort (every
/// requested column is exact, with no exception payload `xp` or wide-blob tag).
pub fn sort_ios_can_reconstruct(row: &ProjRow, read_leaves: &[i16]) -> bool {
    read_leaves.iter().all(|&leaf| {
        row.cells
            .get(leaf as usize)
            .is_some_and(|c| c.xp.is_none() && c.tag != sift_f2_l0::COLTAG_WIDE_BLOB)
    })
}

/// 64-entry direct-mapped vetted dirty-page tuple cache (`SiftProjVetCache`).
#[derive(Clone, Debug)]
pub struct SortIosVetCache {
    entries: Vec<Option<(u64, ProjRow)>>,
}

impl Default for SortIosVetCache {
    fn default() -> Self {
        Self::new()
    }
}

impl SortIosVetCache {
    pub fn new() -> Self {
        Self {
            entries: vec![None; SIFT_PROJ_VET_CACHE_SZ],
        }
    }

    #[inline]
    fn slot(tid: u64) -> usize {
        (tid as usize) & (SIFT_PROJ_VET_CACHE_SZ - 1)
    }

    pub fn put(&mut self, tid: u64, row: ProjRow) {
        let s = Self::slot(tid);
        self.entries[s] = Some((tid, row));
    }

    pub fn take(&mut self, tid: u64) -> Option<ProjRow> {
        let s = Self::slot(tid);
        match &self.entries[s] {
            Some((k, _)) if *k == tid => self.entries[s].take().map(|(_, r)| r),
            _ => None,
        }
    }
}
