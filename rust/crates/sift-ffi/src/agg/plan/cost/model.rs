//! C-ABI FFI exports for `src/agg/cost/model.h`, `src/agg/cost/card_est.h`,
//! and range-join interval/selectivity kernels (`src/agg/cost/range_join*.c`),
//! backed by `sift_cost::{model, card_est, card_stats, range_join}`.

use core::slice;

use crate::agg::plan::common::c_slice;
use crate::agg::plan::common::write_opt;
use core::ffi::c_int;
use core::mem::size_of;

use sift_cost::card_est::{card_estimate_from, card_sample_kept_into};
use sift_cost::card_stats::{
    CARD_HIST_BUCKETS, CARD_MAX_PREDS, CARD_MCV_MAX, CardJoint, CardMcv, CardPartition,
    CardPredKind, CardPredRef, CardQuerySource, CardScopeRoot, CardStatsSource, CardZone,
    ColCardStatsSource, SampleGranule, card_mean, card_ndv, card_ndv_multi, card_scope_rows,
};
use sift_cost::model::{CostInputs, choose_workers, cold_share, estimate_cost};
use sift_cost::range_join::{PeriodRange, range_join_period_selectivity};
use sift_plan_ir::PgCostParams;

// ============================================================================
// 1. Five-input cost model (`src/agg/cost/model.h`)
// ============================================================================

/// C-ABI mirror of `SiftCostInputs` (`src/agg/cost/model.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SiftCostInputs {
    pub g_eff: f64,
    pub b_dec: f64,
    pub b_io: f64,
    pub n_groups: f64,
    pub f_join: f64,
    pub r_bw_cpu: f64,
    pub f_cold: f64,
    pub n_ship: f64,
    pub qual_row: f64,
}

/// C-ABI snapshot of PostgreSQL GUC cost parameters passed from `host_pg`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftRsPbCostParams {
    pub seq_page_cost: f64,
    pub random_page_cost: f64,
    pub cpu_tuple_cost: f64,
    pub cpu_index_tuple_cost: f64,
    pub cpu_operator_cost: f64,
    pub parallel_setup_cost: f64,
    pub parallel_tuple_cost: f64,
    pub effective_cache_pages: f64,
    pub shared_buffers_pages: f64,
    pub work_mem_bytes: u64,
    pub hash_mem_bytes: u64,
    pub max_parallel_workers: i32,
    pub granule_rows: u32,
}

impl From<SiftRsPbCostParams> for PgCostParams {
    fn from(p: SiftRsPbCostParams) -> Self {
        let hash_mult = if p.work_mem_bytes > 0 {
            (p.hash_mem_bytes as f64) / (p.work_mem_bytes as f64)
        } else {
            2.0
        };
        Self {
            seq_page_cost: p.seq_page_cost,
            random_page_cost: p.random_page_cost,
            cpu_tuple_cost: p.cpu_tuple_cost,
            cpu_index_tuple_cost: p.cpu_index_tuple_cost,
            cpu_operator_cost: p.cpu_operator_cost,
            parallel_setup_cost: p.parallel_setup_cost,
            parallel_tuple_cost: p.parallel_tuple_cost,
            effective_cache_pages: p.effective_cache_pages,
            shared_buffers_pages: p.shared_buffers_pages,
            work_mem_bytes: p.work_mem_bytes,
            hash_mem_multiplier: hash_mult,
            max_parallel_workers_per_gather: p.max_parallel_workers,
            granule_rows: p.granule_rows,
            ..PgCostParams::default()
        }
    }
}

impl From<SiftCostInputs> for CostInputs {
    fn from(i: SiftCostInputs) -> Self {
        Self {
            g_eff: i.g_eff,
            b_dec: i.b_dec,
            b_io: i.b_io,
            n_groups: i.n_groups,
            f_join: i.f_join,
            r_bw_cpu: i.r_bw_cpu,
            f_cold: i.f_cold,
            n_ship: i.n_ship,
            qual_row: i.qual_row,
        }
    }
}

