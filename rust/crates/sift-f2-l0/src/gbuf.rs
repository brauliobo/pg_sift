//! Safe `PartPin` cache and `GranuleBuf` pin/slice buffer (`src/col/f2/gbuf/*`).
//!
//! Replaces C's manual refcounting, `dlist` hold slots, and `MemoryContext` callbacks
//! with `Arc<PartPin>` and owned/lazy chunk slices so UAFs across subtransactions or
//! rescans are impossible by construction.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use sift_granule::{ColKind, GranuleDesc, GranuleView};
use sift_host::{Host, SiftError};

use crate::rowbuf::{Cell, PartSpec, RowBuf, split_str_cells};
use crate::wire::INVALID_BLOCK_NO;

/// Point-read threshold after which a lazy granule promotes a column to full decode
/// (`SIFT_F2_POINT_READS`).
pub const SIFT_F2_POINT_READS: u16 = 64;

/// Cached per-part metadata pin shared across scans and lookups (`SiftF2PartPin`).
#[derive(Clone, Debug)]
pub struct PartPin {
    pub part_id: u32,
    pub part_gen: u64,
    pub ngranules: u32,
    pub tid_min: u64,
    pub tid_max: u64,
    pub dv_blk: u32,
    pub dv_gen: u64,
    pub dv_len: u32,
    /// Optional cached DV v2 dirty-granule coverage bitmap for O(1) negative probes.
    pub dv_cov_bits: Option<Vec<u64>>,
    pub gdir: Vec<GranuleDesc>,
    pub stale: bool,
}

impl PartPin {
    pub fn new(part_id: u32, part_gen: u64, gdir: Vec<GranuleDesc>) -> Self {
        let mut tid_min = u64::MAX;
        let mut tid_max = 0u64;
        for g in &gdir {
            if g.nrows > 0 {
                tid_min = tid_min.min(g.tid_min);
                tid_max = tid_max.max(g.tid_max);
            }
        }
        Self {
            part_id,
            part_gen,
            ngranules: gdir.len() as u32,
            tid_min,
            tid_max,
            dv_blk: INVALID_BLOCK_NO,
            dv_gen: 0,
            dv_len: 0,
            dv_cov_bits: None,
            gdir,
            stale: false,
        }
    }

    /// O(1) negative granule check using cached DV v2 coverage bitmap when available.
    #[inline]
    pub fn granule_may_be_dirty(&self, granule_id: u32) -> bool {
        let Some(bits) = &self.dv_cov_bits else {
            return self.dv_blk != INVALID_BLOCK_NO;
        };
        let word = (granule_id / 64) as usize;
        let bit = granule_id % 64;
        bits.get(word).is_some_and(|w| (w & (1u64 << bit)) != 0)
    }

    pub fn set_dv_coverage(&mut self, dv_blk: u32, dv_gen: u64, dv_len: u32, bits: Vec<u64>) {
        self.dv_blk = dv_blk;
        self.dv_gen = dv_gen;
        self.dv_len = dv_len;
        self.dv_cov_bits = Some(bits);
    }
}

/// Bounded LRU cache of `Arc<PartPin>` keyed by `(part_id, part_gen)`.
#[derive(Debug)]
pub struct PinCache {
    cap: usize,
    entries: HashMap<(u32, u64), Arc<PartPin>>,
    lru: VecDeque<(u32, u64)>,
}

impl PinCache {
    pub fn new(cap: usize) -> Self {
        Self {
            cap: cap.max(1),
            entries: HashMap::new(),
            lru: VecDeque::new(),
        }
    }

    pub fn get(&mut self, part_id: u32, part_gen: u64) -> Option<Arc<PartPin>> {
        let key = (part_id, part_gen);
        let pin = self.entries.get(&key).cloned()?;
        self.touch(key);
        Some(pin)
    }

    pub fn insert(&mut self, pin: Arc<PartPin>) -> Arc<PartPin> {
        let key = (pin.part_id, pin.part_gen);
        if let std::collections::hash_map::Entry::Occupied(mut e) = self.entries.entry(key) {
            e.insert(Arc::clone(&pin));
            self.touch(key);
            return pin;
        }
        while self.entries.len() >= self.cap {
            if let Some(oldest) = self.lru.pop_front() {
                self.entries.remove(&oldest);
            } else {
                break;
            }
        }
        self.entries.insert(key, Arc::clone(&pin));
        self.lru.push_back(key);
        pin
    }

