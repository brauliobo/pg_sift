//! Star-schema hash & dense dimension probe/load/spill costing
//! (`src/agg/star/cost.{h,c}`).

use sift_abi::SIFT_RS_BLCKSZ;
use sift_plan_ir::PgCostParams;

use crate::model::{
    SIFT_STAR_DENSE_LOAD_OPS, SIFT_STAR_DENSE_PROBE_OPS, SIFT_STAR_LOAD_OPS, SIFT_STAR_PROBE_OPS,
};

pub const STAR_MAX_DIMS: usize = 16;
pub(crate) const STAR_MAX_PARTS: u32 = 1 << 16;
pub(crate) const STAR_DENSE_MAX_SPAN: f64 = 1_048_576.0;
pub(crate) const STAR_DENSE_MIN_LOAD: f64 = 0.05;

#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub enum StarColClass {
    Int,
    Str,
    Datum,
}

#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub enum StarJoinMode {
    Inner,
    Left,
    Semi,
    Anti,
    Range,
}

/// Dimension lookup table shape (`SiftStarShape`).
#[derive(Clone, PartialEq, Debug)]
pub struct StarShape {
    pub mode: StarJoinMode,
    pub key_classes: Vec<StarColClass>,
    pub pay_classes: Vec<StarColClass>,
    pub pay_widths: Vec<u32>,
    pub budget_bytes: u64,
    pub has_residual_on: bool,
}

impl StarShape {
    pub fn str_bytes_per_row(&self, row_width: f64) -> f64 {
        let nstr = self
            .key_classes
            .iter()
            .chain(self.pay_classes.iter())
            .filter(|&&c| c == StarColClass::Str)
            .count();
        if nstr > 0 {
            row_width + 8.0 * (nstr as f64)
        } else {
            0.0
        }
    }

    pub(crate) fn supports_parts_split(&self) -> bool {
        matches!(self.mode, StarJoinMode::Inner | StarJoinMode::Semi) && !self.has_residual_on
    }

    pub(crate) fn supports_chunks(&self) -> bool {
        matches!(self.mode, StarJoinMode::Inner | StarJoinMode::Semi)
    }

    pub(crate) fn can_use_dense(&self, rows: f64, span: f64) -> bool {
        self.key_classes.len() == 1
            && self.key_classes[0] == StarColClass::Int
            && !matches!(self.mode, StarJoinMode::Range)
            && span > 0.0
            && span <= STAR_DENSE_MAX_SPAN
            && rows / span >= STAR_DENSE_MIN_LOAD
    }
}

/// Estimated hash table bytes for a star dimension (`sift_star_table_est`).
pub fn star_table_est(shape: &StarShape, rows: f64, str_bytes_per_row: f64) -> f64 {
    let rows = rows.max(1.0);
    let slots = (rows * 1.5).max(16.0).next_power_of_two_f64();
    let key_bytes = (shape.key_classes.len().max(1) as f64) * 8.0;
    let pay_bytes: f64 = shape.pay_widths.iter().map(|&w| f64::from(w.max(8))).sum();
    let bucket_bytes = slots * 8.0;
    let row_bytes = rows * (key_bytes + pay_bytes + 8.0 + str_bytes_per_row);
    bucket_bytes + row_bytes
}

/// Estimated dense direct-mapped table bytes, or `None` if dense does not apply
/// (`sift_star_dense_est`).
pub fn star_dense_est(
    shape: &StarShape,
    rows: f64,
    span: f64,
    str_bytes_per_row: f64,
) -> Option<f64> {
    if !shape.can_use_dense(rows, span) {
        return None;
    }
    let pay_bytes: f64 = shape.pay_widths.iter().map(|&w| f64::from(w.max(4))).sum();
    let presence_bytes = (span / 8.0).ceil();
    let payload_table = span * pay_bytes;
    let arena = rows * str_bytes_per_row;
    let total = presence_bytes + payload_table + arena;
    if total <= (shape.budget_bytes as f64) {
        Some(total)
    } else {
        None
    }
}