/// Computes cold-page share (`sift_agg_cold_share`) via `sift_cost::model::cold_share`.
///
/// # Safety
/// `params` must point to a valid readable `SiftRsPbCostParams`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_agg_cold_share(
    pages: f64,
    params: *const SiftRsPbCostParams,
) -> f64 {
    // SAFETY: caller passes valid `params`.
    let p = unsafe { params.as_ref() }
        .copied()
        .map(PgCostParams::from)
        .unwrap_or_default();
    cold_share(pages, &p)
}

/// Shared helper invoking either `estimate_cost` or `choose_workers` and writing `(startup, total)`.
#[allow(clippy::too_many_arguments)]
unsafe fn eval_cost_or_workers(
    inputs: *const SiftCostInputs,
    params: *const SiftRsPbCostParams,
    selectivity: f64,
    is_preagg: bool,
    is_streaming: bool,
    fixed_cost: f64,
    workers_arg: c_int,
    choose: bool,
    startup_out: *mut f64,
    total_out: *mut f64,
) -> c_int {
    // SAFETY: caller passes valid readable pointers (or null, guarded here).
    let (Some(inp), Some(prm)) = (unsafe { inputs.as_ref() }, unsafe { params.as_ref() }) else {
        return 0;
    };
    let (ci, pp) = (CostInputs::from(*inp), PgCostParams::from(*prm));
    let (w, startup, total) = if choose {
        let ch = choose_workers(
            &ci,
            &pp,
            selectivity,
            is_preagg,
            is_streaming,
            fixed_cost,
            workers_arg,
        );
        (ch.workers, ch.startup, ch.total)
    } else {
        let pair = estimate_cost(
            &ci,
            &pp,
            selectivity,
            is_preagg,
            is_streaming,
            fixed_cost,
            workers_arg,
        );
        (workers_arg, pair.startup, pair.total)
    };
    // SAFETY: `startup_out` and `total_out` are null or valid writable.
    unsafe {
        write_opt(startup_out, startup);
        write_opt(total_out, total);
    }
    w
}

/// Estimates startup and total cost (`sift_agg_estimate_cost`) via `sift_cost::model::estimate_cost`.
///
/// # Safety
/// `inputs`, `params`, `startup_out`, `total_out` must be valid pointers.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_agg_estimate_cost(
    inputs: *const SiftCostInputs,
    params: *const SiftRsPbCostParams,
    selectivity: f64,
    is_preagg: bool,
    is_streaming: bool,
    fixed_cost: f64,
    n_workers: c_int,
    startup_out: *mut f64,
    total_out: *mut f64,
) {
    // SAFETY: caller upholds pointer validity contract.
    let _ = unsafe {
        eval_cost_or_workers(
            inputs,
            params,
            selectivity,
            is_preagg,
            is_streaming,
            fixed_cost,
            n_workers,
            false,
            startup_out,
            total_out,
        )
    };
}

/// Chooses serial vs parallel workers (`sift_agg_choose_workers`) via `sift_cost::model::choose_workers`.
///
/// # Safety
/// `inputs`, `params`, `startup_out`, `total_out` must be valid pointers.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_agg_choose_workers(
    inputs: *const SiftCostInputs,
    params: *const SiftRsPbCostParams,
    selectivity: f64,
    is_preagg: bool,
    is_streaming: bool,
    fixed_cost: f64,
    max_workers: c_int,
    startup_out: *mut f64,
    total_out: *mut f64,
) -> c_int {
    // SAFETY: caller upholds pointer validity contract.
    unsafe {
        eval_cost_or_workers(
            inputs,
            params,
            selectivity,
            is_preagg,
            is_streaming,
            fixed_cost,
            max_workers,
            true,
            startup_out,
            total_out,
        )
    }
}

// ============================================================================
// 2. Zero-I/O Cardinality Estimator (`src/agg/cost/card_est.h`)
// ============================================================================

/// C-ABI mirror of `SiftCardMcv` (16 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SiftCardMcv {
    pub val_or_hash: u64,
    pub freq: f32,
    pub flags: u32,
}

const _: () = assert!(size_of::<SiftCardMcv>() == 16);