    pub fn forget_all(&mut self) {
        self.entries.clear();
        self.lru.clear();
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn touch(&mut self, key: (u32, u64)) {
        if let Some(pos) = self.lru.iter().position(|&k| k == key) {
            self.lru.remove(pos);
        }
        self.lru.push_back(key);
    }
}

/// Decoded column cache held inside a `GranuleBuf`.
#[derive(Clone, Debug)]
enum DecodedCol {
    Int {
        vals: Vec<i64>,
        isnull: Vec<bool>,
        tags: Vec<u8>,
    },
    F8 {
        vals: Vec<f64>,
        isnull: Vec<bool>,
        tags: Vec<u8>,
    },
    Str {
        vals: Vec<Vec<u8>>,
        isnull: Vec<bool>,
        tags: Vec<u8>,
    },
}

/// Safe granule pin/slice buffer supporting eager, sliced, and lazy point-read modes
/// (`SiftF2GranuleBuf`).
#[derive(Clone, Debug)]
pub struct GranuleBuf {
    pub pin: Option<Arc<PartPin>>,
    pub granule_id: u32,
    pub nrows: u16,
    pub kinds: Vec<ColKind>,
    raw: Vec<u8>,
    tids: Vec<u64>,
    tids_sorted: bool,
    tid_index: Option<HashMap<u64, Vec<usize>>>,
    decoded: Vec<Option<DecodedCol>>,
    loaded_chunks: Vec<bool>,
    pub lazy: bool,
    pub point_reads: u16,
}

impl GranuleBuf {
    /// Opens a `GRN2` granule record in eager mode (all chunks resident in `raw`).
    pub fn load<H: Host>(
        pin: Option<Arc<PartPin>>,
        granule_id: u32,
        raw: Vec<u8>,
        kinds: Vec<ColKind>,
        host: &H,
    ) -> Result<Self, SiftError> {
        let view = GranuleView::open(&raw, None, None)?;
        let nrows = view.nrows() as u16;
        let tids = view.decode_tids(host)?;
        let tids_sorted = tids.windows(2).all(|w| w[0] <= w[1]);
        let ncols = kinds.len();
        Ok(Self {
            pin,
            granule_id,
            nrows,
            kinds,
            raw,
            tids,
            tids_sorted,
            tid_index: None,
            decoded: vec![None; ncols],
            loaded_chunks: vec![true; ncols + 1],
            lazy: false,
            point_reads: 0,
        })
    }

    /// Opens a `GRN2` granule in lazy/sliced mode where only header + `_tid` are loaded
    /// initially; columns are fetched on demand via `ensure_chunks` or `cell`.
    pub fn open_lazy<H: Host>(
        pin: Option<Arc<PartPin>>,
        granule_id: u32,
        raw: Vec<u8>,
        kinds: Vec<ColKind>,
        host: &H,
    ) -> Result<Self, SiftError> {
        let view = GranuleView::open(&raw, None, None)?;
        let nrows = view.nrows() as u16;
        let tids = view.decode_tids(host)?;
        let tids_sorted = tids.windows(2).all(|w| w[0] <= w[1]);
        let ncols = kinds.len();
        let mut loaded = vec![false; ncols + 1];
        loaded[0] = true;
        Ok(Self {
            pin,
            granule_id,
            nrows,
            kinds,
            raw,
            tids,
            tids_sorted,
            tid_index: None,
            decoded: vec![None; ncols],
            loaded_chunks: loaded,
            lazy: true,
            point_reads: 0,
        })
    }

    /// Constructs a single-row in-memory `GranuleBuf` directly from a `RowBuf` row
    /// (`sift_f2_gbuf_single_row`).
    pub fn single_row<H: Host>(
        rb: &RowBuf,
        spec: &PartSpec,
        row: usize,
        host: &H,
    ) -> Result<Self, SiftError> {
        let (bytes, _desc) =
            rb.encode_granule_slice(spec, row, row + 1, sift_granule::CompressTier::HotL0, host)?;
        Self::load(None, 0, bytes, spec.kinds.clone(), host)
    }

    #[inline]
    pub fn tids(&self) -> &[u64] {
        &self.tids
    }

    /// Ensures the requested physical column chunks (`0`-based column indices) are loaded
    /// and returns the total chunk byte lengths touched.
    pub fn ensure_chunks(&mut self, cols: &[usize]) -> Result<u64, SiftError> {
        let view = GranuleView::open(&self.raw, None, None)?;
        let mut bytes = 0u64;
        for &c in cols {
            let chunk_idx = c + 1;
            if chunk_idx >= self.loaded_chunks.len() {
                return Err(SiftError::InvalidParam {
                    msg: format!("column {c} out of range for granule"),
                });
            }
            if !self.loaded_chunks[chunk_idx] {
                if let Ok(cref) = view.chunk_ref(chunk_idx) {
                    bytes += u64::from(cref.len);
                }
                self.loaded_chunks[chunk_idx] = true;
            }
        }
        Ok(bytes)
    }

    /// Finds the first row index matching `tid`, or `None` (`sift_f2_gbuf_row_of`).
    pub fn row_of(&mut self, tid: u64) -> Option<usize> {
        self.row_next(tid, None)
    }

