//! Multi-arm cohort partitioning & paired-arm rollup planner (`src/agg/two/exec_cohort.c`).
//!
//! Partitions `UNION ALL` arms into compatible cohorts so arms scanning the same base
//! relation share pre-aggregate / scan passes, and identifies eligible paired-arm
//! rollups (`pair_rollup_ok`) where two arms with compatible group keys & rollable outer
//! aggregates can be evaluated in one coordinated cohort pass.

use sift_agg_exec::ChildId;
use sift_agg_group::{GroupSpec, is_rollable_agg};

/// Execution mode assigned to a cohort of arms.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum ArmExecMode {
    #[default]
    Raw = 0,
    PreaggShared = 1,
    PairedRollup = 2,
    Streamed = 3,
}

/// Planner metadata for one input arm of a [`crate::engine::TwoLevelEngine`].
#[derive(Clone, Debug)]
pub struct CohortArmMeta {
    pub arm_idx: usize,
    pub child_id: ChildId,
    pub label: String,
    /// Identifier of the underlying source relation (arms sharing `source_rel_id` can coalesce).
    pub source_rel_id: u64,
    pub eligible_preagg: bool,
    pub stored_preagg: bool,
    pub disjoint: bool,
    /// Optional 0-based unique row-id column index in the arm's cell tuple.
    pub id_col: Option<usize>,
    /// Outer key column positions produced by this arm (for paired-rollup compatibility).
    pub key_signature: Vec<usize>,
    /// Whether the arm itself contains an inner `COUNT(DISTINCT)` or non-rollable agg.
    pub has_inner_distinct: bool,
}

impl CohortArmMeta {
    pub fn new(arm_idx: usize, child_id: ChildId, label: impl Into<String>) -> Self {
        Self {
            arm_idx,
            child_id,
            label: label.into(),
            source_rel_id: 0,
            eligible_preagg: false,
            stored_preagg: false,
            disjoint: false,
            id_col: None,
            key_signature: Vec::new(),
            has_inner_distinct: false,
        }
    }
}

/// One cohort of arms executed together.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CohortGroup {
    pub cohort_id: usize,
    pub source_rel_id: u64,
    pub mode: ArmExecMode,
    pub arm_indices: Vec<usize>,
    /// When `mode == ArmExecMode::PairedRollup`, the `(parent_arm, child_arm)` indices.
    pub paired_rollup: Option<(usize, usize)>,
}

/// Checks whether two arms `(arm0, arm1)` are eligible for paired-arm rollup
/// (`sift_two_pair_rollup_ok`):
/// - Same base relation (`source_rel_id`)
/// - Neither arm has inner `DISTINCT`
/// - Every outer aggregate is rollable (`is_rollable_agg`)
/// - `arm1`'s key signature is a prefix/subset of `arm0`'s key signature (so `arm1` can
///   be rolled up directly from `arm0`'s finer cells without a second scan).
pub(crate) fn pair_rollup_ok(
    outer_spec: &GroupSpec,
    arm0: &CohortArmMeta,
    arm1: &CohortArmMeta,
) -> bool {
    if arm0.arm_idx == arm1.arm_idx {
        return false;
    }
    if arm0.source_rel_id == 0 || arm0.source_rel_id != arm1.source_rel_id {
        return false;
    }
    if arm0.has_inner_distinct || arm1.has_inner_distinct {
        return false;
    }
    if !outer_spec.aggs.iter().all(is_rollable_agg) {
        return false;
    }
    if arm1.key_signature.len() > arm0.key_signature.len() {
        return false;
    }
    arm1.key_signature
        .iter()
        .all(|k| arm0.key_signature.contains(k))
}