/// C-ABI mirror of `SiftColCardStats`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftColCardStats {
    pub col: u16,
    pub flags: u16,
    pub n_hist: u8,
    pub n_mcv: u8,
    pub pad: [u8; 2],
    pub total_rows: u64,
    pub null_rows: u64,
    pub key_present_rows: u64,
    pub unheld_rows: u64,
    pub ndv_est: f64,
    pub avg_comp_bytes_row: f64,
    pub avg_dec_bytes_row: f64,
    pub zone_overlap_ratio: f64,
    pub zone_monotonicity: f64,
    pub min_i64: i64,
    pub max_i64: i64,
    pub skip_cover: f64,
    pub skip_keys: f64,
    pub mean: f64,
    pub hist_bounds: [i64; CARD_HIST_BUCKETS + 1],
    pub mcvs: [SiftCardMcv; CARD_MCV_MAX],
}

/// C-ABI mirror of `SiftCardZone` (24 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SiftCardZone {
    pub min: i64,
    pub max: i64,
    pub nnull: u32,
    pub flags: u32,
}

const _: () = assert!(size_of::<SiftCardZone>() == 24);

/// C-ABI mirror of `SiftSampleGranule`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SiftSampleGranule {
    pub part_idx: u32,
    pub nrows: u16,
    pub pad: u16,
    pub weight: f32,
    pub pad2: u32,
    pub tid_min: u64,
    pub tid_max: u64,
}

/// C-ABI mirror of `SiftCardPartition`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SiftCardPartition {
    pub rows: u64,
    pub lo: i64,
    pub hi: i64,
}

/// C-ABI mirror of `SiftCardJoint`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SiftCardJoint {
    pub col_a: u16,
    pub col_b: u16,
    pub pad: u32,
    pub ndv_est: f64,
}

/// C-ABI mirror of `SiftCardScopeRoot`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SiftCardScopeRoot {
    pub key: i64,
    pub nrows: u64,
}

/// C-ABI mirror of `SiftCardStatsView`.
#[repr(C)]
#[derive(Debug)]
pub struct SiftCardStatsView {
    pub total_live_rows: u64,
    pub total_granules: u64,
    pub total_bytes: u64,
    pub ncols: u32,
    pub nparts: u32,
    pub nfiles: u32,
    pub n_sample: u32,
    pub has_l0: bool,
    pub rows_from_pg: bool,
    pub cols: *const SiftColCardStats,
    pub parts: *const SiftCardPartition,
    pub sample: *const SiftSampleGranule,
    pub sample_zones: *const SiftCardZone,
    pub col_zones: *const *const SiftCardZone,
    pub ensure_col: Option<unsafe extern "C" fn(*const SiftCardStatsView, u32)>,
    pub scope: *const SiftCardScopeRoot,
    pub n_scope: u32,
    pub scope_total_rows: u64,
    pub joints: *const SiftCardJoint,
    pub n_joints: u32,
}

/// C-ABI mirror of `SiftCardPred`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftCardPred {
    pub kind: c_int,
    pub col: u16,
    pub has_lo: bool,
    pub has_hi: bool,
    pub lo: i64,
    pub hi: i64,
    pub vals: *const u64,
    pub nvals: u32,
    pub is_hash: bool,
    pub unknown_len: bool,
    pub dict_absent: bool,
    pub dict_lo: u32,
    pub dict_hi: u32,
    pub dict_n: u32,
}

/// C-ABI mirror of `SiftCardQuery`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftCardQuery {
    pub preds: *const SiftCardPred,
    pub npreds: u32,
    pub has_window: bool,
    pub win_lo: i64,
    pub win_hi: i64,
    pub lead_col: i32,
    pub payload_cols: *const u16,
    pub npayload: u32,
    pub has_uncovered: bool,
}

/// C-ABI mirror of `SiftCardEst`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftCardEst {
    pub total_live_rows: f64,
    pub est_rows: f64,
    pub selectivity: f64,
    pub g_eff: f64,
    pub g_total: f64,
    pub b_pred_comp: f64,
    pub b_pay_dec: f64,
    pub key_correlation: f64,
    pub confidence: f64,
    pub exact_zero: bool,
    pub used_scope_l2: bool,
    pub decided: [f64; CARD_MAX_PREDS],
    pub shared: [bool; CARD_MAX_PREDS],
    pub has_uncovered_quals: bool,
}

