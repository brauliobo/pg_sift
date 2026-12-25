//! Portable C-ABI FFI exports for `src/agg/hybrid/hybrid.h`, replacing the
//! cost-chooser & naming logic of `src/agg/hybrid/hybrid.c` and backed by
//! `sift_cost::hybrid_cost`.

use core::ffi::{c_char, c_int};
use core::ptr;

use sift_cost::hybrid_cost::{
    HybridCosts, HybridDir, HybridEst, HybridHost, hybrid_beats, hybrid_both_apply, hybrid_choose,
    hybrid_granule_hit, hybrid_or_agg_cost, hybrid_or_cost, hybrid_pick,
};

/// C-ABI mirror of `SiftHybridEst` (`src/agg/hybrid/hybrid.h`).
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

/// C-ABI mirror of `SiftHybridCosts` (`src/agg/hybrid/hybrid.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SiftHybridCosts {
    pub col_to_bm25: f64,
    pub bm25_to_col: f64,
    pub standard: f64,
}

impl From<SiftHybridEst> for HybridEst {
    fn from(e: SiftHybridEst) -> Self {
        Self {
            host: if e.host == 1 {
                HybridHost::Table
            } else {
                HybridHost::Col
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

#[inline]
const fn dir_to_c(dir: HybridDir) -> c_int {
    match dir {
        HybridDir::None => 0,
        HybridDir::ColToBm25 => 1,
        HybridDir::Bm25ToCol => 2,
        HybridDir::Adaptive => 3,
        HybridDir::Or => 4,
    }
}

/// Fraction of granules hit at random (`sift_hybrid_granule_hit`).
pub extern "C" fn sift_hybrid_granule_hit(sel: f64, rows_per_granule: f64) -> f64 {
    hybrid_granule_hit(sel, rows_per_granule)
}

/// Returns true when `cost < costs->standard * SIFT_HYB_WIN` (`sift_hybrid_beats`).
///
/// # Safety
/// `costs` must point to a valid readable `SiftHybridCosts`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hybrid_beats(cost: f64, costs: *const SiftHybridCosts) -> bool {
    // SAFETY: caller passes valid `costs`.
    let Some(c) = (unsafe { costs.as_ref() }) else {
        return false;
    };
    hybrid_beats(
        cost,
        &HybridCosts {
            col_to_bm25: c.col_to_bm25,
            bm25_to_col: c.bm25_to_col,
            standard: c.standard,
        },
    )
}

/// Chooses the winning hybrid direction vs standard plan (`sift_hybrid_choose`).
///
/// # Safety
/// `est` must be valid; `costs` may be null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hybrid_choose(
    est: *const SiftHybridEst,
    costs: *mut SiftHybridCosts,
) -> c_int {
    // SAFETY: caller passes valid `est`.
    let Some(e) = (unsafe { est.as_ref() }) else {
        return 0;
    };
    let d = hybrid_choose(&HybridEst::from(*e));
    // SAFETY: `costs` is null or valid writable.
    if let Some(out) = unsafe { costs.as_mut() } {
        *out = SiftHybridCosts {
            col_to_bm25: d.costs.col_to_bm25,
            bm25_to_col: d.costs.bm25_to_col,
            standard: d.costs.standard,
        };
    }
    dir_to_c(d.dir)
}

/// Returns true when both directions apply (`sift_hybrid_both_apply`).
///
/// # Safety
/// `est` must point to a valid readable `SiftHybridEst`.
pub unsafe extern "C" fn sift_hybrid_both_apply(est: *const SiftHybridEst) -> bool {
    // SAFETY: caller passes valid `est`.
    unsafe { est.as_ref() }.is_some_and(|e| hybrid_both_apply(&HybridEst::from(*e)))
}

/// Resolves `SIFT_HYB_ADAPTIVE` once selectivities are bound (`sift_hybrid_pick`).
///
/// # Safety
/// `est` must point to a valid readable `SiftHybridEst`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hybrid_pick(est: *const SiftHybridEst) -> c_int {
    // SAFETY: caller passes valid `est`.
    let Some(e) = (unsafe { est.as_ref() }) else {
        return 0;
    };
    dir_to_c(hybrid_pick(&HybridEst::from(*e)))
}

/// Human-readable EXPLAIN name for a `SiftHybridDir` (`sift_hybrid_dir_name`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_hybrid_dir_name(dir: c_int) -> *const c_char {
    match dir {
        1 => c"Columnar filter first".as_ptr(),
        2 => c"BM25 search first".as_ptr(),
        4 => c"Union of matches".as_ptr(),
        _ => ptr::null(),
    }
}

/// Cost of `SIFT_HYB_OR` (`sift_hybrid_or_cost`).
///
/// # Safety
/// `est` must point to a valid readable `SiftHybridEst`.
pub unsafe extern "C" fn sift_hybrid_or_cost(est: *const SiftHybridEst) -> f64 {
    // SAFETY: caller passes valid `est`.
    unsafe { est.as_ref() }.map_or(f64::MAX, |e| hybrid_or_cost(&HybridEst::from(*e)))
}

/// Cost of `SIFT_HYB_OR` folded into groups (`sift_hybrid_or_agg_cost`).
///
/// # Safety
/// `est` must point to a valid readable `SiftHybridEst`.
pub unsafe extern "C" fn sift_hybrid_or_agg_cost(est: *const SiftHybridEst) -> f64 {
    // SAFETY: caller passes valid `est`.
    unsafe { est.as_ref() }.map_or(f64::MAX, |e| hybrid_or_agg_cost(&HybridEst::from(*e)))
}
