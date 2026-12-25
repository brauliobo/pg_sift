//! Scans, bounded `GCache` (granules, 256-row frames, `RPK2` blocks), lazy
//! `F2TupleSlot`, scan pruning, parallel coordination, and planner cost hook
//! (`src/table/f2/{scan*,fetch,sample,gcache,slot,cost_hook}.*`).

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use sift_f2_l0::{Cell, RowBuf, tid_block};
use sift_f2_manifest::ColDeltaPatch;
use sift_f2_part::{SiftZone, ZoneVerdict, zone_verdict};
use sift_granule::{ColDef, ColPred};
use sift_host::SiftError;
use sift_shm::RelFileLocator;

use crate::col_delta::ColDeltaScanOverlay;
use crate::ddl::F2ColMap;
use crate::row::{RowPackBlock, RowPackCell, RowPackRow};

/// Granules per parallel scan unit (`SIFT_TBL_SCAN_UNIT_GRANULES`).
pub const SIFT_TBL_SCAN_UNIT_GRANULES: usize = 16;

// ---------------------------------------------------------------------------
// Bounded GCache: Granules, 256-row Frames, and Decompressed RPK2 Blocks
// ---------------------------------------------------------------------------

#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
struct GranuleCacheKey {
    locator: RelFileLocator,
    part_gen: u64,
    granule_id: u32,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
struct FrameCacheKey {
    locator: RelFileLocator,
    part_gen: u64,
    granule_id: u32,
    phys_col: u16,
    frame_idx: u16,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
struct RowPackCacheKey {
    locator: RelFileLocator,
    part_gen: u64,
    blk_idx: u32,
}

/// Cached decoded 256-row frame payload (`SiftF2Frame`).
#[derive(Clone, Debug, PartialEq)]
pub enum CachedFrame {
    Str(Vec<Option<Vec<u8>>>),
    F8(Vec<Option<f64>>),
}

/// Bounded backend point-lookup cache (`src/table/f2/gcache.{h,c}`).
///
/// Caches immutable decoded granules, 256-row frames, and decompressed `RPK2`
/// blocks under explicit capacity limits; snapshot-dependent state (column deltas,
/// pending deletes) is never stored here.
#[derive(Debug)]
pub struct GCache {
    max_granules: usize,
    max_frames: usize,
    max_rpack_blocks: usize,
    granules: HashMap<GranuleCacheKey, Arc<RowBuf>>,
    granule_lru: VecDeque<GranuleCacheKey>,
    frames: HashMap<FrameCacheKey, Arc<CachedFrame>>,
    frame_lru: VecDeque<FrameCacheKey>,
    rpacks: HashMap<RowPackCacheKey, Arc<RowPackBlock>>,
    rpack_lru: VecDeque<RowPackCacheKey>,
    pub granule_hits: u64,
    pub granule_misses: u64,
    pub rpack_hits: u64,
    pub rpack_misses: u64,
}

impl Default for GCache {
    fn default() -> Self {
        Self::new(64, 256, 128)
    }
}

impl GCache {
    pub fn new(max_granules: usize, max_frames: usize, max_rpack_blocks: usize) -> Self {
        Self {
            max_granules: max_granules.max(1),
            max_frames: max_frames.max(1),
            max_rpack_blocks: max_rpack_blocks.max(1),
            granules: HashMap::new(),
            granule_lru: VecDeque::new(),
            frames: HashMap::new(),
            frame_lru: VecDeque::new(),
            rpacks: HashMap::new(),
            rpack_lru: VecDeque::new(),
            granule_hits: 0,
            granule_misses: 0,
            rpack_hits: 0,
            rpack_misses: 0,
        }
    }

    pub fn get_granule(
        &mut self,
        locator: RelFileLocator,
        part_gen: u64,
        granule_id: u32,
    ) -> Option<Arc<RowBuf>> {
        let key = GranuleCacheKey {
            locator,
            part_gen,
            granule_id,
        };
        if let Some(g) = self.granules.get(&key).cloned() {
            self.granule_hits += 1;
            touch(&mut self.granule_lru, key);
            Some(g)
        } else {
            self.granule_misses += 1;
            None
        }
    }

    pub fn put_granule(
        &mut self,
        locator: RelFileLocator,
        part_gen: u64,
        granule_id: u32,
        rb: Arc<RowBuf>,
    ) {
        let key = GranuleCacheKey {
            locator,
            part_gen,
            granule_id,
        };
        insert_lru(
            &mut self.granules,
            &mut self.granule_lru,
            self.max_granules,
            key,
            rb,
        );
    }

