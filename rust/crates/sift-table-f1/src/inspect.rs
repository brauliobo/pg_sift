#![forbid(unsafe_code)]

//! Format 1 `sift_table` planner cost model and diagnostic inspection views.
//!
//! Mirrors `src/table/f1/{cost.c, cost.h, funcs.c}`.

use sift_abi::SIFT_RS_BLCKSZ;
use sift_col_api::{ColSchema, ColStore};
use sift_f1_store::enc::SIFT_COL_FORMAT_VERS;
use sift_f1_store::freelist::{FreeStats, freelist_stats, walk_freelist};
use sift_f1_store::live::live1_bits;
use sift_f1_store::seg::F1SegmentReader;
use sift_f1_store::store::read_dir;
use sift_f1_store::wire::{
    MAX_HEAP_TUPLES_PER_PAGE, SIFT_SEG_VERS, SIFT_TBL_SEG_TOMB, SIFT_TBL_SEG_WBUF, SiftSegEntry,
    SiftSegKind,
};
use sift_host::{Host, RelHandle, SiftError};

use crate::options::{F1KeyState, F1OptId, F1TableOptions, compute_key_state};

/// Exact Format 1 table planner cost constants (`src/table/f1/cost.c`, in microseconds).
pub const SIFT_TBL_F1_BUILD_US: f64 = 0.15;
pub const SIFT_TBL_F1_BLOCK_US: f64 = 4.0;
pub const SIFT_TBL_F1_FETCH_US: f64 = 1.2;
pub const SIFT_TBL_F1_FETCH_NEXT_US: f64 = 0.5;
pub const SIFT_TBL_F1_VISIT_US: f64 = 1.2;
pub const SIFT_TBL_F1_SCAN_ROW_US: f64 = 0.3;
pub const SIFT_TBL_F1_NUMBER_US: f64 = 1.5;
pub const SIFT_TBL_F1_STRING_US: f64 = 0.2;
pub const SIFT_TBL_F1_UNIT_BLOCK_US: f64 = 22.0;
pub const SIFT_TBL_F1_UNIT_FETCH_US: f64 = 650.0;
/// Cost unit matching `SIFT_TBL_COST_UNIT_US` (10 us per PG cost unit).
pub const SIFT_TBL_COST_UNIT_US: f64 = 10.0;

/// Per-column metadata input for Format 1 planner cost estimation.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct F1CostCol {
    pub store: ColStore,
    /// Distinct value estimate (`None` = unknown -> assumes full window distinct).
    pub ndv: Option<f64>,
}

/// Format 1 planner cost model (`src/table/f1/cost.c`).
#[derive(Clone, Debug, PartialEq)]
pub struct F1CostModel {
    pub total_tuples: f64,
    pub all_visible_frac: f64,
    pub cols: Vec<F1CostCol>,
}

impl F1CostModel {
    fn window_distinct(&self, ndv: Option<f64>) -> f64 {
        let window = self
            .total_tuples
            .min(f64::from(MAX_HEAP_TUPLES_PER_PAGE))
            .max(1.0);
        let Some(nd) = ndv else {
            return window;
        };
        let nd = if nd < 0.0 {
            -nd * self.total_tuples
        } else {
            nd
        };
        if nd <= 1.0 {
            1.0
        } else {
            nd * (1.0 - (1.0 - 1.0 / nd).powf(window))
        }
    }

    fn vector_price(&self, last_col: usize) -> (f64, f64) {
        let mut block_us = 0.0;
        let mut fetch_us = 0.0;
        for c in self.cols.iter().take(last_col.min(self.cols.len())) {
            match c.store {
                ColStore::Int | ColStore::F4 | ColStore::F8 => {
                    block_us += SIFT_TBL_F1_NUMBER_US;
                    fetch_us += SIFT_TBL_F1_NUMBER_US;
                }
                ColStore::Str => {
                    let s = SIFT_TBL_F1_STRING_US * self.window_distinct(c.ndv);
                    block_us += s;
                    fetch_us += s;
                }
                ColStore::Var => {
                    block_us += SIFT_TBL_F1_UNIT_BLOCK_US;
                    fetch_us += SIFT_TBL_F1_UNIT_FETCH_US;
                }
            }
        }
        (block_us, fetch_us)
    }