/// Partitions `arms` into ordered [`CohortGroup`]s (`sift_two_partition_cohorts`).
///
/// - Pairs eligible arms sharing a source relation into `ArmExecMode::PairedRollup` when
///   `pair_rollup_ok` holds and `enable_paired_rollup` is true.
/// - Groups remaining `eligible_preagg` arms sharing the same `source_rel_id` into
///   `ArmExecMode::PreaggShared`.
/// - Keeps standalone arms in `ArmExecMode::Raw` (or `Streamed` if they carry an `id_col`).
pub fn partition_cohorts(
    arms: &[CohortArmMeta],
    outer_spec: &GroupSpec,
    enable_paired_rollup: bool,
) -> Vec<CohortGroup> {
    let mut assigned = vec![false; arms.len()];
    let mut cohorts = Vec::new();

    // Pass 1: Detect paired-arm rollup opportunities.
    if enable_paired_rollup {
        for i in 0..arms.len() {
            if assigned[i] {
                continue;
            }
            for j in (i + 1)..arms.len() {
                if assigned[j] {
                    continue;
                }
                let paired = if pair_rollup_ok(outer_spec, &arms[i], &arms[j]) {
                    Some((i, j))
                } else if pair_rollup_ok(outer_spec, &arms[j], &arms[i]) {
                    Some((j, i))
                } else {
                    None
                };
                if let Some((a, b)) = paired {
                    assigned[i] = true;
                    assigned[j] = true;
                    cohorts.push(CohortGroup {
                        cohort_id: cohorts.len(),
                        source_rel_id: arms[a].source_rel_id,
                        mode: ArmExecMode::PairedRollup,
                        arm_indices: vec![a, b],
                        paired_rollup: Some((a, b)),
                    });
                    break;
                }
            }
        }
    }

    // Pass 2: Coalesce preagg-eligible arms by `source_rel_id`.
    for i in 0..arms.len() {
        if assigned[i] {
            continue;
        }
        if arms[i].eligible_preagg && arms[i].source_rel_id != 0 {
            let rel = arms[i].source_rel_id;
            let mut members = vec![i];
            assigned[i] = true;
            for j in (i + 1)..arms.len() {
                if !assigned[j] && arms[j].eligible_preagg && arms[j].source_rel_id == rel {
                    assigned[j] = true;
                    members.push(j);
                }
            }
            cohorts.push(CohortGroup {
                cohort_id: cohorts.len(),
                source_rel_id: rel,
                mode: ArmExecMode::PreaggShared,
                arm_indices: members,
                paired_rollup: None,
            });
            continue;
        }

        assigned[i] = true;
        let mode = if arms[i].id_col.is_some() {
            ArmExecMode::Streamed
        } else {
            ArmExecMode::Raw
        };
        cohorts.push(CohortGroup {
            cohort_id: cohorts.len(),
            source_rel_id: arms[i].source_rel_id,
            mode,
            arm_indices: vec![i],
            paired_rollup: None,
        });
    }

    cohorts
}

#[derive(Debug)]
pub struct XdimKeysMatchArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7> {
    pub x_mode: u32,
    pub y_mode: u32,
    pub x_null_safe: u32,
    pub y_null_safe: u32,
    pub keeps_fact: bool,
    pub require_plain_attr: bool,
    pub x_kx: &'a0 [i32],
    pub y_kx: &'a1 [i32],
    pub x_fsrc: &'a2 [u32],
    pub y_fsrc: &'a3 [u32],
    pub x_fatt: &'a4 [i32],
    pub y_fatt: &'a5 [i32],
    pub x_ftype: &'a6 [u32],
    pub y_ftype: &'a7 [u32],
}
/// Checks whether two star-join dimension key descriptors match for shared cohort execution
/// (`sift_two_xdim_keys_match` in `src/agg/two/exec_cohort.c`).
#[must_use]
pub fn xdim_keys_match(
    XdimKeysMatchArgs {
        x_mode,
        y_mode,
        x_null_safe,
        y_null_safe,
        keeps_fact,
        require_plain_attr,
        x_kx,
        y_kx,
        x_fsrc,
        y_fsrc,
        x_fatt,
        y_fatt,
        x_ftype,
        y_ftype,
    }: XdimKeysMatchArgs<'_, '_, '_, '_, '_, '_, '_, '_>,
) -> bool {
    const SRC_ATTR: u32 = 0;
    if x_mode != y_mode
        || x_null_safe != y_null_safe
        || x_fsrc.len() != y_fsrc.len()
        || x_fatt.len() != x_fsrc.len()
        || y_fatt.len() != x_fsrc.len()
        || x_ftype.len() != x_fsrc.len()
        || y_ftype.len() != x_fsrc.len()
    {
        return false;
    }
    if keeps_fact {
        return true;
    }
    for k in 0..x_fsrc.len() {
        if require_plain_attr
            && (x_kx.get(k).copied().unwrap_or(0) != 0
                || y_kx.get(k).copied().unwrap_or(0) != 0
                || x_fsrc[k] != SRC_ATTR
                || y_fsrc[k] != SRC_ATTR)
        {
            return false;
        }
        if x_fsrc[k] != y_fsrc[k] || x_fatt[k] != y_fatt[k] || x_ftype[k] != y_ftype[k] {
            return false;
        }
    }
    true
}

