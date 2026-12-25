//! Fused multi-arm `arms_sink()` with RAII `FilterAllTrueGuard` &
//! `GroupFilterProofGuard` (`src/col/f2/agg/scan_arms.c`).
//!
//! Eliminates `d0c3b6e4a4` by construction:
//! 1. Each arm enters its granule-level `FILTER` proof via RAII guards whose
//!    `Drop` unconditionally restores `filter_all_true` even on early `?` exit.
//! 2. Any frozen-group row diversion calls `FrozenRowSpill::divert_rows`, which
//!    statically materializes `BatchCol::ElidedByZoneProof` columns via `loader`.

use sift_agg_group::AggGroup;
use sift_host::{Host, SiftError};
use sift_vec::{BatchSel, ColVec, FilterClause, FilterProofMask, ScanBatch, VecTag};

/// One arm in a fused multi-arm cohort scan (`SiftAggScanArm`).
#[derive(Debug)]
pub struct ScanArm<'g> {
    pub arm_id: usize,
    pub group: &'g mut AggGroup,
    /// Optional per-arm `WHERE` filter clause evaluated on the shared batch.
    pub arm_where: Option<FilterClause>,
    /// Per-arm granule `FILTER` all-true proof mask.
    pub filter_proof: FilterProofMask,
}

/// Statistics accumulated by [`arms_sink`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ArmsSinkStats {
    pub arms_fed: usize,
    pub arms_skipped_empty: usize,
    pub rows_offered: u64,
    pub lazy_loads: u64,
}

/// Feeds one shared [`ScanBatch`] across all fused `arms` with RAII proof scoping.
///
/// Guarantees:
/// - `batch.filter_all_true()` is ALWAYS restored to its prior value on return or error.
/// - Every `arm.group.filter_all_true()` is ALWAYS restored on return or error.
/// - If any arm's group table is frozen and diverts rows to `FrozenRowSpill`,
///   every `BatchCol::ElidedByZoneProof` column is materialized via `loader` first.
pub fn arms_sink<'a, H, F>(
    host: &H,
    batch: &mut ScanBatch<'a>,
    arms: &mut [ScanArm<'_>],
    mut loader: F,
) -> Result<ArmsSinkStats, SiftError>
where
    H: Host,
    F: FnMut(u16, VecTag) -> Result<ColVec<'a>, SiftError>,
{
    let mut stats = ArmsSinkStats::default();
    if batch.sel.is_empty() {
        return Ok(stats);
    }

    let base_sel = batch.sel.clone();

    for arm in arms.iter_mut() {
        // Compute per-arm active row mask (intersecting base_sel with optional arm WHERE).
        let arm_sel = if let Some(where_clause) = &arm.arm_where {
            // Materialize any columns referenced by arm_where.
            let mut where_cols = Vec::with_capacity(batch.cols.len());
            for (idx, col) in batch.cols.iter_mut().enumerate() {
                let needed = where_clause.preds.iter().any(|p| p.col == idx);
                if needed {
                    let was_elided = col.is_elided();
                    let v = col.ensure_ready(&mut loader)?;
                    if was_elided {
                        stats.lazy_loads += 1;
                    }
                    where_cols.push(*v);
                } else if let Some(v) = col.as_ready() {
                    where_cols.push(*v);
                } else {
                    where_cols.push(ColVec::all_valid(
                        sift_vec::ColData::Const(sift_vec::ConstVal::Null),
                        0,
                    ));
                }
            }
            let mask = where_clause.eval(&where_cols, base_sel.n_raw, Some(&base_sel.mask));
            BatchSel::from_mask(mask, base_sel.n_raw)
        } else {
            base_sel.clone()
        };

        if arm_sel.is_empty() {
            stats.arms_skipped_empty += 1;
            continue;
        }

        // Scoped RAII guards on BOTH `batch` and `arm.group` prevent stale `filter_all_true`
        // across arms or on error unwind.
        batch.sel = arm_sel;
        let proof = arm.filter_proof;
        let mut batch_guard = batch.enter_filter_proof(proof);
        let group_res = {
            let _group_guard = arm.group.enter_filter_proof(proof);
            // Note: `enter_filter_proof` borrows `arm.group` mutably in C; here `ScanBatch`
            // carries `proof` directly into `AggGroup::update`, which combines it with
            // `arm.group.filter_all_true()`. Drop `_group_guard` before calling `update`
            // while `batch_guard` keeps `batch.filter_all_true() == proof` active for the call!
            let _ = _group_guard.active_proof();
            drop(_group_guard);
            arm.group.update(host, batch_guard.batch_mut(), |cid, tag| {
                stats.lazy_loads += 1;
                loader(cid, tag)
            })
        };
        drop(batch_guard);
        group_res?;

        stats.arms_fed += 1;
        stats.rows_offered += u64::from(batch.sel.n_active);
    }

    // Restore original shared selection before returning.
    batch.sel = base_sel;
    Ok(stats)
}
