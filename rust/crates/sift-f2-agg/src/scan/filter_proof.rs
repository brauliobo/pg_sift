//! Granule-level `FILTER` zone proof evaluation and lazy `BatchCol::ElidedByZoneProof`
//! construction (`src/col/f2/agg/{scan_filter.c,scan_fill.c}`).
//!
//! Eliminates `d0c3b6e4a4` by construction: any FILTER-only column skipped due to
//! a granule zone proof is represented as `BatchCol::ElidedByZoneProof`, never a
//! raw NULL pointer, and `FrozenRowSpill::divert_rows` statically materializes it.

use sift_f2_part::{SIFT_ZONE_FLOAT, SIFT_ZONE_HAS_NAN, SIFT_ZONE_NONE, SiftZone};
use sift_host::SiftError;
use sift_vec::{
    BatchCol, BatchSel, ColVec, FilterClause, FilterPred, FilterProofMask, PredConst, PredOp,
    ScanBatch, VecTag, f8_total_cmp,
};

/// Result of evaluating a single `FilterPred` against one granule's [`SiftZone`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ZoneProof {
    /// Every row in the granule is proven to satisfy the predicate.
    AllTrue,
    /// No row in the granule can satisfy the predicate.
    AllFalse,
    /// Some rows may match and others may not; row-level evaluation is required.
    Unknown,
}

/// Evaluates a single non-raising predicate against a granule zone map (`SiftZone`).
pub fn eval_pred_zone_proof(pred: &FilterPred, zone: &SiftZone, n_rows: u32) -> ZoneProof {
    if pred.may_raise || n_rows == 0 {
        return ZoneProof::Unknown;
    }
    let all_null = (zone.flags & SIFT_ZONE_NONE) != 0 || zone.nnull >= n_rows;
    let has_null = zone.nnull > 0;
    let is_float = (zone.flags & SIFT_ZONE_FLOAT) != 0;
    let has_nan = (zone.flags & SIFT_ZONE_HAS_NAN) != 0;

    match pred.op {
        PredOp::IsNull => {
            if all_null {
                ZoneProof::AllTrue
            } else if !has_null {
                ZoneProof::AllFalse
            } else {
                ZoneProof::Unknown
            }
        }
        PredOp::NotNull => {
            if !has_null {
                ZoneProof::AllTrue
            } else if all_null {
                ZoneProof::AllFalse
            } else {
                ZoneProof::Unknown
            }
        }
        PredOp::Eq | PredOp::Ne | PredOp::Lt | PredOp::Le | PredOp::Gt | PredOp::Ge => {
            if all_null {
                return ZoneProof::AllFalse;
            }
            match &pred.rhs {
                PredConst::Int(c) if !is_float => {
                    eval_int_cmp_zone(pred.op, zone.min_i64(), zone.max_i64(), *c, has_null)
                }
                PredConst::F64(c) if is_float && !has_nan && !c.is_nan() => {
                    eval_f64_cmp_zone(pred.op, zone.min_f64(), zone.max_f64(), *c, has_null)
                }
                _ => ZoneProof::Unknown,
            }
        }
        PredOp::In | PredOp::NotIn => {
            if all_null {
                return ZoneProof::AllFalse;
            }
            if is_float {
                return ZoneProof::Unknown;
            }
            if let PredConst::InSet(sift_vec::InSet::I64 {
                inner,
                has_null: set_null,
                ..
            }) = &pred.rhs
            {
                let vals = inner.values();
                if vals.is_empty() {
                    return if matches!(pred.op, PredOp::In) {
                        ZoneProof::AllFalse
                    } else if !has_null {
                        ZoneProof::AllTrue
                    } else {
                        ZoneProof::Unknown
                    };
                }
                let lo = zone.min_i64();
                let hi = zone.max_i64();
                let s_min = vals[0];
                let s_max = vals[vals.len() - 1];
                let disjoint = hi < s_min || lo > s_max;
                if matches!(pred.op, PredOp::In) {
                    if disjoint {
                        return ZoneProof::AllFalse;
                    }
                    if !has_null && lo == hi && inner.contains(lo) {
                        return ZoneProof::AllTrue;
                    }
                } else if disjoint && !has_null && !*set_null {
                    return ZoneProof::AllTrue;
                }
            }
            ZoneProof::Unknown
        }
        PredOp::Like | PredOp::ILike => ZoneProof::Unknown,
    }
}

fn eval_int_cmp_zone(op: PredOp, lo: i64, hi: i64, c: i64, has_null: bool) -> ZoneProof {
    let all_true = match op {
        PredOp::Eq => lo == c && hi == c,
        PredOp::Ne => hi < c || lo > c,
        PredOp::Lt => hi < c,
        PredOp::Le => hi <= c,
        PredOp::Gt => lo > c,
        PredOp::Ge => lo >= c,
        _ => false,
    };
    if all_true && !has_null {
        return ZoneProof::AllTrue;
    }
    let all_false = match op {
        PredOp::Eq => c < lo || c > hi,
        PredOp::Ne => lo == c && hi == c,
        PredOp::Lt => lo >= c,
        PredOp::Le => lo > c,
        PredOp::Gt => hi <= c,
        PredOp::Ge => hi < c,
        _ => false,
    };
    if all_false {
        ZoneProof::AllFalse
    } else {
        ZoneProof::Unknown
    }
}

