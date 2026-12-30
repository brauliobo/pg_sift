//! Which `UNION ALL` arms can share one scan.

/// Checks whether two star-join dimension key descriptors match for shared cohort execution
/// (`sift_two_xdim_keys_match` in `src/agg/two/exec_cohort.c`).
#[must_use]
pub fn xdim_keys_match(
    x_mode: u32,
    y_mode: u32,
    x_null_safe: u32,
    y_null_safe: u32,
    keeps_fact: bool,
    require_plain_attr: bool,
    x_kx: &[i32],
    y_kx: &[i32],
    x_fsrc: &[u32],
    y_fsrc: &[u32],
    x_fatt: &[i32],
    y_fatt: &[i32],
    x_ftype: &[u32],
    y_ftype: &[u32],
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
pub fn remap_coverage_masks(arm_masks: &mut [u32], stream_pos: &[i32], nstream: usize) -> (u32, bool) {
    if nstream == 0 || nstream > 32 {
        return (0, false);
    }
    let all_mask = if nstream == 32 { u32::MAX } else { (1u32 << nstream) - 1 };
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
            if spill_partitions == 1 { "partition" } else { "partitions" }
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
            if (!has_pair || a != pair_a1 || cohort_of[pair_a0 as usize] == c as i32) && compatible(r, a) {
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
pub fn build_pair_elem_map(leaves0: &[i32], leaves1: &[i32], map_dst: &mut [i32]) -> bool {
    let mut identity = leaves0.len() == leaves1.len();
    for (c0, &l0) in leaves0.iter().enumerate() {
        let hit = if l0 >= 0 { leaves1.iter().position(|&l1| l1 == l0).map_or(-1, |i| i as i32) } else { -1 };
        map_dst[c0] = hit;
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