macro_rules! field_getters {
    ($($name:ident : $ty:ty),* $(,)?) => {
        $(
            #[inline]
            fn $name(&self) -> $ty {
                self.$name
            }
        )*
    };
    (len; $($name:ident => $field:ident),* $(,)?) => {
        $(
            #[inline]
            fn $name(&self) -> usize {
                self.$field.len()
            }
        )*
    };
}

impl ColCardStatsSource for SiftColCardStats {
    field_getters!(
        flags: u16,
        total_rows: u64,
        null_rows: u64,
        key_present_rows: u64,
        unheld_rows: u64,
        ndv_est: f64,
        avg_comp_bytes_row: f64,
        avg_dec_bytes_row: f64,
        zone_overlap_ratio: f64,
        zone_monotonicity: f64,
        min_i64: i64,
        max_i64: i64,
        skip_cover: f64,
        skip_keys: f64,
        mean: f64,
    );

    #[inline]
    fn hist_fences(&self) -> &[i64] {
        let nh = usize::from(self.n_hist).min(CARD_HIST_BUCKETS);
        if nh > 0 {
            &self.hist_bounds[..=nh]
        } else {
            &[]
        }
    }

    #[inline]
    fn n_mcv(&self) -> usize {
        usize::from(self.n_mcv).min(CARD_MCV_MAX)
    }

    #[inline]
    fn mcv(&self, idx: usize) -> CardMcv {
        let m = self.mcvs[idx];
        CardMcv {
            val_or_hash: m.val_or_hash,
            freq: m.freq,
            flags: m.flags,
        }
    }
}

#[inline]
fn map_zone(z: SiftCardZone) -> CardZone {
    CardZone {
        min: z.min,
        max: z.max,
        nnull: z.nnull,
        flags: z.flags,
    }
}

enum BorrowedZones<'a> {
    Empty,
    PerCol(&'a [*const SiftCardZone]),
    Flat(&'a [SiftCardZone]),
}

struct BorrowedCardStatsView<'a> {
    total_live_rows: u64,
    total_granules: u64,
    has_l0: bool,
    cols: &'a [SiftColCardStats],
    parts: &'a [SiftCardPartition],
    sample: &'a [SiftSampleGranule],
    zones: BorrowedZones<'a>,
    scope: &'a [SiftCardScopeRoot],
    scope_total_rows: u64,
    joints: &'a [SiftCardJoint],
}

impl<'a> BorrowedCardStatsView<'a> {
    /// # Safety
    /// Caller must ensure all slices referenced by `s` (including non-null per-column
    /// zone pointers in `s.col_zones`) are valid for `'a` and `ensure_col` has already
    /// been invoked in C for all referenced columns.
    unsafe fn from_c(s: &'a SiftCardStatsView) -> Self {
        let ncols = s.ncols as usize;
        let n_sample = s.n_sample as usize;
        // SAFETY: caller guarantees all non-null C array pointers match their lengths for `'a`.
        let cols = unsafe { c_slice(s.cols, ncols) };
        // SAFETY: caller guarantees `s.parts` holds `s.nparts` readable items for `'a`.
        let parts = unsafe { c_slice(s.parts, s.nparts as usize) };
        // SAFETY: caller guarantees `s.sample` holds `n_sample` readable items for `'a`.
        let sample = unsafe { c_slice(s.sample, n_sample) };
        let zones = if ncols > 0 && n_sample > 0 {
            if !s.col_zones.is_null() {
                // SAFETY: caller guarantees `s.col_zones` holds `ncols` pointers,
                // each non-null pointer holding `n_sample` readable `SiftCardZone`s for `'a`.
                BorrowedZones::PerCol(unsafe { slice::from_raw_parts(s.col_zones, ncols) })
            } else if !s.sample_zones.is_null() {
                let total = ncols.saturating_mul(n_sample);
                // SAFETY: caller guarantees `s.sample_zones` holds `total` zones for `'a`.
                BorrowedZones::Flat(unsafe { slice::from_raw_parts(s.sample_zones, total) })
            } else {
                BorrowedZones::Empty
            }
        } else {
            BorrowedZones::Empty
        };
        // SAFETY: caller guarantees `s.scope` holds `s.n_scope` readable items for `'a`.
        let scope = unsafe { c_slice(s.scope, s.n_scope as usize) };
        // SAFETY: caller guarantees `s.joints` holds `s.n_joints` readable items for `'a`.
        let joints = unsafe { c_slice(s.joints, s.n_joints as usize) };
        Self {
            total_live_rows: s.total_live_rows,
            total_granules: s.total_granules,
            has_l0: s.has_l0,
            cols,
            parts,
            sample,
            zones,
            scope,
            scope_total_rows: s.scope_total_rows,
            joints,
        }
    }