    pub fn get_frame(
        &mut self,
        locator: RelFileLocator,
        part_gen: u64,
        granule_id: u32,
        phys_col: u16,
        frame_idx: u16,
    ) -> Option<Arc<CachedFrame>> {
        let key = FrameCacheKey {
            locator,
            part_gen,
            granule_id,
            phys_col,
            frame_idx,
        };
        let v = self.frames.get(&key).cloned()?;
        touch(&mut self.frame_lru, key);
        Some(v)
    }

    pub fn put_frame(
        &mut self,
        locator: RelFileLocator,
        part_gen: u64,
        granule_id: u32,
        phys_col: u16,
        frame_idx: u16,
        frame: Arc<CachedFrame>,
    ) {
        let key = FrameCacheKey {
            locator,
            part_gen,
            granule_id,
            phys_col,
            frame_idx,
        };
        insert_lru(
            &mut self.frames,
            &mut self.frame_lru,
            self.max_frames,
            key,
            frame,
        );
    }

    pub fn get_row_pack_block(
        &mut self,
        locator: RelFileLocator,
        part_gen: u64,
        blk_idx: u32,
    ) -> Option<Arc<RowPackBlock>> {
        let key = RowPackCacheKey {
            locator,
            part_gen,
            blk_idx,
        };
        if let Some(b) = self.rpacks.get(&key).cloned() {
            self.rpack_hits += 1;
            touch(&mut self.rpack_lru, key);
            Some(b)
        } else {
            self.rpack_misses += 1;
            None
        }
    }

    pub fn put_row_pack_block(
        &mut self,
        locator: RelFileLocator,
        part_gen: u64,
        blk_idx: u32,
        blk: Arc<RowPackBlock>,
    ) {
        let key = RowPackCacheKey {
            locator,
            part_gen,
            blk_idx,
        };
        insert_lru(
            &mut self.rpacks,
            &mut self.rpack_lru,
            self.max_rpack_blocks,
            key,
            blk,
        );
    }

    /// Drops every cached entry for `locator` (`sift_f2_gcache_forget` on TRUNCATE).
    pub fn forget(&mut self, locator: RelFileLocator) {
        self.granules.retain(|k, _| k.locator != locator);
        self.granule_lru.retain(|k| k.locator != locator);
        self.frames.retain(|k, _| k.locator != locator);
        self.frame_lru.retain(|k| k.locator != locator);
        self.rpacks.retain(|k, _| k.locator != locator);
        self.rpack_lru.retain(|k| k.locator != locator);
    }
}

fn touch<K: Copy + Eq>(lru: &mut VecDeque<K>, key: K) {
    lru.retain(|&k| k != key);
    lru.push_back(key);
}

pub(crate) fn insert_lru<K: Copy + Eq + core::hash::Hash, V>(
    map: &mut HashMap<K, V>,
    lru: &mut VecDeque<K>,
    cap: usize,
    key: K,
    val: V,
) {
    if !map.contains_key(&key) {
        while map.len() >= cap {
            if let Some(old) = lru.pop_front() {
                map.remove(&old);
            } else {
                break;
            }
        }
    }
    map.insert(key, val);
    touch(lru, key);
}

// ---------------------------------------------------------------------------
// Lazy F2TupleSlot (`src/table/f2/slot.{h,c}`)
// ---------------------------------------------------------------------------

/// Backing source for lazy attribute materialization in [`F2TupleSlot`].
#[derive(Clone, Debug)]
pub enum SlotSource {
    Empty,
    Materialized,
    RowBuf {
        rb: Arc<RowBuf>,
        row_idx: usize,
    },
    RowPack {
        row: RowPackRow,
        fallback_rb: Option<(Arc<RowBuf>, usize)>,
    },
}

/// Lazy PostgreSQL-compatible tuple slot (`SiftF2Slot`).
///
/// Mirrors `tts_values` / `tts_isnull` / `tts_nvalid` / `tts_tid`, materializing
/// attributes lazily on `get_some_attrs(up_to)` while applying online schema
/// mapping ([`F2ColMap`]) and column-delta overlays ([`ColDeltaScanOverlay`]).
#[derive(Clone, Debug)]
pub struct F2TupleSlot {
    pub ncols: usize,
    pub tid: u64,
    pub nvalid: usize,
    pub values: Vec<Cell>,
    pub isnull: Vec<bool>,
    pub materialized: Vec<bool>,
    pub source: SlotSource,
    pub granule_id: u32,
    pub row_ordinal: u16,
    pub attnums: Vec<i16>,
    pub col_map: Option<F2ColMap>,
    pub delta_patches: HashMap<i16, ColDeltaPatch>,
}

impl F2TupleSlot {
    pub fn new(attnums: Vec<i16>) -> Self {
        let ncols = attnums.len();
        Self {
            ncols,
            tid: 0,
            nvalid: 0,
            values: vec![Cell::null(); ncols],
            isnull: vec![true; ncols],
            materialized: vec![false; ncols],
            source: SlotSource::Empty,
            granule_id: 0,
            row_ordinal: 0,
            attnums,
            col_map: None,
            delta_patches: HashMap::new(),
        }
    }