    fn touched_blocks(&self, rows: f64) -> f64 {
        let blocks = (self.total_tuples / f64::from(MAX_HEAP_TUPLES_PER_PAGE))
            .ceil()
            .max(1.0);
        blocks * (1.0 - (1.0 - 1.0 / blocks).powf(rows))
    }

    /// Extra row-building cost added to a sequential scan (`seq_scan`).
    pub fn seq_scan_extra_cost(&self, worker_share: f64) -> f64 {
        self.total_tuples * worker_share.clamp(0.0, 1.0) * SIFT_TBL_F1_SCAN_ROW_US
            / SIFT_TBL_COST_UNIT_US
    }

    /// Index scan heap-fetch cost (`index_scan_price`).
    pub fn index_scan_cost(&self, rows: f64, correlation: f64, last_col: usize) -> f64 {
        let ordered = (correlation * correlation).clamp(0.0, 1.0);
        let (block_us, fetch_us) = self.vector_price(last_col);
        (rows
            * (SIFT_TBL_F1_BUILD_US
                + ordered * SIFT_TBL_F1_FETCH_NEXT_US
                + (1.0 - ordered) * (SIFT_TBL_F1_FETCH_US + fetch_us))
            + ordered * self.touched_blocks(rows) * block_us)
            / SIFT_TBL_COST_UNIT_US
    }

    /// Index-only scan visibility-visit cost (`index_scan_price` for `T_IndexOnlyScan`).
    pub fn index_only_scan_cost(&self, rows: f64) -> f64 {
        rows * (1.0 - self.all_visible_frac.clamp(0.0, 1.0)) * SIFT_TBL_F1_VISIT_US
            / SIFT_TBL_COST_UNIT_US
    }

    /// Bitmap heap scan cost (`bitmap_price`).
    pub fn bitmap_scan_cost(&self, rows: f64, last_col: usize) -> f64 {
        let (block_us, _) = self.vector_price(last_col);
        (self.touched_blocks(rows) * (SIFT_TBL_F1_BLOCK_US + block_us)
            + rows * SIFT_TBL_F1_BUILD_US)
            / SIFT_TBL_COST_UNIT_US
    }
}

/// One row of `sift.table_segments(table)` (`funcs.c`).
#[derive(Clone, Debug, PartialEq)]
pub struct F1SegmentInfo {
    pub generation: u64,
    pub kind_label: &'static str,
    pub nrows: Option<u64>,
    pub bytes: Option<u64>,
    pub sb_lo: Option<u32>,
    pub sb_hi: Option<u32>,
    pub nunits: Option<u32>,
    pub dead_rows: Option<u64>,
    pub format: Option<u8>,
    pub unfrozen: Option<bool>,
}

/// Summary row of `sift.table_space(table)` (`funcs.c`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct F1SpaceInfo {
    pub high_water: u32,
    pub free: FreeStats,
    pub next_vblock: u64,
    pub vblocks_remaining: u64,
}

/// Summary row of `sift.table_layouts(table)` (`funcs.c`).
#[derive(Clone, Debug, PartialEq)]
pub struct F1LayoutInfo {
    pub role: &'static str,
    pub order: String,
    pub key_state: F1KeyState,
    pub needs_rewrite: bool,
}

/// Returns whether a directory entry holds unfrozen rows (`sift_tbl_seg_unfrozen`).
#[inline]
pub const fn seg_is_unfrozen(e: &SiftSegEntry) -> bool {
    e.kind == SiftSegKind::Immutable as u8
        && ((e.flags & SIFT_SEG_VERS) != 0 || (e.format < SIFT_COL_FORMAT_VERS && e.reserved != 0))
}