    /// Borrows only scope roots from `s` for `sift_card_scope_rows`.
    ///
    /// # Safety
    /// Caller guarantees `s.scope` holds `s.n_scope` sorted readable roots for `'a`.
    unsafe fn scope_only(s: &'a SiftCardStatsView) -> Self {
        // SAFETY: caller guarantees `s.scope` holds `s.n_scope` readable items for `'a`.
        let scope = unsafe { c_slice(s.scope, s.n_scope as usize) };
        Self {
            total_live_rows: s.total_live_rows,
            total_granules: s.total_granules,
            has_l0: s.has_l0,
            cols: &[],
            parts: &[],
            sample: &[],
            zones: BorrowedZones::Empty,
            scope,
            scope_total_rows: s.scope_total_rows,
            joints: &[],
        }
    }
}

impl CardStatsSource for BorrowedCardStatsView<'_> {
    type Col = SiftColCardStats;

    field_getters!(
        total_live_rows: u64,
        total_granules: u64,
        has_l0: bool,
        scope_total_rows: u64,
    );
    field_getters!(
        len;
        ncols => cols,
        nparts => parts,
        n_sample => sample,
        n_scope => scope,
        n_joints => joints,
    );

    #[inline]
    fn col(&self, col: usize) -> Option<&SiftColCardStats> {
        self.cols.get(col)
    }
    #[inline]
    fn part(&self, idx: usize) -> Option<CardPartition> {
        self.parts.get(idx).map(|p| CardPartition {
            rows: p.rows,
            lo: p.lo,
            hi: p.hi,
        })
    }
    #[inline]
    fn sample(&self, g: usize) -> SampleGranule {
        let sgr = self.sample[g];
        SampleGranule {
            part_idx: sgr.part_idx,
            nrows: sgr.nrows,
            weight: sgr.weight,
            tid_min: sgr.tid_min,
            tid_max: sgr.tid_max,
        }
    }
    #[inline]
    fn zone(&self, col: usize, g: usize) -> CardZone {
        match self.zones {
            BorrowedZones::Empty => CardZone::UNBOUNDED,
            BorrowedZones::PerCol(ptrs) => {
                if let Some(&cp) = ptrs.get(col)
                    && !cp.is_null()
                    && g < self.sample.len()
                {
                    // SAFETY: `from_c` requires each non-null per-col zone pointer
                    // to hold `n_sample` readable `SiftCardZone`s for `'a`.
                    map_zone(unsafe { *cp.add(g) })
                } else {
                    CardZone::UNBOUNDED
                }
            }
            BorrowedZones::Flat(zs) => {
                let idx = col.saturating_mul(self.sample.len()).saturating_add(g);
                zs.get(idx).copied().map_or(CardZone::UNBOUNDED, map_zone)
            }
        }
    }
    #[inline]
    fn scope_at(&self, idx: usize) -> CardScopeRoot {
        let r = self.scope[idx];
        CardScopeRoot {
            key: r.key,
            nrows: r.nrows,
        }
    }
    #[inline]
    fn joint_at(&self, idx: usize) -> CardJoint {
        let j = self.joints[idx];
        CardJoint {
            col_a: j.col_a,
            col_b: j.col_b,
            ndv_est: j.ndv_est,
        }
    }
}

