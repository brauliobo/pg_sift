//! Structured `EXPLAIN (ANALYZE)` reporting for `Sift Two-Level Aggregate`
//! (`src/agg/two/exec.c`, `sift_two_explain_routes`, `sift_two_explain_arms`).

use sift_agg_exec::ExplainReport;
use sift_agg_group::AggGroupStats;

use crate::cohort::CohortGroup;

/// Execution telemetry accumulated by [`crate::engine::TwoLevelEngine`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TwoExplainStats {
    pub arms_total: usize,
    pub dims_total: usize,
    pub cohorts_count: usize,
    pub paired_rollups: u64,
    pub disjoint_folds: u64,
    pub cells_folded: u64,
    pub unmatched_spine_rows: u64,
    pub dim_spills: u32,
    pub dim_spill_bytes: u64,
    pub spine_unique: Option<bool>,
    pub groups_emitted: u64,
    pub fallback_reason: Option<String>,
}

/// Formats a structured [`ExplainReport`] for `Sift Two-Level Aggregate`.
pub fn build_two_explain(
    stats: &TwoExplainStats,
    cohorts: &[CohortGroup],
    group_stats: AggGroupStats,
    analyze: bool,
) -> ExplainReport {
    let mut r = ExplainReport::new("Sift Two-Level Aggregate");
    r.prop("Arms", stats.arms_total.to_string());
    if stats.dims_total > 0 {
        r.prop("Dimensions", stats.dims_total.to_string());
    }
    r.prop("Cohorts", cohorts.len().to_string());
    if let Some(uniq) = stats.spine_unique {
        r.prop("Spine Unique", if uniq { "true" } else { "false" });
    }
    if let Some(fb) = &stats.fallback_reason {
        r.prop("Fallback", fb.clone());
    }
    if analyze {
        r.prop("Cells Folded", stats.cells_folded.to_string());
        r.prop("Groups Emitted", stats.groups_emitted.to_string());
        r.prop_u64_nonzero("Paired Rollups", stats.paired_rollups);
        r.prop_u64_nonzero("Disjoint Folds", stats.disjoint_folds);
        r.prop_u64_nonzero("Unmatched Spine Rows", stats.unmatched_spine_rows);
        r.prop_u64_nonzero("Dim Spills", u64::from(stats.dim_spills));
        r.prop_u64_nonzero("Dim Spill Bytes", stats.dim_spill_bytes);
    }
    r.add_group_stats(group_stats);
    for c in cohorts {
        let mut cr = ExplainReport::new(format!("Cohort {}", c.cohort_id));
        cr.prop("Mode", format!("{:?}", c.mode));
        cr.prop("Arms", format!("{:?}", c.arm_indices));
        if let Some((p, ch)) = c.paired_rollup {
            cr.prop("Paired Rollup", format!("{p} -> {ch}"));
        }
        r.add_child(cr);
    }
    r
}
