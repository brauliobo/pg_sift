//! O(1) `Sift Scope Summary` Execution Engine (`src/col/f2/agg/scope/*`).
//!
//! Reads monthly/quarterly/yearly/member-level scope summaries directly from
//! `sift-f2-scope-store::ScopeOverlay` and `sift-f2-cube::SiftScopeCubeAcc`,
//! supporting `ScopeMerger`, `jsonb_each` map emission, 5-bin bands, Top-N,
//! and partitioned window evaluation.

pub mod emit;
pub mod exec;
pub mod merge_lookup;
pub mod window_membership;

pub use emit::{
    ScopeBinBandRow, ScopeBucketRow, ScopeMapEachRow, ScopeMerger, ScopeMetric, ScopeMonthWindow,
    ScopeTimeGrain, ScopeWindowRow, emit_scope_bin_bands, emit_scope_map_each, eval_scope_metric,
    scope_bucket_months, scope_bucket_of_month, scope_quarter_of, scope_topn,
    scope_window_over_buckets,
};

use std::collections::BTreeMap;

use sift_f2_cube::shape::{
    SIFT_SCOPE_NO_MONTH, SiftScopeCubeAcc, SiftScopeNeedMask, SiftScopeShape,
};
use sift_f2_scope_store::{OverlayQuery, ScopeOverlay};
use sift_host::SiftError;

/// Query specification for [`run_scope_summary`] and [`run_scope_monthly_slices`].
#[derive(Clone, Debug)]
pub struct ScopeRunSpec {
    pub keys: Vec<i64>,
    pub grain: ScopeTimeGrain,
    pub window: ScopeMonthWindow,
    pub need: SiftScopeNeedMask,
    /// When `true`, all requested `keys` are rolled up into one combined key (`0`).
    pub merge_all_keys: bool,
}

/// Statistics from executing a scope summary query.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ScopeRunStats {
    pub keys_probed: u64,
    pub slices_read: u64,
    pub buckets_emitted: u64,
    pub exact: bool,
}

fn run_scope_keys(
    shape: SiftScopeShape,
    spec: &ScopeRunSpec,
    mut probe_key: impl FnMut(i64, i64, &mut ScopeMerger, &mut ScopeRunStats) -> Result<(), SiftError>,
) -> Result<(Vec<ScopeBucketRow>, ScopeRunStats), SiftError> {
    let mut merger = ScopeMerger::new(shape, spec.grain);
    let mut stats = ScopeRunStats {
        exact: true,
        ..ScopeRunStats::default()
    };
    if spec.window.ranged && spec.window.empty {
        return Ok((Vec::new(), stats));
    }
    for &key in &spec.keys {
        stats.keys_probed += 1;
        let out_key = if spec.merge_all_keys { 0 } else { key };
        probe_key(key, out_key, &mut merger, &mut stats)?;
    }
    let rows = merger.finish();
    stats.buckets_emitted = rows.len() as u64;
    Ok((rows, stats))
}

/// Executes an O(1) whole-key scope summary query over a live MVCC [`ScopeOverlay`].
pub fn run_scope_summary(
    overlay: &ScopeOverlay,
    shape: SiftScopeShape,
    spec: &ScopeRunSpec,
) -> Result<(Vec<ScopeBucketRow>, ScopeRunStats), SiftError> {
    run_scope_keys(shape, spec, |key, out_key, merger, stats| {
        let res = overlay.query_key(OverlayQuery {
            scope_key: key,
            need: spec.need,
            need_exact_minmax: shape.minmax,
        })?;
        stats.exact &= res.exact;
        if let Some(cube) = res.cube
            && cube.row_count > 0
        {
            merger.add(out_key, SIFT_SCOPE_NO_MONTH, &cube)?;
            stats.slices_read += 1;
        }
        Ok(())
    })
}

/// Executes an O(1) monthly/quarterly/yearly scope summary query over monthly
/// `(scope_key, month_id) -> SiftScopeCubeAcc` slices, rolling months up according
/// to `spec.grain` and `spec.window`.
pub fn run_scope_monthly_slices(
    slices: &BTreeMap<(i64, i32), SiftScopeCubeAcc>,
    shape: SiftScopeShape,
    spec: &ScopeRunSpec,
) -> Result<(Vec<ScopeBucketRow>, ScopeRunStats), SiftError> {
    let (start_m, end_m) = if spec.window.ranged {
        (spec.window.first_month, spec.window.last_month)
    } else {
        (i32::MIN, i32::MAX)
    };
    run_scope_keys(shape, spec, |key, out_key, merger, stats| {
        for (&(k, m), cube) in slices.range((key, start_m)..=(key, end_m)) {
            if k != key || cube.row_count == 0 || !spec.window.contains_month(m) {
                continue;
            }
            merger.add(out_key, m, cube)?;
            stats.slices_read += 1;
        }
        Ok(())
    })
}

pub use merge_lookup as r3_exec;
pub use window_membership as exec_ext;