struct BorrowedCardQuery<'a> {
    preds: &'a [SiftCardPred],
    has_window: bool,
    win_lo: i64,
    win_hi: i64,
    lead_col: Option<u16>,
    payload_cols: &'a [u16],
    has_uncovered: bool,
}

impl<'a> BorrowedCardQuery<'a> {
    /// # Safety
    /// Caller must ensure `q.preds` (`q.npreds`), each `pred.vals` (`pred.nvals`),
    /// and `q.payload_cols` (`q.npayload`) are valid readable slices for `'a`.
    unsafe fn from_c(q: &'a SiftCardQuery) -> Self {
        // SAFETY: caller guarantees `q.preds` holds `q.npreds` readable items for `'a`.
        let preds = unsafe { c_slice(q.preds, q.npreds as usize) };
        // SAFETY: caller guarantees `q.payload_cols` holds `q.npayload` readable items for `'a`.
        let payload_cols = unsafe { c_slice(q.payload_cols, q.npayload as usize) };
        Self {
            preds,
            has_window: q.has_window,
            win_lo: q.win_lo,
            win_hi: q.win_hi,
            lead_col: if q.lead_col >= 0 {
                Some(q.lead_col as u16)
            } else {
                None
            },
            payload_cols,
            has_uncovered: q.has_uncovered,
        }
    }
}

impl CardQuerySource for BorrowedCardQuery<'_> {
    field_getters!(
        has_window: bool,
        win_lo: i64,
        win_hi: i64,
        lead_col: Option<u16>,
        has_uncovered: bool,
    );

    #[inline]
    fn npreds(&self) -> usize {
        self.preds.len()
    }
    #[inline]
    fn pred(&self, idx: usize) -> CardPredRef<'_> {
        let p = &self.preds[idx];
        let kind = match p.kind {
            0 => CardPredKind::IsNull,
            1 => CardPredKind::IsNotNull,
            2 => CardPredKind::KeyExists,
            3 => CardPredKind::KeyAbsent,
            4 => CardPredKind::Eq,
            5 => CardPredKind::In,
            6 => CardPredKind::Range,
            7 => CardPredKind::LikePrefix,
            _ => CardPredKind::ScopeIn,
        };
        // SAFETY: `from_c` requires each `p.vals` to hold `p.nvals` readable `u64`s for `'a`.
        let vals = unsafe { c_slice(p.vals, p.nvals as usize) };
        CardPredRef {
            kind,
            col: p.col,
            has_lo: p.has_lo,
            has_hi: p.has_hi,
            lo: p.lo,
            hi: p.hi,
            vals,
            is_hash: p.is_hash,
            unknown_len: p.unknown_len,
            dict_absent: p.dict_absent,
            dict_lo: p.dict_lo,
            dict_hi: p.dict_hi,
            dict_n: p.dict_n,
        }
    }
    #[inline]
    fn payload_cols(&self) -> &[u16] {
        self.payload_cols
    }
}

/// Runs the 4-step zero-I/O cardinality estimator (`sift_card_estimate`).
///
/// # Safety
/// `s`, `q`, `out` must be valid pointers; any lazy `ensure_col` callbacks on
/// `s` must have been completed by the C caller prior to invoking this function.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_card_estimate(
    s: *const SiftCardStatsView,
    q: *const SiftCardQuery,
    out: *mut SiftCardEst,
) {
    // SAFETY: caller passes valid pointers.
    let (Some(sv), Some(qv), Some(ov)) = (unsafe { s.as_ref() }, unsafe { q.as_ref() }, unsafe {
        out.as_mut()
    }) else {
        return;
    };
    // SAFETY: slices referenced by `sv` and `qv` are valid for the duration of this call.
    let (view, query) = unsafe {
        (
            BorrowedCardStatsView::from_c(sv),
            BorrowedCardQuery::from_c(qv),
        )
    };
    let est = card_estimate_from(&view, &query);
    *ov = SiftCardEst {
        total_live_rows: est.total_live_rows,
        est_rows: est.est_rows,
        selectivity: est.selectivity,
        g_eff: est.g_eff,
        g_total: est.g_total,
        b_pred_comp: est.b_pred_comp,
        b_pay_dec: est.b_pay_dec,
        key_correlation: est.key_correlation,
        confidence: est.confidence,
        exact_zero: est.exact_zero,
        used_scope_l2: est.used_scope_l2,
        decided: est.decided,
        shared: est.shared,
        has_uncovered_quals: est.has_uncovered_quals,
    };
}

