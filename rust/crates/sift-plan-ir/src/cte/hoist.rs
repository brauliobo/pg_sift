//! CTE hoisting, safe dependency analysis, unconditional-reachability barrier
//! resolution, and deferred-fence index tracking (`src/agg/plan/cte_hoist.c`).

use std::collections::{HashMap, HashSet};

/// Location base tag for deferred JSONB SRF fences (`SIFT_DEFERRED_LOC_BASE`).
pub const DEFERRED_LOC_BASE: i32 = -100_000;

/// Evaluates `hoistable_cte_ref` rules for a CTE reference inside a candidate
/// hoisted `SubLink` at query nesting `depth`.
///
/// `sibling_state`:
/// - `0`: no matching earlier sibling before `target` in `owner->cteList`
/// - `1`: matching earlier sibling exists and is hoist-safe (non-recursive,
///   SELECT, no rowMarks, no modifying CTE, non-volatile)
/// - `2`: matching earlier sibling exists and is NOT hoist-safe
pub fn is_hoistable_cte_ref(
    cte_levelsup: u32,
    self_reference: bool,
    depth: i32,
    sibling_state: u8,
) -> bool {
    let body_level = (depth + 1) as u32;
    if cte_levelsup < body_level {
        return true;
    }
    if self_reference || cte_levelsup == body_level {
        return false;
    }
    if cte_levelsup > body_level + 1 {
        return true;
    }
    sibling_state == 1
}

/// Bitflags for `cte_needs_materialization` per query (body or dependency).
pub const CTE_MAT_HAS_LIMIT: u32 = 1 << 0;
pub(crate) const CTE_MAT_HAS_SRFS: u32 = 1 << 1;
pub(crate) const CTE_MAT_VOLATILE: u32 = 1 << 2;
pub const CTE_MAT_CORR_AGG_SUBLINK: u32 = 1 << 3;
pub const CTE_MAT_IS_INLINED: u32 = 1 << 4;
pub const CTE_MAT_HAS_QUERY: u32 = 1 << 5;

fn query_flags_block_inline(flags: u32, check_correlated: bool) -> bool {
    (flags & (CTE_MAT_HAS_LIMIT | CTE_MAT_HAS_SRFS | CTE_MAT_VOLATILE)) != 0
        || (check_correlated && (flags & CTE_MAT_CORR_AGG_SUBLINK) != 0)
}

/// Pure decision rule for `sift_cte_needs_materialization`.
pub fn cte_needs_materialization(body_flags: u32, dep_flags: &[u32], shared_multi: bool) -> bool {
    if query_flags_block_inline(body_flags, shared_multi) {
        return true;
    }
    if !shared_multi {
        return false;
    }
    dep_flags.iter().any(|&df| {
        (df & CTE_MAT_HAS_QUERY) != 0
            && (df & CTE_MAT_IS_INLINED) != 0
            && query_flags_block_inline(df, true)
    })
}

/// Bitflags for `cte_sublink_hoistable`.
pub const HOIST_IS_ANY_SUBLINK: u32 = 1 << 0;
pub const HOIST_IS_SELECT: u32 = 1 << 1;
pub const HOIST_NO_ROWMARKS: u32 = 1 << 2;
pub const HOIST_NO_MOD_CTE: u32 = 1 << 3;
pub const HOIST_NO_CTES: u32 = 1 << 4;
pub const HOIST_HAS_AGG_OR_WIN: u32 = 1 << 5;
pub const HOIST_NON_VOLATILE: u32 = 1 << 6;
pub const HOIST_NO_OUTER_REF: u32 = 1 << 7;

const HOIST_REQUIRED_MASK: u32 = HOIST_IS_ANY_SUBLINK
    | HOIST_IS_SELECT
    | HOIST_NO_ROWMARKS
    | HOIST_NO_MOD_CTE
    | HOIST_NO_CTES
    | HOIST_NON_VOLATILE
    | HOIST_NO_OUTER_REF;

/// Pure decision rule for `sift_cte_hoistable`.
pub fn cte_sublink_hoistable(flags: u32, restated: bool) -> bool {
    (flags & HOIST_REQUIRED_MASK) == HOIST_REQUIRED_MASK
        && (restated || (flags & HOIST_HAS_AGG_OR_WIN) != 0)
}