    /// Finds the next row matching `tid` strictly after `after` (`sift_f2_gbuf_row_next`).
    pub fn row_next(&mut self, tid: u64, after: Option<usize>) -> Option<usize> {
        let start = after.map_or(0, |a| a + 1);
        if start >= self.tids.len() {
            return None;
        }
        if self.tids_sorted {
            let idx = self.tids[start..].partition_point(|&t| t < tid);
            let pos = start + idx;
            return (pos < self.tids.len() && self.tids[pos] == tid).then_some(pos);
        }
        if self.tid_index.is_none() {
            let mut map: HashMap<u64, Vec<usize>> = HashMap::with_capacity(self.tids.len());
            for (i, &t) in self.tids.iter().enumerate() {
                map.entry(t).or_default().push(i);
            }
            self.tid_index = Some(map);
        }
        self.tid_index
            .as_ref()?
            .get(&tid)?
            .iter()
            .copied()
            .find(|&pos| pos >= start)
    }

    /// Decodes column `col` in full and caches it (`sift_f2_gbuf_decode`).
    pub fn decode_col<H: Host>(&mut self, col: usize, host: &H) -> Result<(), SiftError> {
        if col >= self.kinds.len() {
            return Err(SiftError::InvalidParam {
                msg: format!("column {col} out of range"),
            });
        }
        if self.decoded[col].is_some() {
            return Ok(());
        }
        let view = GranuleView::open(&self.raw, None, None)?;
        let n = usize::from(self.nrows);
        let tags = vec![0u8; n];
        let dec = match self.kinds[col] {
            ColKind::Int => {
                let (vals, isnull) = view.decode_ints(col, host)?;
                DecodedCol::Int { vals, isnull, tags }
            }
            ColKind::F8 => {
                let (vals, isnull) = view.decode_f8(col, host)?;
                DecodedCol::F8 { vals, isnull, tags }
            }
            ColKind::Str => {
                let (vals, isnull) = split_str_cells(view.decode_strs(col, host)?);
                DecodedCol::Str { vals, isnull, tags }
            }
        };
        self.loaded_chunks[col + 1] = true;
        self.decoded[col] = Some(dec);
        Ok(())
    }

    /// Reads one cell `(col, row)`, promoting a lazy granule to full-column decode
    /// once `point_reads >= SIFT_F2_POINT_READS` (`sift_f2_gbuf_cell`).
    ///
    /// Returns `(cell, decoded_full_column)`.
    pub fn cell<H: Host>(
        &mut self,
        col: usize,
        row: u16,
        host: &H,
    ) -> Result<(Cell, bool), SiftError> {
        let r = usize::from(row);
        if r >= usize::from(self.nrows) {
            return Err(SiftError::InvalidParam {
                msg: format!("row {row} out of range (nrows={})", self.nrows),
            });
        }
        if self.decoded[col].is_some() {
            return Ok((self.read_decoded_cell(col, r), true));
        }
        if self.lazy && self.point_reads < SIFT_F2_POINT_READS {
            self.point_reads = self.point_reads.saturating_add(1);
            self.ensure_chunks(&[col])?;
            let view = GranuleView::open(&self.raw, None, None)?;
            fn point_cell<T: Copy>((vals, isnull): (Vec<T>, Vec<bool>), f: fn(T) -> Cell) -> Cell {
                if isnull[0] { Cell::null() } else { f(vals[0]) }
            }
            let cell = match self.kinds[col] {
                ColKind::Int => point_cell(view.point_ints(col, &[row], host)?, Cell::int),
                ColKind::F8 => point_cell(view.point_f8(col, &[row], host)?, Cell::f8),
                ColKind::Str => view
                    .decode_strs_range(col, r, r + 1, host)?
                    .into_iter()
                    .next()
                    .and_then(|c| c.bytes)
                    .map_or_else(Cell::null, Cell::bytes),
            };
            return Ok((cell, false));
        }
        self.decode_col(col, host)?;
        Ok((self.read_decoded_cell(col, r), true))
    }

    fn read_decoded_cell(&self, col: usize, r: usize) -> Cell {
        let Some(dec) = self.decoded[col].as_ref() else {
            return Cell::null();
        };
        let mut cell = Cell::default();
        match dec {
            DecodedCol::Int { vals, isnull, tags } => {
                (cell.isnull, cell.tag, cell.i) = (isnull[r], tags[r], vals[r]);
            }
            DecodedCol::F8 { vals, isnull, tags } => {
                (cell.isnull, cell.tag, cell.f) = (isnull[r], tags[r], vals[r]);
            }
            DecodedCol::Str { vals, isnull, tags } => {
                (cell.isnull, cell.tag, cell.s) = (isnull[r], tags[r], vals[r].clone());
            }
        }
        cell
    }

    /// Approximate resident byte footprint for cache accounting (`sift_f2_gbuf_bytes`).
    pub fn approx_bytes(&self) -> usize {
        let mut total = self.raw.len() + self.tids.len() * 8;
        for col in self.decoded.iter().flatten() {
            match col {
                DecodedCol::Int { vals, .. } => total += vals.len() * 10,
                DecodedCol::F8 { vals, .. } => total += vals.len() * 10,
                DecodedCol::Str { vals, .. } => {
                    total += vals.iter().map(|s| s.len() + 26).sum::<usize>();
                }
            }
        }
        total
    }
}