/// Inspects all segments of an F1 `sift_table` (`sift.table_segments`).
pub fn inspect_segments<H: Host>(
    host: &H,
    rel: RelHandle,
) -> Result<Vec<F1SegmentInfo>, SiftError> {
    let dir = read_dir(host, rel, None)?;
    let mut out = Vec::with_capacity(dir.segs.len());
    for e in &dir.segs {
        match e.seg_kind() {
            Some(SiftSegKind::Immutable) => {
                let reader = F1SegmentReader::open(host, rel, *e)?;
                let mut live = 0u64;
                for r in &reader.sbdir {
                    let bm = live1_bits(host, rel, &reader.live, r.rank_base, r.nrows)?;
                    live += bm.iter().map(|w| u64::from(w.count_ones())).sum::<u64>();
                }
                out.push(F1SegmentInfo {
                    generation: e.generation,
                    kind_label: "columns",
                    nrows: Some(e.ndocs),
                    bytes: Some(e.bytes),
                    sb_lo: Some(e.sb_lo),
                    sb_hi: Some(e.sb_hi),
                    nunits: Some(reader.sbdir.len() as u32),
                    dead_rows: Some(e.ndocs.saturating_sub(live)),
                    format: Some(e.format),
                    unfrozen: Some(seg_is_unfrozen(e)),
                });
            }
            Some(SiftSegKind::Tomb) => out.push(F1SegmentInfo {
                generation: e.generation,
                kind_label: "tombstones",
                nrows: None,
                bytes: None,
                sb_lo: None,
                sb_hi: None,
                nunits: None,
                dead_rows: None,
                format: None,
                unfrozen: None,
            }),
            Some(SiftSegKind::WbufOpen | SiftSegKind::WbufSealed) => {
                let label = if (e.flags & SIFT_TBL_SEG_TOMB) != 0 {
                    "tombstones"
                } else if e.seg_kind() == Some(SiftSegKind::WbufOpen) {
                    "buffer"
                } else {
                    "sealed buffer"
                };
                let is_wbuf = (e.flags & SIFT_TBL_SEG_WBUF) != 0;
                let npages = if is_wbuf {
                    crate::wbuf::read_wbuf_header(host, rel, e.generation, e.header_blk)?
                        .1
                        .pages
                        .len() as u64
                } else {
                    0
                };
                out.push(F1SegmentInfo {
                    generation: e.generation,
                    kind_label: label,
                    nrows: None,
                    bytes: is_wbuf.then_some(npages * SIFT_RS_BLCKSZ as u64),
                    sb_lo: is_wbuf.then_some(e.sb_lo),
                    sb_hi: is_wbuf.then_some(e.sb_hi),
                    nunits: None,
                    dead_rows: None,
                    format: (is_wbuf && e.format != 0).then_some(e.format),
                    unfrozen: None,
                });
            }
            _ => {}
        }
    }
    Ok(out)
}

/// Inspects space & freelist counters of an F1 `sift_table` (`sift.table_space`).
pub fn inspect_space<H: Host>(
    host: &H,
    rel: RelHandle,
    horizon_xid: u64,
) -> Result<F1SpaceInfo, SiftError> {
    let dir = read_dir(host, rel, None)?;
    let (pages, records) = walk_freelist(host, rel, &dir.meta)?;
    let fs = freelist_stats(pages.len(), &records, horizon_xid, false);
    let next_vb = dir.meta.sum_dl;
    Ok(F1SpaceInfo {
        high_water: dir.meta.high_water,
        free: fs,
        next_vblock: next_vb,
        vblocks_remaining: u64::from(u32::MAX - 1).saturating_sub(next_vb),
    })
}

/// Inspects the layout & `key_order` drift of an F1 `sift_table` (`sift.table_layouts`).
pub fn inspect_layouts<H: Host>(
    host: &H,
    rel: RelHandle,
    schema: &ColSchema,
    opts: &F1TableOptions,
) -> Result<F1LayoutInfo, SiftError> {
    let key_state = compute_key_state(host, rel, schema, opts, None)?;
    let order = if opts.key_order_cols(schema).is_empty() {
        "load order".to_owned()
    } else {
        opts.get_str(F1OptId::KeyOrder).to_owned()
    };
    Ok(F1LayoutInfo {
        role: "primary",
        order,
        needs_rewrite: key_state.has_drifted(),
        key_state,
    })
}
