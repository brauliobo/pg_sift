//! Shared cardinality statistics C-ABI mirrors moved from `sift-pg-f2-storage` so
//! `sift-pg-agg-plan` and `sift-pg-f2-storage` compile in parallel.
use core::ffi::c_int;
pub use sift_col_api::card_abi_types::{
    SiftCardJoint, SiftCardMcv, SiftCardPartition, SiftCardScopeRoot, SiftCardZone,
    SiftSampleGranule,
};
use sift_cost::card_stats::{
    CARD_HIST_BUCKETS, CARD_MAX_PREDS, CARD_MCV_MAX, CardMcv, ColCardStatsSource,
};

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

impl ColCardStatsSource for SiftColCardStats {
    fn flags(&self) -> u16 {
        self.flags
    }
    fn total_rows(&self) -> u64 {
        self.total_rows
    }
    fn null_rows(&self) -> u64 {
        self.null_rows
    }
    fn key_present_rows(&self) -> u64 {
        self.key_present_rows
    }
    fn unheld_rows(&self) -> u64 {
        self.unheld_rows
    }
    fn ndv_est(&self) -> f64 {
        self.ndv_est
    }
    fn avg_comp_bytes_row(&self) -> f64 {
        self.avg_comp_bytes_row
    }
    fn avg_dec_bytes_row(&self) -> f64 {
        self.avg_dec_bytes_row
    }
    fn zone_overlap_ratio(&self) -> f64 {
        self.zone_overlap_ratio
    }
    fn zone_monotonicity(&self) -> f64 {
        self.zone_monotonicity
    }
    fn min_i64(&self) -> i64 {
        self.min_i64
    }
    fn max_i64(&self) -> i64 {
        self.max_i64
    }
    fn skip_cover(&self) -> f64 {
        self.skip_cover
    }
    fn skip_keys(&self) -> f64 {
        self.skip_keys
    }
    fn mean(&self) -> f64 {
        self.mean
    }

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

sift_pg_base::from_zeros!(SiftCardEst, SiftCardPred, SiftCardQuery);