fn eval_f64_cmp_zone(op: PredOp, lo: f64, hi: f64, c: f64, has_null: bool) -> ZoneProof {
    let all_true = match op {
        PredOp::Eq => f8_total_cmp(lo, c).is_eq() && f8_total_cmp(hi, c).is_eq(),
        PredOp::Ne => f8_total_cmp(hi, c).is_lt() || f8_total_cmp(lo, c).is_gt(),
        PredOp::Lt => f8_total_cmp(hi, c).is_lt(),
        PredOp::Le => f8_total_cmp(hi, c).is_le(),
        PredOp::Gt => f8_total_cmp(lo, c).is_gt(),
        PredOp::Ge => f8_total_cmp(lo, c).is_ge(),
        _ => false,
    };
    if all_true && !has_null {
        return ZoneProof::AllTrue;
    }
    let all_false = match op {
        PredOp::Eq => f8_total_cmp(c, lo).is_lt() || f8_total_cmp(c, hi).is_gt(),
        PredOp::Ne => f8_total_cmp(lo, c).is_eq() && f8_total_cmp(hi, c).is_eq(),
        PredOp::Lt => f8_total_cmp(lo, c).is_ge(),
        PredOp::Le => f8_total_cmp(lo, c).is_gt(),
        PredOp::Gt => f8_total_cmp(hi, c).is_le(),
        PredOp::Ge => f8_total_cmp(hi, c).is_lt(),
        _ => false,
    };
    if all_false {
        ZoneProof::AllFalse
    } else {
        ZoneProof::Unknown
    }
}

/// Evaluates up to 64 `FILTER` clauses against a granule's per-column zones,
/// returning `(all_true_mask, all_false_mask)`.
pub fn evaluate_granule_filter_proofs(
    clauses: &[FilterClause],
    zones: &[Option<SiftZone>],
    n_rows: u32,
) -> (FilterProofMask, FilterProofMask) {
    let mut all_true = 0u64;
    let mut all_false = 0u64;

    for (idx, clause) in clauses.iter().enumerate().take(64) {
        if clause.preds.is_empty() {
            all_true |= 1u64 << idx;
            continue;
        }
        // Only standalone conjuncts (`group == 0`) are proven all-true/all-false at zone level.
        if clause.preds.iter().any(|p| p.group != 0) {
            continue;
        }
        let mut clause_true = true;
        let mut clause_false = false;
        for pred in &clause.preds {
            let verdict = zones
                .get(pred.col)
                .and_then(|z| z.as_ref())
                .map_or(ZoneProof::Unknown, |z| {
                    eval_pred_zone_proof(pred, z, n_rows)
                });
            match verdict {
                ZoneProof::AllTrue => {}
                ZoneProof::AllFalse => {
                    clause_false = true;
                    clause_true = false;
                    break;
                }
                ZoneProof::Unknown => {
                    clause_true = false;
                }
            }
        }
        if clause_true {
            all_true |= 1u64 << idx;
        } else if clause_false {
            all_false |= 1u64 << idx;
        }
    }
    (FilterProofMask(all_true), FilterProofMask(all_false))
}

/// Column usage classification for deferred granule decoding.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ScanColSpec {
    pub col_id: u16,
    pub tag: VecTag,
    /// Bitmask of `FILTER` clauses referencing this column.
    pub filter_users: u64,
    /// True if referenced outside `FILTER` (e.g., `GROUP BY`, aggregate arg, `WHERE`).
    pub non_filter_user: bool,
}

impl ScanColSpec {
    /// Returns `true` if this column may be elided when `all_true` covers every
    /// `FILTER` clause referencing it and no non-FILTER consumer needs it.
    #[inline]
    pub const fn can_elide(&self, all_true: FilterProofMask) -> bool {
        !self.non_filter_user && self.filter_users != 0 && (self.filter_users & !all_true.0) == 0
    }
}

/// Builds a [`ScanBatch`] for one granule slice, deferring columns that are
/// proven elided by `all_true` into `BatchCol::ElidedByZoneProof`.
pub fn build_deferred_scan_batch<'a, F>(
    sel: BatchSel,
    col_specs: &[ScanColSpec],
    all_true: FilterProofMask,
    mut decode_col: F,
) -> Result<ScanBatch<'a>, SiftError>
where
    F: FnMut(u16, VecTag) -> Result<ColVec<'a>, SiftError>,
{
    let mut cols = Vec::with_capacity(col_specs.len());
    for spec in col_specs {
        if spec.can_elide(all_true) {
            cols.push(BatchCol::elided(
                FilterProofMask(spec.filter_users),
                spec.col_id,
                spec.tag,
            ));
        } else {
            let v = decode_col(spec.col_id, spec.tag)?;
            cols.push(BatchCol::ready(v));
        }
    }
    Ok(ScanBatch::new(sel, cols))
}