/// Evaluates sampled granule survival (`sift_card_sample_kept`).
///
/// # Safety
/// `s` and `q` must be valid; `kept` must hold `s.n_sample` writable `bool`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_card_sample_kept(
    s: *const SiftCardStatsView,
    q: *const SiftCardQuery,
    kept: *mut bool,
) {
    // SAFETY: caller passes valid pointers.
    let (Some(sv), Some(qv)) = (unsafe { s.as_ref() }, unsafe { q.as_ref() }) else {
        return;
    };
    if sv.n_sample == 0 || kept.is_null() {
        return;
    }
    // SAFETY: slices referenced by `sv` and `qv` are valid for the duration of this call.
    let (view, query) = unsafe {
        (
            BorrowedCardStatsView::from_c(sv),
            BorrowedCardQuery::from_c(qv),
        )
    };
    // SAFETY: caller guarantees `kept` holds `sv.n_sample` writable `bool`s.
    let dst = unsafe { slice::from_raw_parts_mut(kept, sv.n_sample as usize) };
    card_sample_kept_into(&view, &query, dst);
}

/// Direct C export: mean of non-NULL values (`sift_card_mean`).
///
/// # Safety
/// `cs` must point to a valid readable `SiftColCardStats`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_card_mean(cs: *const SiftColCardStats) -> f64 {
    // SAFETY: caller passes valid `cs`.
    let Some(c) = (unsafe { cs.as_ref() }) else {
        return -1.0;
    };
    card_mean(c).unwrap_or(-1.0)
}

/// Direct C export: Yao distinct-value estimate (`sift_card_ndv`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_card_ndv(d: f64, n: f64, r_out: f64) -> f64 {
    card_ndv(d, n, r_out)
}

/// Direct C export: multi-key damped group estimate (`sift_card_ndv_multi`).
///
/// # Safety
/// `d` must hold `nkeys` readable `f64`s when `nkeys > 0`.
pub unsafe extern "C" fn sift_card_ndv_multi(
    d: *const f64,
    nkeys: c_int,
    r_out: f64,
    cells: f64,
) -> f64 {
    if nkeys <= 0 || d.is_null() {
        return 0.0;
    }
    // SAFETY: caller guarantees `d` holds `nkeys` readable `f64`s.
    let s = unsafe { slice::from_raw_parts(d, nkeys as usize) };
    card_ndv_multi(s, r_out, cells)
}

/// Direct C export: scope root row probe (`sift_card_scope_rows`).
///
/// # Safety
/// `s` and `exact` must be valid; `keys` must hold `nkeys` readable `u64`s when `nkeys > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_card_scope_rows(
    s: *const SiftCardStatsView,
    keys: *const u64,
    nkeys: u32,
    exact: *mut bool,
) -> f64 {
    // SAFETY: caller passes valid pointers.
    let (Some(sv), Some(ex)) = (unsafe { s.as_ref() }, unsafe { exact.as_mut() }) else {
        return 0.0;
    };
    if nkeys == 0 || sv.n_scope == 0 || sv.scope.is_null() || keys.is_null() {
        *ex = true;
        return 0.0;
    }
    // SAFETY: `sv.scope` holds `sv.n_scope` sorted readable roots.
    let view = unsafe { BorrowedCardStatsView::scope_only(sv) };
    // SAFETY: `keys` holds `nkeys` readable `u64`s.
    let ks = unsafe { slice::from_raw_parts(keys, nkeys as usize) };
    let (rows, is_exact) = card_scope_rows(&view, ks);
    *ex = is_exact;
    rows
}

// ============================================================================
// 3. Range-Join Interval & Selectivity Kernels (`src/agg/cost/range_join*.c`)
// ============================================================================

/// Inclusive `[lo, hi]` interval matching `SiftStarRange`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SiftRsInterval {
    pub lo: i64,
    pub hi: i64,
}