    pub fn clear(&mut self) {
        self.tid = 0;
        self.nvalid = 0;
        for i in 0..self.ncols {
            self.values[i] = Cell::null();
            self.isnull[i] = true;
            self.materialized[i] = false;
        }
        self.source = SlotSource::Empty;
        self.col_map = None;
        self.delta_patches.clear();
    }

    fn bind_source(
        &mut self,
        tid: u64,
        granule_id: u32,
        row_ordinal: u16,
        col_map: Option<F2ColMap>,
        source: SlotSource,
        overlay: Option<&ColDeltaScanOverlay>,
    ) {
        self.clear();
        self.tid = tid;
        self.granule_id = granule_id;
        self.row_ordinal = row_ordinal;
        self.col_map = col_map;
        self.source = source;
        if let Some(ov) = overlay {
            for &att in &self.attnums {
                if let Some(p) = ov.patch_for(granule_id, att, row_ordinal) {
                    self.delta_patches.insert(att, p.clone());
                }
            }
        }
    }

    /// Binds this slot lazily to a `RowBuf` row without decoding any columns yet.
    pub fn bind_rowbuf(
        &mut self,
        tid: u64,
        granule_id: u32,
        row_ordinal: u16,
        rb: Arc<RowBuf>,
        row_idx: usize,
        col_map: Option<F2ColMap>,
        overlay: Option<&ColDeltaScanOverlay>,
    ) {
        self.bind_source(
            tid,
            granule_id,
            row_ordinal,
            col_map,
            SlotSource::RowBuf { rb, row_idx },
            overlay,
        );
    }

    /// Binds this slot lazily to a fast-path `RPK2` [`RowPackRow`].
    pub fn bind_rowpack(
        &mut self,
        granule_id: u32,
        row_ordinal: u16,
        row: RowPackRow,
        fallback_rb: Option<(Arc<RowBuf>, usize)>,
        col_map: Option<F2ColMap>,
        overlay: Option<&ColDeltaScanOverlay>,
    ) {
        let tid = row.tid;
        self.bind_source(
            tid,
            granule_id,
            row_ordinal,
            col_map,
            SlotSource::RowPack { row, fallback_rb },
            overlay,
        );
    }

    /// Populates a stub slot for a staged insert (`sift_tbl_f2_staged_stub`).
    pub fn set_staged_stub(&mut self, tid: u64) {
        self.clear();
        self.tid = tid;
        self.nvalid = self.ncols;
        self.materialized.fill(true);
        self.source = SlotSource::Materialized;
    }

    /// Lazily materializes attributes `0..natts` (`getsomeattrs`).
    pub fn get_some_attrs(&mut self, natts: usize) -> Result<(), SiftError> {
        let limit = natts.min(self.ncols);
        for leaf in 0..limit {
            if self.materialized[leaf] {
                continue;
            }
            let cell = self.decode_leaf(leaf)?;
            self.isnull[leaf] = cell.isnull;
            self.values[leaf] = cell;
            self.materialized[leaf] = true;
        }
        if limit > self.nvalid {
            self.nvalid = limit;
        }
        Ok(())
    }

    /// Materializes every attribute and drops the backing reference (`materialize`).
    pub fn materialize(&mut self) -> Result<&[Cell], SiftError> {
        self.get_some_attrs(self.ncols)?;
        self.source = SlotSource::Materialized;
        Ok(&self.values)
    }