/// Remaps per-granule coverage arm bitmasks from cohort arm indices to streaming arm indices
/// (`src/agg/two/exec_cohort.c`). Returns `(all_arms_mask, partial_arms)`.
#[must_use]
pub fn remap_coverage_masks(
    arm_masks: &mut [u32],
    stream_pos: &[i32],
    nstream: usize,
) -> (u32, bool) {
    if nstream == 0 || nstream > 32 {
        return (0, false);
    }
    let all_mask = if nstream == 32 {
        u32::MAX
    } else {
        (1u32 << nstream) - 1
    };
    let ncohort = stream_pos.len().min(32);
    let mut partial = false;
    for mask in arm_masks.iter_mut() {
        let old_mask = *mask;
        let mut new_mask = 0u32;
        for (i, &pos) in stream_pos.iter().enumerate().take(ncohort) {
            if pos >= 0 && ((old_mask >> i) & 1) != 0 {
                new_mask |= 1u32 << (pos as u32);
            }
        }
        *mask = new_mask;
        if new_mask != 0 && new_mask != all_mask {
            partial = true;
        }
    }
    (all_mask, partial)
}

/// Scope-route deduplication key (`same_explain_route` in `src/agg/two/exec_join.c`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ExplainRouteKey {
    pub eff_oid: u32,
    pub ord: u32,
    pub once: bool,
    pub has_router: bool,
    pub kept: u64,
    pub total: u64,
}

impl ExplainRouteKey {
    /// Returns whether two routes are identical for EXPLAIN deduplication.
    #[inline]
    #[must_use]
    pub(crate) const fn same_as(&self, other: &Self, analyze: bool) -> bool {
        if self.eff_oid != other.eff_oid || self.ord != other.ord || self.once != other.once {
            return false;
        }
        if !analyze {
            return true;
        }
        self.has_router == other.has_router && self.kept == other.kept && self.total == other.total
    }
}

/// Deduplicates scope routes up to `max_out`, promoting the first active router entry to slot 0
/// when `analyze` is true (`sift_two_explain_routes` in `src/agg/two/exec_join.c`).
pub fn dedup_explain_routes(keys: &[ExplainRouteKey], analyze: bool, max_out: usize) -> Vec<usize> {
    let mut out: Vec<usize> = Vec::with_capacity(keys.len().min(max_out));
    for (idx, k) in keys.iter().enumerate() {
        let dup = out.iter().any(|&prev| keys[prev].same_as(k, analyze));
        if !dup && out.len() < max_out {
            out.push(idx);
        }
    }
    if analyze
        && !out.is_empty()
        && !keys[out[0]].has_router
        && let Some(pos) = out.iter().position(|&idx| keys[idx].has_router)
    {
        out.swap(0, pos);
    }
    out
}