/// Sorts and merges overlapping or adjacent `[lo, hi]` intervals in-place.
/// Returns the merged count.
///
/// # Safety
/// `intervals` must hold `n` writable `SiftRsInterval`s when `n > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_range_join_merge_intervals(
    intervals: *mut SiftRsInterval,
    n: u32,
) -> u32 {
    if n <= 1 || intervals.is_null() {
        return n;
    }
    // SAFETY: caller guarantees `intervals` holds `n` writable elements.
    let slice = unsafe { slice::from_raw_parts_mut(intervals, n as usize) };
    slice.sort_unstable_by(|a, b| a.lo.cmp(&b.lo).then_with(|| a.hi.cmp(&b.hi)));
    let mut nr = 0usize;
    for i in 0..slice.len() {
        let cur = slice[i];
        if nr == 0 {
            slice[nr] = cur;
            nr = 1;
        } else {
            let prev = &mut slice[nr - 1];
            if cur.lo <= prev.hi || (prev.hi < i64::MAX && cur.lo == prev.hi + 1) {
                prev.hi = prev.hi.max(cur.hi);
            } else {
                slice[nr] = cur;
                nr += 1;
            }
        }
    }
    nr as u32
}

/// Computes granule prune share across merged intervals over sampled zones.
///
/// # Safety
/// `zones` and `nrows` hold `n_sample` items; `intervals` holds `n_intervals` items.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_range_join_sample_share(
    zones: *const SiftCardZone,
    nrows: *const u16,
    n_sample: u32,
    intervals: *const SiftRsInterval,
    n_intervals: u32,
    granules: f64,
) -> f64 {
    let floor_share = 1.0 / granules.max(1.0);
    if n_sample == 0
        || n_intervals == 0
        || zones.is_null()
        || nrows.is_null()
        || intervals.is_null()
    {
        return 1.0;
    }
    // SAFETY: caller guarantees slice lengths.
    let (zs, ns, ivs) = unsafe {
        (
            slice::from_raw_parts(zones, n_sample as usize),
            slice::from_raw_parts(nrows, n_sample as usize),
            slice::from_raw_parts(intervals, n_intervals as usize),
        )
    };
    let mut keep = 0u32;
    for (z, &nr) in zs.iter().zip(ns.iter()) {
        let nonnull = u32::from(nr).saturating_sub(z.nnull);
        if nonnull > 0 && ivs.iter().any(|iv| z.max >= iv.lo && z.min <= iv.hi) {
            keep += 1;
        }
    }
    ((f64::from(keep.max(1)) / f64::from(n_sample)).max(floor_share)).min(1.0)
}

/// Computes range-join selectivity for constant `periods` over `cs` via `sift_cost::range_join`.
///
/// # Safety
/// `cs` must be valid; `periods` must hold `n_periods` items when `n_periods > 0`.
pub unsafe extern "C" fn sift_rs_range_join_period_sel(
    cs: *const SiftColCardStats,
    periods: *const SiftRsInterval,
    n_periods: u32,
    base_sel: f64,
    base_implies_union: bool,
) -> f64 {
    // SAFETY: caller passes valid `cs`.
    let Some(c) = (unsafe { cs.as_ref() }) else {
        return 0.0;
    };
    if n_periods == 0 || periods.is_null() {
        return 0.0;
    }
    // SAFETY: caller guarantees `periods` holds `n_periods` items.
    let raw = unsafe { slice::from_raw_parts(periods, n_periods as usize) };
    if raw.len() <= 32 {
        let mut buf = [PeriodRange::closed(0, 0); 32];
        for (dst, iv) in buf.iter_mut().zip(raw.iter()) {
            *dst = PeriodRange::closed(iv.lo, iv.hi);
        }
        return range_join_period_selectivity(c, &buf[..raw.len()], base_sel, base_implies_union);
    }
    let ps: Vec<PeriodRange> = raw
        .iter()
        .map(|iv| PeriodRange::closed(iv.lo, iv.hi))
        .collect();
    range_join_period_selectivity(c, &ps, base_sel, base_implies_union)
}