    /// Reads attribute `leaf` lazily, materializing on miss.
    pub fn get_attr(&mut self, leaf: usize) -> Result<&Cell, SiftError> {
        if leaf >= self.ncols {
            return Err(crate::invalid(format!("slot attr {leaf} out of range")));
        }
        if !self.materialized[leaf] {
            let cell = self.decode_leaf(leaf)?;
            self.isnull[leaf] = cell.isnull;
            self.values[leaf] = cell;
            self.materialized[leaf] = true;
        }
        Ok(&self.values[leaf])
    }

    fn decode_leaf(&self, leaf: usize) -> Result<Cell, SiftError> {
        let attnum = self.attnums[leaf];
        if let Some(patch) = self.delta_patches.get(&attnum) {
            return Ok(patch_to_cell(patch));
        }

        let phys_col = match &self.col_map {
            Some(map) => {
                let p = map.phys_col[leaf];
                if p < 0 {
                    return map.map_cell(leaf, None);
                }
                p as usize
            }
            None => leaf,
        };

        let raw_cell = match &self.source {
            SlotSource::Empty | SlotSource::Materialized => Cell::null(),
            SlotSource::RowBuf { rb, row_idx } => rb
                .cols
                .get(phys_col)
                .map_or_else(Cell::null, |c| c.cell(*row_idx)),
            SlotSource::RowPack { row, fallback_rb } => match row.cell(phys_col)? {
                RowPackCell::Null => Cell::null(),
                RowPackCell::Value(c) => c,
                RowPackCell::External => match fallback_rb {
                    Some((rb, ridx)) => rb
                        .cols
                        .get(phys_col)
                        .map_or_else(Cell::null, |c| c.cell(*ridx)),
                    None => {
                        return Err(crate::corrupt_data(
                            "RPK2 external cell without SEC_GRANULES fallback",
                        ));
                    }
                },
            },
        };

        match &self.col_map {
            Some(map) => map.map_cell(leaf, Some(&raw_cell)),
            None => Ok(raw_cell),
        }
    }
}

fn patch_to_cell(patch: &ColDeltaPatch) -> Cell {
    match &patch.value {
        sift_f2_manifest::ColDeltaValue::Null => Cell::null_tagged(patch.tag, None),
        sift_f2_manifest::ColDeltaValue::Int(v) => {
            let mut c = Cell::int(*v);
            c.tag = patch.tag;
            c
        }
        sift_f2_manifest::ColDeltaValue::Float(f) => {
            let mut c = Cell::f8(*f);
            c.tag = patch.tag;
            c
        }
        sift_f2_manifest::ColDeltaValue::Bytes(b) => {
            let mut c = Cell::bytes(b.clone());
            c.tag = patch.tag;
            c
        }
    }
}

// ---------------------------------------------------------------------------
// Scan Modes, Pruning, Parallel Coordination & Planner Cost Hook
// ---------------------------------------------------------------------------

/// Format 2 table scan mode (`scan.c`, `scan_parallel.c`, `sample.c`).
#[derive(Clone, Debug, PartialEq)]
pub enum ScanMode {
    Sequential,
    Parallel,
    TidRange { min_tid: u64, max_tid: u64 },
    Bitmap { vblocks: Vec<u32> },
    TableSample { seed: u64, sample_pct: f64 },
}

/// Predicate pushdown filter evaluated against granule zone maps (`scan_prune.c`).
#[derive(Clone, Debug)]
pub struct ScanPrunePred {
    pub col_idx: usize,
    pub col_def: ColDef,
    pub pred: ColPred,
}

/// Evaluates whether a granule with `zones` and `[tid_min, tid_max]` can be pruned.
pub fn prune_granule(
    mode: &ScanMode,
    tid_min: u64,
    tid_max: u64,
    nrows: u32,
    zones: &[SiftZone],
    preds: &[ScanPrunePred],
) -> bool {
    match mode {
        ScanMode::TidRange { min_tid, max_tid } => {
            if tid_max < *min_tid || tid_min > *max_tid {
                return true;
            }
        }
        ScanMode::Bitmap { vblocks } => {
            let lo_vb = tid_block(tid_min);
            let hi_vb = tid_block(tid_max);
            if !vblocks.iter().any(|&vb| vb >= lo_vb && vb <= hi_vb) {
                return true;
            }
        }
        ScanMode::Sequential | ScanMode::Parallel | ScanMode::TableSample { .. } => {}
    }

    for p in preds {
        if let Some(z) = zones.get(p.col_idx)
            && zone_verdict(&p.col_def, &p.pred, z, nrows, false) == ZoneVerdict::AllSkip
        {
            return true;
        }
    }
    false
}

/// Deterministic `TABLESAMPLE` row selector (`sample.c`).
#[inline]
pub fn sample_accepts(seed: u64, tid: u64, sample_pct: f64) -> bool {
    if sample_pct <= 0.0 {
        return false;
    }
    if sample_pct >= 100.0 {
        return true;
    }
    let h = sift_shm::fmix64(seed ^ tid);
    let frac = (h as f64) / (u64::MAX as f64);
    frac * 100.0 < sample_pct
}

/// Shared atomic parallel scan coordinator (`scan_parallel.c`).
#[derive(Debug)]
pub struct ParallelScanCoord {
    next_unit: AtomicUsize,
    total_units: usize,
}

impl ParallelScanCoord {
    pub fn new(total_units: usize) -> Self {
        Self {
            next_unit: AtomicUsize::new(0),
            total_units,
        }
    }