/// Formats `"peak %.1f MB of %.1f MB, %u spill(s) (%.1f MB)[, %u partition(s)]"`
/// (`sift_two_explain_arms` in `src/agg/two/exec_join.c`).
#[must_use]
pub fn format_two_io_memory(
    peak_mem_bytes: u64,
    budget_mem_bytes: u64,
    spill_count: u64,
    spill_bytes: u64,
    spill_partitions: u64,
) -> String {
    let mut s = format!(
        "peak {:.1} MB of {:.1} MB, {} {} ({:.1} MB)",
        peak_mem_bytes as f64 / 1_048_576.0,
        budget_mem_bytes as f64 / 1_048_576.0,
        spill_count,
        if spill_count == 1 { "spill" } else { "spills" },
        spill_bytes as f64 / 1_048_576.0
    );
    if spill_partitions > 0 {
        s.push_str(&format!(
            ", {} {}",
            spill_partitions,
            if spill_partitions == 1 {
                "partition"
            } else {
                "partitions"
            }
        ));
    }
    s
}

/// Partitions eligible arms in `order` into scan-compatible cohorts (`sift_two_partition_cohorts`).
/// Invokes `compatible(rep_arm, arm)` for candidate representatives.
/// Returns `ncohorts` and fills `cohort_of[..narms]` and `cohort_sz[..narms]`.
pub fn partition_arm_cohorts<F>(
    order: &[i32],
    narms: usize,
    eligible: &[bool],
    has_pair: bool,
    pair_a0: i32,
    pair_a1: i32,
    cohort_of: &mut [i32],
    cohort_sz: &mut [i32],
    mut compatible: F,
) -> usize
where
    F: FnMut(i32, i32) -> bool,
{
    let mut rep = Vec::with_capacity(narms);
    for x in cohort_of.iter_mut().take(narms) {
        *x = -1;
    }
    for x in cohort_sz.iter_mut().take(narms) {
        *x = 0;
    }
    for &a in order {
        let au = a as usize;
        if au >= narms || !eligible[au] {
            continue;
        }
        let mut found: Option<usize> = None;
        for (c, &r) in rep.iter().enumerate() {
            if (!has_pair || a != pair_a1 || cohort_of[pair_a0 as usize] == c as i32)
                && compatible(r, a)
            {
                found = Some(c);
                break;
            }
        }
        if let Some(c) = found {
            cohort_of[au] = c as i32;
            cohort_sz[c] += 1;
        } else if !has_pair || a != pair_a1 {
            let c = rep.len();
            rep.push(a);
            cohort_of[au] = c as i32;
            cohort_sz[c] = 1;
        }
    }
    rep.len()
}

/// Builds the element-column leaf mapping between arm 0 and arm 1 (`sift_two_pair_rollup_ok`).
/// Returns `(identity, map[..leaves0.len()])`.
pub fn build_pair_elem_map(leaves0: &[i32], leaves1: &[i32], map_out: &mut [i32]) -> bool {
    let mut identity = leaves0.len() == leaves1.len();
    for (c0, &l0) in leaves0.iter().enumerate() {
        let hit = if l0 >= 0 {
            leaves1
                .iter()
                .position(|&l1| l1 == l0)
                .map_or(-1, |i| i as i32)
        } else {
            -1
        };
        map_out[c0] = hit;
        if hit != c0 as i32 {
            identity = false;
        }
    }
    identity
}

/// Checks whether remapping every set bit of `m0` through `map[..ncols]` equals `m1`
/// (`pair_elem_mask_equal` in `src/agg/two/exec_join.c`).
#[must_use]
pub fn pair_elem_mask_equal(m0: u64, m1: u64, map: &[i32]) -> bool {
    let mut m = m0;
    let mut mapped = 0u64;
    while m != 0 {
        let c = m.trailing_zeros() as usize;
        if c >= map.len() || map[c] < 0 {
            return false;
        }
        mapped |= 1u64 << (map[c] as u32);
        m &= m - 1;
    }
    mapped == m1
}