/// Spill partitioning estimate for a star dimension exceeding `budget_bytes`
/// (`sift_agg_star_spill_reads`).
pub(crate) fn star_spill_passes(
    shape: &StarShape,
    rows: f64,
    str_bytes: f64,
    bytes: f64,
    max_parts: u32,
) -> u32 {
    let budget = (shape.budget_bytes.max(1)) as f64;
    if bytes <= budget {
        return 1;
    }
    if !shape.supports_parts_split() {
        return if shape.supports_chunks() {
            (bytes / budget).ceil().max(1.0) as u32
        } else {
            1
        };
    }
    let mut parts = 2u32;
    let cap = max_parts.clamp(2, STAR_MAX_PARTS);
    loop {
        if parts >= cap || star_table_est(shape, rows / (parts as f64), str_bytes) <= budget / 2.0 {
            break;
        }
        parts = parts.saturating_mul(2);
    }
    parts
}

/// Dimension input for multi-dimension pass costing.
#[derive(Clone, PartialEq, Debug)]
pub struct StarDimCostInput {
    pub shape: StarShape,
    pub rows: f64,
    pub width: f64,
    pub span: Option<f64>,
    pub child_cost: f64,
}

/// Result of multi-dimension star pass costing (`sift_agg_star_pass_cost`).
#[derive(Copy, Clone, PartialEq, Debug)]
pub struct StarPassResult {
    pub extra_cost: f64,
    pub total_passes: u32,
    pub probe_cost: f64,
    pub load_cost: f64,
}

/// Costs loading and probing star dimensions plus radix-spill re-passes.
/// Returns `None` if two dimensions both require multi-pass splitting.
pub fn star_pass_cost(
    dims: &[StarDimCostInput],
    fact_rows: f64,
    fact_scan_cost: f64,
    params: &PgCostParams,
) -> Option<StarPassResult> {
    let mut passes = 1u32;
    let mut extra_cost = 0.0;
    let mut probe_cost = 0.0;
    let mut load_cost = 0.0;

    for d in dims.iter().rev() {
        let strs = d.shape.str_bytes_per_row(d.width);
        let dense_bytes = d
            .span
            .and_then(|sp| star_dense_est(&d.shape, d.rows, sp, strs));
        let use_dense = dense_bytes.is_some();
        let bytes = dense_bytes.unwrap_or_else(|| star_table_est(&d.shape, d.rows, strs));
        let parts = star_spill_passes(&d.shape, d.rows, strs, bytes, STAR_MAX_PARTS);

        if passes > 1 && parts > 1 {
            return None;
        }
        // Single-pass radix spill reads the dimension child once per outer pass.
        extra_cost += ((passes - 1) as f64) * d.child_cost;
        if parts > 1 && bytes > 0.0 {
            extra_cost += 2.0 * (bytes / (SIFT_RS_BLCKSZ as f64)).ceil() * params.seq_page_cost;
        }
        passes = passes.saturating_mul(parts);

        let load_ops = if use_dense {
            SIFT_STAR_DENSE_LOAD_OPS
        } else {
            SIFT_STAR_LOAD_OPS
        };
        let probe_ops = if use_dense {
            SIFT_STAR_DENSE_PROBE_OPS
        } else {
            SIFT_STAR_PROBE_OPS
        };
        load_cost += d.rows.max(0.0) * load_ops * params.cpu_operator_cost;
        probe_cost += fact_rows.max(0.0) * probe_ops * params.cpu_operator_cost;
    }

    extra_cost += ((passes - 1) as f64) * fact_scan_cost;
    Some(StarPassResult {
        extra_cost,
        total_passes: passes,
        probe_cost,
        load_cost,
    })
}

trait NextPow2F64 {
    fn next_power_of_two_f64(self) -> f64;
}

impl NextPow2F64 for f64 {
    fn next_power_of_two_f64(self) -> f64 {
        if self <= 1.0 {
            1.0
        } else {
            2.0_f64.powf(self.log2().ceil())
        }
    }
}