    /// Atomically claims the next granule/part work unit, or `None` when exhausted.
    pub fn claim_next(&self) -> Option<usize> {
        let cur = self.next_unit.fetch_add(1, Ordering::AcqRel);
        (cur < self.total_units).then_some(cur)
    }

    /// Reinitializes the parallel scan for rescan (`parallelscan_reinitialize`).
    pub fn reinitialize(&self) {
        self.next_unit.store(0, Ordering::Release);
    }
}

/// Planner cost estimate returned by [`estimate_table_cost`] (`cost_hook.c`).
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct TableCostEstimate {
    pub startup_cost: f64,
    pub total_cost: f64,
    pub estimated_pages: u32,
    pub estimated_tuples: f64,
    pub all_visible_frac: f64,
}

/// Planner cost hook (`table/f2/cost_hook.c` + `relation_estimate_size`).
#[allow(clippy::too_many_arguments)]
pub fn estimate_table_cost(
    total_pages: u32,
    live_tuples: f64,
    n_projected_cols: usize,
    total_cols: usize,
    all_visible_frac: f64,
    has_row_pack: bool,
    is_point_fetch: bool,
) -> TableCostEstimate {
    let col_ratio = if total_cols == 0 {
        1.0
    } else {
        (n_projected_cols.max(1) as f64 / total_cols as f64).min(1.0)
    };
    let seq_page_cost = 1.0_f64;
    let cpu_tuple_cost = 0.01_f64;

    let total_cost = if is_point_fetch {
        // RPK2 point fetch touches 1 compressed 64-row block (~0.35 page equivalent) vs one chunk per projected column.
        let io_cost = if has_row_pack {
            0.35
        } else {
            (n_projected_cols.max(1) as f64) * seq_page_cost
        };
        io_cost + cpu_tuple_cost
    } else {
        (f64::from(total_pages) * col_ratio * seq_page_cost) + live_tuples * cpu_tuple_cost
    };

    TableCostEstimate {
        startup_cost: 0.0,
        total_cost,
        estimated_pages: total_pages.max(1),
        estimated_tuples: live_tuples,
        all_visible_frac: all_visible_frac.clamp(0.0, 1.0),
    }
}

const SIFT_TBL_F2_FETCH_ROW_US: f64 = 40.0;
const SIFT_TBL_F2_FETCH_ATTR_US: f64 = 6.0;

/// Computes the F2 index fetch cost for an `IndexPath` (`cost_hook.c`).
pub fn tbl_f2_fetch_cost(
    is_index_only: bool,
    nrows: f64,
    nattrs: i32,
    bounded_key_follows_storage: bool,
    cost_unit_us: f64,
) -> f64 {
    if is_index_only {
        return 0.0;
    }
    let attrs = nattrs.max(1) as f64;
    let cell_us = attrs * SIFT_TBL_F2_FETCH_ATTR_US;
    if nrows > 1.0 && cell_us < SIFT_TBL_F2_FETCH_ROW_US && bounded_key_follows_storage {
        let blocks = 1.0 + (nrows - 1.0) / (crate::am::SIFT_TBL_ROWS_PER_VBLOCK as f64);
        return (blocks * SIFT_TBL_F2_FETCH_ROW_US + (nrows - blocks) * cell_us) / cost_unit_us;
    }
    nrows * SIFT_TBL_F2_FETCH_ROW_US / cost_unit_us
}