/// Allocates the next hoisted CTE numeric suffix `> cur_id` not present in `used_ids`.
pub fn alloc_next_hoisted_id(used_ids: &[i32], cur_id: i32) -> i32 {
    let used: HashSet<i32> = used_ids.iter().copied().collect();
    let mut next = cur_id.saturating_add(1);
    while used.contains(&next) {
        next = next.saturating_add(1);
    }
    next
}

/// Unnullable `RTE_CTE` reference inside a query's FROM/JOIN tree.
#[derive(Clone, Debug)]
pub struct CteUnnullableRef {
    pub name: String,
    pub levelsup: u32,
}

/// Dependency metadata for `sift_cte_prepare_safe_queries`.
#[derive(Clone, Debug)]
pub struct SafeQueryDep {
    pub name: String,
    /// Distance in `ancestors` (`-1` if not owned by any ancestor).
    pub owner_dist: i32,
    pub already_safe: bool,
    pub may_raise: bool,
    pub is_inlined: bool,
    pub has_query: bool,
    pub is_plain_select: bool,
    pub is_plain_forwarder: bool,
    pub has_aggs_or_group: bool,
    pub non_where_raises: bool,
    pub where_raises: bool,
    pub unnullable_refs: Vec<CteUnnullableRef>,
}

/// Result of `solve_prepare_safe_queries`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SafeQueryPlan {
    pub ok: bool,
    pub force_where_raises: bool,
    pub accepted_dep_indices: Vec<u32>,
}

/// Graph for computing transitive unnullable CTE reachability and safe-query admission.
#[derive(Clone, Debug, Default)]
pub struct CteSafeQueryGraph {
    pub body_has_aggs_or_group: bool,
    pub body_refs: Vec<CteUnnullableRef>,
    pub deps: Vec<SafeQueryDep>,
}

impl CteSafeQueryGraph {
    fn refs_read_cte(refs: &[CteUnnullableRef], name: &str, expected_levelsup: u32) -> bool {
        refs.iter()
            .any(|r| r.levelsup == expected_levelsup && r.name == name)
    }

    /// Computes whether `body` reads `deps[dep_idx]` on an unnullable path,
    /// directly or transitively through plain inlined unnullable forwarder CTEs.
    pub fn body_reads_dep_unnullable(&self, dep_idx: usize) -> bool {
        let Some(dep) = self.deps.get(dep_idx) else {
            return false;
        };
        if dep.owner_dist < 0 {
            return false;
        }
        let dep_dist = dep.owner_dist as u32;
        if Self::refs_read_cte(&self.body_refs, &dep.name, dep_dist + 1) {
            return true;
        }

        // Reachable queries: `None` = body (dist 0), `Some(idx)` = deps[idx] (dist = owner_dist).
        let mut reach: Vec<(Option<usize>, u32)> = vec![(None, 0)];
        let mut seen_deps: HashSet<usize> = HashSet::new();
        let mut grew = true;
        while grew {
            grew = false;
            for (mid_idx, mid) in self.deps.iter().enumerate() {
                if mid_idx == dep_idx
                    || !mid.has_query
                    || !mid.is_inlined
                    || !mid.is_plain_forwarder
                    || mid.owner_dist < 0
                    || seen_deps.contains(&mid_idx)
                {
                    continue;
                }
                let mid_dist = mid.owner_dist as u32;
                let reached = reach.iter().any(|&(rq, rdist)| {
                    if mid_dist < rdist {
                        return false;
                    }
                    let refs = match rq {
                        None => &self.body_refs,
                        Some(idx) => &self.deps[idx].unnullable_refs,
                    };
                    Self::refs_read_cte(refs, &mid.name, mid_dist - rdist + 1)
                });
                if reached {
                    seen_deps.insert(mid_idx);
                    reach.push((Some(mid_idx), mid_dist));
                    grew = true;
                }
            }
        }

        reach.iter().any(|&(rq, rdist)| {
            if dep_dist < rdist {
                return false;
            }
            let refs = match rq {
                None => &self.body_refs,
                Some(idx) => &self.deps[idx].unnullable_refs,
            };
            Self::refs_read_cte(refs, &dep.name, dep_dist - rdist + 1)
        })
    }

