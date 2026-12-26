use super::*;
#[cfg(feature = "host-pg")]
pub use sift_pg_agg_exec::abi::spec::{
    CSiftAggBin, CSiftAggCall, CSiftAggExt, CSiftAggRowOut, CSiftAggSpec, CSiftAggXCmp,
    CSiftAggXDim, CSiftAggXElem, CSiftAggXSeries, CSiftAggXTest,
};
pub use sift_pg_agg_exec::abi::vec::CSiftVec;
pub use sift_pg_agg_exec::f2::proj::{
    CSiftProjColumn, CSiftProjColumns, CSiftProjKey, CSiftProjLayoutCol, CSiftProjPartSpec,
    CSiftProjSpec,
};
#[cfg(feature = "host-pg")]
pub use sift_pg_agg_exec::group::topk::CSiftAggTopKItem;
#[cfg(feature = "host-pg")]
pub use sift_pg_agg_exec::shared::plan_unnest_cursor::CSiftUnnestIn;
#[cfg(feature = "host-pg")]
pub use sift_pg_agg_exec::vexpr::eval::CSiftVexprMaskIn;
pub use sift_pg_agg_exec::vexpr::expr_str::{CSiftAggCol, CSiftAggDerive};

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

/// C-ABI mirror of `SiftCardJoint`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SiftCardJoint {
    pub col_a: u16,
    pub col_b: u16,
    pub pad: u32,
    pub ndv_est: f64,
}

/// C-ABI mirror of `SiftCardMcv` (16 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SiftCardMcv {
    pub val_or_hash: u64,
    pub freq: f32,
    pub flags: u32,
}

/// C-ABI mirror of `SiftCardPartition`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SiftCardPartition {
    pub rows: u64,
    pub lo: i64,
    pub hi: i64,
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
    pub ensure_col: core::option::Option<unsafe extern "C" fn(*const SiftCardStatsView, u32)>,
    pub scope: *const SiftCardScopeRoot,
    pub n_scope: u32,
    pub scope_total_rows: u64,
    pub joints: *const SiftCardJoint,
    pub n_joints: u32,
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

/// C-ABI mirror of `SiftMaintDiag` (`src/core/maint/sched_step.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CMaintDiag {
    pub mode: u32,
    pub configured_max: c_int,
    pub effective_max: c_int,
    pub other_bgworkers: c_int,
    pub legacy_workers: c_int,
    pub async_on: bool,
    pub _pad: [u8; 3],
}

/// C-ABI mirror of `SiftAdaptiveFilter` (`src/agg/filter_adapt.h`).
#[repr(C)]
#[derive(Debug)]
pub struct SiftAdaptiveFilter {
    pub n: c_int,
    pub io_cold: bool,
    pub order: *mut c_int,
    pub cur: *mut c_int,
    pub seg_start: *mut c_int,
    pub seg_end: *mut c_int,
    pub explore_cursor: c_int,
    pub explore_slot: c_int,
    pub granules_seen: u32,
    pub n_reorders: u32,
    pub window: u32,
    pub st: *mut SiftConjunctState,
}

/// C-ABI mirror of `SiftConjunctInit` (`src/agg/filter_adapt.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftConjunctInit {
    pub col: c_int,
    pub barrier_group: u8,
    pub pass_prior: f64,
    pub cpu_ns_row: f64,
    pub io_bytes_row: f64,
}

/// C-ABI mirror of `SiftConjunctState` (`src/agg/filter_adapt.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SiftConjunctState {
    pub col: c_int,
    pub barrier_group: u8,
    pub seen: bool,
    pub seen_cpu: bool,
    pub pass: f64,
    pub cpu: f64,
    pub io: f64,
    pub total_rows_in: u64,
    pub total_rows_out: u64,
    pub total_skipped: u64,
}

/// Prefix of `SiftCDict` (`src/col/dict.h`): `mcxt` is first, `n` is second (`uint32`).
/// Wait: check exact field layout of `SiftCDict` before reading `n`/`mcxt` directly!
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftCDictHead {
    pub mcxt: *mut c_void,
    pub n: u32,
    pub cap: u32,
}

/// Private `SiftKeyMap` layout owned by `plan_pg_ffi::agg2_scope`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftKeyMap {
    pub store: u32,
    pub typid: u32,
    pub collation: u32,
    pub write: bool,
    pub _pad0: [u8; 3],
    pub pending: *mut CSiftCDictHead,
    pub extra: *mut CSiftCDictHead,
    pub extra_cx: *mut c_void,
    pub held: *mut c_void,
    pub holds: c_int,
    pub _pad1: c_int,
    pub cx: *mut c_void,
    pub pol: [u64; 16], // >= sizeof(SiftCcPolicy)
}
