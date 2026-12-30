//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-agg-plan` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

/// C-ABI mirror of `SiftHybridEst` (`src/agg/planning.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftHybridEst {
    pub host: c_int,
    pub rows: f64,
    pub granules: f64,
    pub col_granules: f64,
    pub heap_fetch: f64,
    pub row_fetch: f64,
    pub sel_col: f64,
    pub sel_bm25: f64,
    pub postings: f64,
    pub limit: f64,
    pub hit_budget: f64,
    pub ranked: bool,
    pub has_col_quals: bool,
    pub covered: bool,
    pub sel_acl: f64,
    pub has_residual: bool,
    pub agg_mode: bool,
    pub reads_score: bool,
    pub probeable: bool,
    pub probe_rows: f64,
    pub bm25_dict_cost: f64,
    pub allvisfrac: f64,
    pub heap_blocks: f64,
    pub wide_scan: bool,
}

/// C-ABI mirror of `SiftHybridCosts` (`src/agg/planning.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SiftHybridCosts {
    pub col_to_bm25: f64,
    pub bm25_to_col: f64,
    pub standard: f64,
}

impl From<SiftHybridEst> for crate::hybrid_cost::HybridEst {
    fn from(e: SiftHybridEst) -> Self {
        Self {
            host: if e.host == 1 {
                crate::hybrid_cost::HybridHost::Table
            } else {
                crate::hybrid_cost::HybridHost::Col
            },
            rows: e.rows,
            granules: e.granules,
            col_granules: e.col_granules,
            heap_fetch: e.heap_fetch,
            row_fetch: e.row_fetch,
            sel_col: e.sel_col,
            sel_bm25: e.sel_bm25,
            postings: e.postings,
            limit: e.limit,
            hit_budget: e.hit_budget,
            ranked: e.ranked,
            has_col_quals: e.has_col_quals,
            covered: e.covered,
            sel_acl: e.sel_acl,
            has_residual: e.has_residual,
            agg_mode: e.agg_mode,
            reads_score: e.reads_score,
            probeable: e.probeable,
            probe_rows: e.probe_rows,
            bm25_dict_cost: e.bm25_dict_cost,
            allvisfrac: e.allvisfrac,
            heap_blocks: e.heap_blocks,
            wide_scan: e.wide_scan,
        }
    }
}