    /// Evaluates `sift_cte_prepare_safe_queries` over all dependencies.
    pub fn solve(&self, raises_below: bool) -> SafeQueryPlan {
        if !raises_below {
            return SafeQueryPlan {
                ok: true,
                force_where_raises: false,
                accepted_dep_indices: Vec::new(),
            };
        }
        let mut accepted = Vec::new();
        let mut force = false;
        for (idx, dep) in self.deps.iter().enumerate() {
            if dep.already_safe || !dep.may_raise {
                continue;
            }
            let inlined_ok = dep.has_query
                && dep.owner_dist >= 0
                && dep.is_inlined
                && dep.is_plain_select
                && self.body_reads_dep_unnullable(idx)
                && !dep.non_where_raises;
            let where_raises = if inlined_ok {
                dep.where_raises
            } else {
                if !dep.has_query
                    || dep.is_inlined
                    || !dep.has_aggs_or_group
                    || self.body_has_aggs_or_group
                {
                    return SafeQueryPlan {
                        ok: false,
                        force_where_raises: false,
                        accepted_dep_indices: Vec::new(),
                    };
                }
                true
            };
            accepted.push(idx as u32);
            force |= where_raises;
        }
        SafeQueryPlan {
            ok: true,
            force_where_raises: force,
            accepted_dep_indices: accepted,
        }
    }
}

/// Propagates unconditional reachability across materialized CTE chains and
/// reconstructs one barrier path per required group (`sift_cte_resolve_uncond_reach_ctes`).
///
/// Returns `Some(barriers)` on success (preserving first-seen deduplication order),
/// or `None` if any required group has no unconditionally reachable CTE.
pub fn resolve_uncond_reach_ctes<T: Copy + Eq + std::hash::Hash>(
    uncond_reach: &[T],
    edge_ctes: &[T],
    edge_dep_offsets: &[u32],
    edge_deps: &[T],
    group_offsets: &[u32],
    group_ctes: &[T],
) -> Option<Vec<T>> {
    if group_offsets.len() <= 1 {
        return Some(Vec::new());
    }

    // Map CTE token -> parent CTE token (`None` for root unconditional seeds).
    let mut via_map: HashMap<T, Option<T>> = HashMap::new();
    for &cte in uncond_reach {
        via_map.entry(cte).or_insert(None);
    }

    let mut grew = true;
    while grew {
        grew = false;
        for (i, &cte) in edge_ctes.iter().enumerate() {
            if via_map.contains_key(&cte) {
                continue;
            }
            let start = edge_dep_offsets.get(i).copied().unwrap_or(0) as usize;
            let end = edge_dep_offsets.get(i + 1).copied().unwrap_or(start as u32) as usize;
            let deps = edge_deps.get(start..end).unwrap_or(&[]);
            if let Some(&via_dep) = deps.iter().find(|d| via_map.contains_key(d)) {
                via_map.insert(cte, Some(via_dep));
                grew = true;
            }
        }
    }

    let mut barriers = Vec::new();
    let mut barrier_set: HashSet<T> = HashSet::new();
    let n_groups = group_offsets.len() - 1;
    for g in 0..n_groups {
        let start = group_offsets[g] as usize;
        let end = group_offsets[g + 1] as usize;
        let grp = group_ctes.get(start..end).unwrap_or(&[]);
        let &hit = grp.iter().find(|c| via_map.contains_key(c))?;
        let mut cur = Some(hit);
        while let Some(c) = cur {
            if barrier_set.insert(c) {
                barriers.push(c);
            }
            cur = via_map.get(&c).copied().flatten();
        }
    }
    Some(barriers)
}

/// Computes the deferred-fence hit index from a `FunctionScan`'s tagged `FuncExpr::location`.
/// Returns `Some(idx)` when the location encodes a valid fence in `0..n_fences`.
pub fn deferred_fence_hit_index(
    loc: i32,
    n_fences: i32,
    is_jsonb_srf: bool,
    has_var_or_exec_param: bool,
) -> Option<i32> {
    if loc > DEFERRED_LOC_BASE || !is_jsonb_srf || !has_var_or_exec_param {
        return None;
    }
    let idx = DEFERRED_LOC_BASE.checked_sub(loc)?;
    (idx >= 0 && idx < n_fences).then_some(idx)
}

/// Encodes fence index `idx` into its tagged `FuncExpr::location`.
pub const fn deferred_fence_tag_loc(idx: i32) -> i32 {
    DEFERRED_LOC_BASE - idx
}
